//! `rbx mcp`: Renium as one MCP tool over stdio. An agent passes `rbx`
//! arguments as a list, so no shell, quoting or shell choice stands between
//! it and the command; the reply is the command's own output.
use std::collections::HashMap;
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::Args;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::cli::DoArgs;
use crate::cli::queue::{self, Ground, StepKind, meant, step_kind, uses_files};
use crate::studio::automation::{MAX_RUN_SECONDS, sessions::STUDIO_CLOSED};
use crate::studio::bridge::ENDED;
use crate::studio::diagnosis::NOT_OPEN;
use crate::system::LockRecover;
use crate::system::captures::is_image_file_name;
use crate::system::files::{expand_short_names, home_directory};

mod batch;
pub(crate) mod checks;
mod given;
pub(crate) mod register;
pub(crate) mod replay;
mod replies;
mod turns;
mod worker;

use batch::{Queued, named};
use checks::{Check, Line};
use replay::{Ran, Running};
use turns::{Stop, Turn};
pub(crate) use worker::run_worker;

const MAX_IDLE_WORKERS: usize = 4;
/// A worker without a command for this long ends; the next call starts one.
const WORKER_REST: Duration = Duration::from_secs(5 * 60);

/// The newest first; a client asking for one of these gets it back.
const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
/// One command may run this long; then it is stopped and the call fails. The
/// longest run fits, with room for a push and a Play start before it.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(MAX_RUN_SECONDS as u64 + 15 * 60);
/// A process the command started (the daemon, Studio) can inherit its output
/// pipes and keep them open; after the command exits its output is read for
/// this long at most.
const OUTPUT_DRAIN: Duration = Duration::from_secs(1);
const INVALID_PARAMS: i64 = -32602;

#[derive(Args)]
pub(crate) struct McpArgs {
    #[arg(
        long,
        conflicts_with = "uninstall",
        help = "Register this rbx as the `renium` MCP server with the agents installed here"
    )]
    pub(crate) install: bool,
    #[arg(long, help = "Remove the `renium` MCP server from those agents")]
    pub(crate) uninstall: bool,
}

pub(crate) fn run(args: McpArgs) -> Result<()> {
    if args.install || args.uninstall {
        return register::command(args.uninstall);
    }
    serve()
}

pub(crate) fn serve() -> Result<()> {
    let base = std::env::current_dir().context("Cannot read the working directory")?;
    let server = Server::with_workers(
        std::env::current_exe().context("Cannot locate the Renium executable")?,
        expand_short_names(base),
        true,
    )?;
    let typed = io::stdin().is_terminal();
    if typed {
        eprintln!(
            "rbx mcp speaks MCP on stdin and stdout for an agent; `rbx mcp --install` registers it"
        );
    }
    #[cfg(windows)]
    {
        crate::studio::audio::keep_standard_handles_private();
        if !typed {
            // Windows runs a conhost.exe beside every console, a hidden one too.
            // SAFETY: the pipes to the client stay open.
            unsafe { windows_sys::Win32::System::Console::FreeConsole() };
        }
    }
    server.serve(io::stdin().lock())
}

/// `rbx do` from a shell: the same steps an MCP call runs.
pub(crate) fn run_checks(args: DoArgs) -> Result<()> {
    let server = Server::with_workers(
        std::env::current_exe().context("Cannot locate the Renium executable")?,
        std::env::current_dir().context("Cannot read the working directory")?,
        true,
    )?;
    let stdin = match args.keep {
        Some(_) => Some(crate::app::context::read_stdin_to_string()?),
        None => None,
    };
    let step = Queued {
        number: 1,
        args: std::env::args().skip(1).collect(),
        stdin,
        cwd: server.base.clone(),
    };
    let mut worker = None;
    let replayed = server.replay(
        &step,
        &mut Running {
            worker: &mut worker,
            turn: &Turn::carrying(crate::app::context::turn()),
            owned: &mut OwnedSteps::default(),
            images: None,
        },
    );
    if let Some(worker) = worker {
        server.return_worker(worker);
    }
    server.shutdown_workers();
    let replayed = replayed.context("Name a kept check: rbx do NAME")?;
    crate::app::output::write_stdout(format_args!("{}", replayed.text));
    if replayed.failed {
        return Err(crate::app::output::ReportedFailure.into());
    }
    Ok(())
}

const QUICK_START: &str = concat!(
    "Renium ",
    env!("CARGO_PKG_VERSION"),
    " for Roblox Studio: reads and edits scripts and instances, runs Luau, plays and tests the game as a player, takes pictures, measures. ",
    "The project's RENIUM.md is the guide to it: where it is not in your context, read it with your first look (docs RENIUM prints it, init makes it in a new folder). ",
    "A first look, all in one call: docs best-practices/ui (or world, gameplay, saves, security, debugging, performance, refactoring, effects) for the kind of work, sg TEXT --fn or sr A B:20-45 for scripts, tr Workspace.Map or ui StarterGui.Shop for instances. ",
    "docs undo a change names the command for a job. Errors name the choices: skip status, version and help."
);

const RUN: &str = "Commands without rbx in front, one to a line, quoted as in bash. Long text, such as a new script, Luau or the instances of ba, stands below its command as it is:
sg CashEvent --fn
se src/ServerScriptService/Pay.server.luau --new <<'EOF'
print(\"paid\")
EOF
l --server 'return #workspace:GetChildren()'
After a failed step the later ones run, except pushes, saves and publishes, and a Play start after a failed edit or push. A failed click, wait or walk also holds back the later ones in that Play, recordings, perf and what would end it (play -x, --leave, and play -r where a step was held back); Luau, pictures and reads still run. Without its start nothing runs in a Play. A failed lookup or picture holds nothing back. Each answer starts with its step's number";

fn tool(base: &Path) -> Value {
    let mut place = String::from(
        "Default --place for every step. Omit in a single-place project, or where a path holds it (places/lobby/src/Main.luau).",
    );
    if let Ok(Some(layout)) = crate::project::experience::load_experience(base) {
        let aliases: Vec<_> = layout.places.iter().take(16).map(|p| &p.alias).collect();
        place.push_str(&format!(" Local aliases include {}", json!(aliases)));
        if let Some(here) = layout.place_containing(base) {
            place.push_str(&format!(". Current folder belongs to {:?}", here.alias));
        }
    }
    json!({
        "name": "rbx",
        "description": QUICK_START,
        // One small tool: clients that defer MCP tools behind a search load
        // it with the session, so the first command needs no lookup turn.
        // Without the size, Claude Code saves a full page of text to a file
        // and shows the agent only its first lines.
        "_meta": {"anthropic/alwaysLoad": true, "anthropic/maxResultSizeChars": replies::PAGE},
        "inputSchema": {
            "type": "object",
            "properties": {
                "run": {
                    "type": "string",
                    "description": RUN,
                },
                "resume": {
                    "type": "string",
                    "description": "Go on with a stopped batch: its token, with run holding only the corrected step. The skipped steps, and file reads made without the missing edit, follow as first written",
                },
                "keep": {
                    "type": "string",
                    "description": "Keep these steps as a check of the project once they pass: a name and what it proves, e.g. \"shop: buying takes the price\". do shop runs them again and tells only what changed. \"buy item=Dog: ...\" fills {item} in the steps, and do buy item=Cat runs them with another",
                },
                "images":{"type":"string","enum":["all","full","last","none"],"description":"Inline captures at a size that keeps small text readable (all, the default), at every pixel (full), only the last, or only their paths"},
                "outputMode":{"type":"string","enum":["text","json","pretty"],"description":"Default --output-mode across steps"},
                "more":{"type":"string","description":"Read the next page, or wait for a call that still runs, using only the returned token"},
                "timing":{"type":"boolean","description":"Per-step queue, startup and execution times"},
                "cwd": {
                    "type": "string",
                    "description": "Only for a project in another folder, ~ is the home folder; leave out for this one",
                },
                "place": {
                    "type": "string",
                    "description": place,
                },
            },
        },
    })
}

struct Server {
    program: PathBuf,
    base: PathBuf,
    use_workers: bool,
    shutting_down: AtomicBool,
    workers: Mutex<Vec<(worker::Worker, Instant)>>,
    starting: Mutex<Option<JoinHandle<()>>>,
    resting: AtomicBool,
    /// The calls whose client waits for an answer.
    calls: Mutex<HashMap<String, Arc<Turn>>>,
    patience: Duration,
    replies: replies::Replies,
    stopped: batch::StoppedBatches,
    memory: replay::Memory,
    suggested_conditions: AtomicBool,
    single_step_streak: Mutex<(usize, Option<Instant>)>,
    turns: turns::Turns,
    #[cfg(windows)]
    job: CommandJob,
}

/// Where the answer to a message goes: to stdout as a line of its own, or
/// into the one array that answers a JSON-RPC batch.
#[derive(Clone)]
enum Outlet {
    Single,
    Batch(Arc<Batch>),
}

impl Outlet {
    fn send(&self, message: Value) {
        match self {
            Self::Single => send(&message),
            Self::Batch(batch) => batch.answers.lock_recover().push(message),
        }
    }
}

/// The answers to one batch. Every message of the batch holds on to it until
/// it is answered, so the array goes out when the last of them lets go: after
/// the slowest tool call, and not at all for a batch of notifications.
#[derive(Default)]
struct Batch {
    answers: Mutex<Vec<Value>>,
}

impl Drop for Batch {
    fn drop(&mut self) {
        let answers = std::mem::take(&mut *self.answers.lock_recover());
        if !answers.is_empty() {
            send(&Value::Array(answers));
        }
    }
}

/// Ends the running commands with the server when the server is killed and
/// cannot stop them itself: each command joins a job object that only this
/// process holds, and Windows terminates what is in such a job when its last
/// handle closes.
#[cfg(windows)]
pub(crate) struct CommandJob(windows_sys::Win32::Foundation::HANDLE);

// SAFETY: a job handle may be used from any thread.
#[cfg(windows)]
unsafe impl Send for CommandJob {}
// SAFETY: as above; the calls made on it take no exclusive access.
#[cfg(windows)]
unsafe impl Sync for CommandJob {}

#[cfg(windows)]
impl CommandJob {
    /// Only the command itself stays in the job: the daemon or the Studio it
    /// starts must outlive the server.
    pub(crate) fn new() -> io::Result<Self> {
        use windows_sys::Win32::System::JobObjects::JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;

        Self::limited(JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK)
    }

    /// A job that everything a command starts stays in.
    pub(crate) fn whole() -> io::Result<Self> {
        Self::limited(0)
    }

    fn limited(flags: u32) -> io::Result<Self> {
        use windows_sys::Win32::System::JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };

        // SAFETY: both arguments are optional; null asks for an unnamed job
        // with default security.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = Self(job);
        // SAFETY: the structure is plain data for which all zeroes means no limits.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | flags;
        // SAFETY: the pointer and the size describe `limits`, which outlives the call.
        let set = unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )
        };
        if set == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }

    /// A command that has already ended cannot join, and needs no one to end it.
    pub(crate) fn adopt(&self, child: &Child) {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;

        // SAFETY: both handles are open for the duration of the call.
        unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle()) };
    }
}

#[cfg(windows)]
impl Drop for CommandJob {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateJobObjectW and is closed once.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Images {
    All,
    Full,
    Last,
    None,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CallArguments {
    images: Option<Images>,
    more: Option<String>,
    resume: Option<String>,
    keep: Option<String>,
    #[serde(rename = "outputMode")]
    output_mode: Option<String>,
    #[serde(default)]
    timing: bool,
    run: Option<Value>,
    args: Option<Value>,
    steps: Option<Value>,
    #[serde(default, deserialize_with = "given::optional_text")]
    stdin: Option<String>,
    cwd: Option<PathBuf>,
    #[serde(default, deserialize_with = "given::optional_text")]
    place: Option<String>,
    /// The turn in Studio that a stopped batch goes on in.
    turn: Option<String>,
}

type Reply = Result<Value, (i64, String)>;

struct Call {
    batch: bool,
    options: Map<String, Value>,
    arguments: CallArguments,
    cwd: PathBuf,
    steps: Vec<Queued>,
    ran: Vec<Ran>,
    keep: Option<Check>,
}

struct Step {
    text: String,
    failed: bool,
    cancelled: bool,
}

enum Ending {
    Exited(ExitStatus),
    TimedOut,
    Cancelled,
    Lost(io::Error),
}

impl Server {
    fn with_workers(program: PathBuf, base: PathBuf, use_workers: bool) -> Result<Self> {
        Ok(Self {
            program,
            base,
            use_workers,
            shutting_down: AtomicBool::new(false),
            workers: Mutex::new(Vec::new()),
            starting: Mutex::default(),
            resting: AtomicBool::new(false),
            calls: Mutex::new(HashMap::new()),
            patience: turns::PATIENCE,
            replies: Default::default(),
            stopped: Default::default(),
            memory: Default::default(),
            suggested_conditions: AtomicBool::new(false),
            single_step_streak: Mutex::default(),
            turns: Default::default(),
            #[cfg(windows)]
            job: CommandJob::new().context("Could not create the job for the commands")?,
        })
    }

    /// Runs beside the calls until the last worker had its rest. Then the
    /// server is as small as before the first call.
    fn rest(&self) {
        loop {
            thread::sleep(WORKER_REST / 5);
            self.end_rested_workers(WORKER_REST);
            let workers = self.workers.lock_recover();
            if workers.is_empty() && self.calls.lock_recover().is_empty() {
                #[cfg(target_os = "linux")]
                crate::use_huge_pages(false);
                self.resting.store(false, Ordering::Relaxed);
                break;
            }
        }
        crate::cli::forget_commands();
        crate::daemon::memory::collect_thread_heap();
    }

    fn end_rested_workers(&self, rest: Duration) {
        let rested = |(_, since): &mut (_, Instant)| since.elapsed() >= rest;
        let workers = self
            .workers
            .lock_recover()
            .extract_if(.., rested)
            .collect::<Vec<_>>();
        for (worker, _) in workers {
            worker.shutdown();
        }
    }

    fn spawn_worker(&self) -> Result<worker::Worker> {
        worker::Worker::spawn(
            &self.program,
            &self.base,
            #[cfg(windows)]
            &self.job,
        )
    }

    /// Starts the worker of a call while the call is read: both take a while.
    fn start_worker(self: &Arc<Self>) {
        if !self.use_workers {
            return;
        }
        if self.calls.lock_recover().is_empty() && self.workers.lock_recover().is_empty() {
            let server = Arc::clone(self);
            let starting = thread::spawn(move || {
                if let Ok(worker) = server.spawn_worker() {
                    server.return_worker(worker);
                }
            });
            *self.starting.lock_recover() = Some(starting);
        }
        if !self.resting.swap(true, Ordering::Relaxed) {
            #[cfg(target_os = "linux")]
            crate::use_huge_pages(true);
            let server = Arc::clone(self);
            thread::spawn(move || server.rest());
        }
    }

    fn take_worker(&self) -> Result<worker::Worker> {
        if let Some(starting) = self.starting.lock_recover().take() {
            let _ = starting.join();
        }
        if let Some((worker, _)) = self.workers.lock_recover().pop()
            && worker.is_alive()
        {
            return Ok(worker);
        }
        self.spawn_worker()
    }

    fn return_worker(&self, worker: worker::Worker) {
        if !worker.is_alive() || self.shutting_down.load(Ordering::Relaxed) {
            worker.shutdown();
            return;
        }
        let mut pool = self.workers.lock_recover();
        if pool.len() < MAX_IDLE_WORKERS {
            pool.push((worker, Instant::now()));
        } else {
            drop(pool);
            worker.shutdown();
        }
    }

    fn shutdown_workers(&self) {
        self.end_rested_workers(Duration::ZERO);
    }

    fn serve(self, mut input: impl BufRead) -> Result<()> {
        let server = Arc::new(self);
        let mut calls: Vec<JoinHandle<()>> = Vec::new();
        let mut line = Vec::new();
        while matches!(input.read_until(b'\n', &mut line), Ok(1..)) {
            calls.retain(|call| !call.is_finished());
            calls.extend(server.receive(std::mem::take(&mut line).trim_ascii()));
            crate::daemon::memory::collect_thread_heap();
        }
        // The end of stdin is the client leaving: nobody reads an answer any
        // more, so the running commands are stopped instead of waited for.
        server.shutting_down.store(true, Ordering::Relaxed);
        server.turns.cancel();
        for call in calls {
            let _ = call.join();
        }
        server.shutdown_workers();
        Ok(())
    }

    /// Answers one line: a message, or a batch of them, which protocol
    /// 2025-03-26 allows. Tool calls run on their own threads, which are
    /// returned, so a slow command never holds up pings or other calls.
    fn receive(self: &Arc<Self>, line: &[u8]) -> Vec<JoinHandle<()>> {
        if line.is_empty() {
            return Vec::new();
        }
        match serde_json::from_slice(line) {
            Ok(Value::Array(messages)) if !messages.is_empty() => {
                let outlet = Outlet::Batch(Arc::default());
                messages
                    .iter()
                    .filter_map(|message| self.answer(message, outlet.clone()))
                    .collect()
            }
            Ok(message) => self.answer(&message, Outlet::Single).into_iter().collect(),
            Err(error) => {
                send(&reply(
                    &Value::Null,
                    Err((-32700, format!("Parse error: {error}"))),
                ));
                Vec::new()
            }
        }
    }

    fn answer(self: &Arc<Self>, message: &Value, outlet: Outlet) -> Option<JoinHandle<()>> {
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            if message.get("result").is_none() && message.get("error").is_none() {
                let id = message.get("id").unwrap_or(&Value::Null);
                outlet.send(reply(id, Err((-32600, "Invalid request".to_string()))));
            }
            return None;
        };
        let params = message.get("params").cloned().unwrap_or_else(|| json!({}));
        let Some(id) = message.get("id").cloned() else {
            self.notification(method, &params);
            return None;
        };
        let result = match method {
            "initialize" => {
                self.replies.initialize(&params);
                Ok(initialize_result(&params))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": [tool(&self.base)]})),
            "tools/call" => return Some(self.spawn_call(id, params, outlet)),
            _ => Err((-32601, format!("Method not found: {method}"))),
        };
        outlet.send(reply(&id, result));
        None
    }

    fn notification(&self, method: &str, params: &Value) {
        if method == "notifications/cancelled"
            && let Some(id) = params.get("requestId")
        {
            let turn = self.calls.lock_recover().remove(&id.to_string());
            turn.inspect(|turn| turn.cancel());
        }
    }

    fn spawn_call(self: &Arc<Self>, id: Value, params: Value, outlet: Outlet) -> JoinHandle<()> {
        let began = Instant::now();
        if params["arguments"]["more"].is_null() {
            self.start_worker();
        }
        let server = Arc::clone(self);
        let (begun, begins) = mpsc::channel();
        let running = thread::spawn(move || {
            let call = match (
                server.read_call(&params),
                params["arguments"]["more"].as_str(),
            ) {
                (Err(page), Some(token)) => return server.tell_more(token, page, id, outlet),
                (call, _) => call,
            };
            let meant_to_write = call.is_err() && meant_to_write(&params["arguments"]);
            let steps = call.as_ref().map(|call| call.steps.as_slice());
            let writing = turns::begun(began, &params["arguments"]);
            let carried = call.as_ref().ok().and_then(|c| c.arguments.turn.as_deref());
            let arrival = (server.turns).arrive(
                steps.unwrap_or_default(),
                carried.unwrap_or_default(),
                writing,
            );
            let turn = &arrival.turn;
            server.ask(turn, id, outlet);
            let mut leaving = turn.leaving();
            let owned = &mut leaving.owned;
            let _ = begun.send(());
            for (earlier, told) in arrival.ended {
                turn.said.lock_recover().content.push(text_content(told));
                if let Some(left) = server.left_by(turn, &earlier) {
                    owned.follow(left.of_an_ended_call(), true);
                }
            }
            let resumed = call.as_ref().ok().and_then(|c| c.arguments.resume.clone());
            for earlier in arrival.latest {
                let Some(left) = server.left_by(turn, &earlier) else {
                    break;
                };
                let answered = resumed.as_ref().is_some_and(|t| left.tokens.contains(t));
                if !answered && earlier.unread_at(writing) {
                    owned.follow(left, earlier.unread_at(began));
                }
            }
            let answer = match call {
                Ok(call) => Ok(server.run_call(call, began, owned, turn)),
                Err(refusal) => {
                    if meant_to_write {
                        owned.missed(StepKind::Edit, "a step could not be read".into());
                    }
                    refusal
                }
            };
            server.tell(turn.finish(answer));
        });
        let _ = begins.recv();
        running
    }

    /// Sends the next page of an answer, or lets the request wait for a call
    /// that still runs.
    fn tell_more(&self, token: &str, page: Reply, id: Value, outlet: Outlet) {
        match self.turns.known_as(token).filter(|_| page.is_ok()) {
            Some(turn) => self.ask(&turn, id, outlet),
            None => outlet.send(reply(&id, page)),
        }
    }

    fn ask(&self, turn: &Arc<Turn>, id: Value, outlet: Outlet) {
        let mut calls = self.calls.lock_recover();
        calls.insert(id.to_string(), Arc::clone(turn));
        drop(calls);
        self.tell(turn.ask(id, outlet));
    }

    fn tell(&self, answered: Option<(turns::Asked, Reply)>) {
        if let Some((asked, answer)) = answered {
            self.calls.lock_recover().remove(&asked.id.to_string());
            asked.outlet.send(reply(&asked.id, answer));
        }
    }

    /// Answers a client that has waited long enough with what there is.
    /// `notes` reads what the command that runs has said.
    fn let_go_of(&self, turn: &Turn, notes: &dyn Fn() -> String) {
        let notes = notes();
        let Some(asked) = turn.due(self.patience, &notes) else {
            return;
        };
        let mut said = std::mem::take(&mut *turn.said.lock_recover());
        said.content.push(text_content(turn.goes_on(&notes)));
        let answer = (self.replies).finish(said.content, said.images, &said.reasons);
        self.tell(Some((asked, Ok(answer))));
    }

    /// Whether a command has to stop.
    fn stops(&self, stop: Stop, notes: &dyn Fn() -> String) -> bool {
        self.let_go_of(stop.turn, notes);
        stop.now()
    }

    /// What an earlier call left, once it is done.
    fn left_by(&self, turn: &Turn, earlier: &Arc<Turn>) -> Option<OwnedSteps> {
        turn.waits_for(Some(earlier));
        let left = earlier.left(|| {
            self.let_go_of(turn, &String::new);
            turn.is_ended()
        });
        turn.waits_for(None);
        left
    }

    /// Ends the recordings and Play sessions a cancelled batch started.
    fn end_owned(
        &self,
        owned: &mut OwnedSteps,
        worker: &mut Option<worker::Worker>,
        cwd: &Path,
        turn: &Turn,
    ) {
        let stop = Stop {
            turn,
            cleans_up: true,
        };
        for end in owned.endings() {
            self.run_step(worker, &end, None, cwd, stop);
        }
    }

    /// The arguments of a call, and the options its later steps keep.
    fn call_arguments(
        &self,
        params: &Value,
    ) -> Result<(CallArguments, Map<String, Value>), (i64, String)> {
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        if name != "rbx" {
            let own = crate::cli::jobs::of_roblox(name);
            let own = own.map(|line| format!("; `run` of the tool rbx does it with `{line}`"));
            let own = own.unwrap_or_default();
            return Err((INVALID_PARAMS, format!("Unknown tool: {name}{own}")));
        }
        let invalid =
            |error: serde_json::Error| (INVALID_PARAMS, format!("Invalid arguments: {error}"));
        let mut options: Map<String, Value> = match params.get("arguments") {
            Some(arguments) => serde_json::from_value(arguments.clone()).map_err(invalid)?,
            None => Map::new(),
        };
        let kept = options
            .get("resume")
            .and_then(Value::as_str)
            .map(|token| self.stopped.options(token))
            .unwrap_or_default();
        for (name, value) in kept {
            options.entry(name).or_insert(value);
        }
        let arguments: CallArguments =
            serde_json::from_value(Value::Object(options.clone())).map_err(invalid)?;
        options.retain(|name, _| !matches!(name.as_str(), "run" | "args" | "steps" | "resume"));
        Ok((arguments, options))
    }

    fn read_call(&self, params: &Value) -> Result<Call, Reply> {
        let refuse = |message: String| -> Reply { Err((INVALID_PARAMS, message)) };
        let (mut arguments, options) = self.call_arguments(params).map_err(Err)?;
        if let Some(token) = &arguments.more {
            let given = [&arguments.run, &arguments.args, &arguments.steps];
            if given.iter().any(|given| given.is_some()) || arguments.resume.is_some() {
                return Err(refuse(
                    "Pass more alone to continue a previous reply".into(),
                ));
            }
            return Err(Ok(self.replies.next(token)));
        }
        let batch = arguments.args.is_none() || arguments.resume.is_some();
        let given = given::commands(
            arguments.run.as_ref(),
            arguments.args.as_ref(),
            arguments.steps.as_ref(),
        )
        .map_err(refuse)?;
        let cwd = match arguments.cwd.take() {
            Some(folder) => match folder.strip_prefix("~").ok().zip(home_directory()) {
                Some((below, home)) => home.join(below),
                None => self.base.join(folder),
            },
            None => self.base.clone(),
        };
        if !cwd.is_dir() {
            return Err(Ok(tool_result(
                vec![text_content(format!(
                    "cwd {} is not a folder",
                    cwd.display()
                ))],
                true,
            )));
        }
        let mut steps = given
            .into_iter()
            .enumerate()
            .map(|(index, (args, stdin))| {
                let args = with_step_place(&args, arguments.place.as_deref());
                let args = with_output_mode(args, arguments.output_mode.as_deref());
                Queued {
                    number: index + 1,
                    args: meant(args),
                    stdin: stdin.or_else(|| arguments.stdin.clone()),
                    cwd: cwd.clone(),
                }
            })
            .collect::<Vec<_>>();
        let mut ran = Vec::new();
        if let Some(token) = &arguments.resume {
            (steps, ran) = self.stopped.resume(token, steps).map_err(refuse)?;
        }
        if steps.is_empty() {
            return Err(refuse(given::FORMS.into()));
        }
        let keep = arguments.keep.as_deref().map(checks::read_keep);
        let keep = keep.transpose().map_err(refuse)?;
        for (name, _) in keep.iter().flat_map(|check| &check.values) {
            let slot = format!("{{{name}}}");
            let has = |args: &[String], stdin: &Option<String>| {
                args.iter().chain(stdin).any(|text| text.contains(&slot))
            };
            if !steps.iter().any(|step| has(&step.args, &step.stdin))
                && !ran.iter().any(|ran| has(&ran.line.args, &ran.line.stdin))
            {
                return Err(refuse(format!("No step has {slot} for the value {name}")));
            }
        }
        Ok(Call {
            batch,
            options,
            arguments,
            cwd,
            steps,
            ran,
            keep,
        })
    }

    fn run_call(&self, call: Call, began: Instant, owned: &mut OwnedSteps, turn: &Turn) -> Value {
        let Call {
            batch,
            mut options,
            arguments,
            cwd,
            steps,
            mut ran,
            keep,
        } = call;
        let opened = self.memory.open();
        let mut as_sent = steps;
        let steps = with_values(&as_sent, keep.as_ref());
        let held = owned.told_before();
        let mut worker = None;
        let stop = Stop {
            turn,
            cleans_up: false,
        };
        let mut refused = self.refused(&mut worker, &steps, stop);
        let mut failed = false;
        let mut failures = Vec::new();
        let mut told: Vec<(usize, String)> = Vec::new();
        let mut skipped = Vec::new();
        let mut unmade = Unmade::default();
        let mut gaps = Vec::new();
        let mut rest = Vec::new();
        let numbered =
            steps.len() > 1 && (arguments.output_mode.as_deref()).is_none_or(|mode| mode == "text");
        for (index, (step, sent)) in steps.iter().zip(&mut as_sent).enumerate() {
            let kind = step_kind(&step.args);
            if let Some(answer) = refused.remove(&index) {
                unmade.add(kind, step);
                owned.failed(kind, &step.args);
                failures.push(step.number);
                gaps.push((rest.len(), step.number));
                failed = true;
                let mut said = turn.said.lock_recover();
                said.reasons.push(reason(step.number, &answer));
                let answer = format!("step {}: {answer}", step.number);
                said.content.push(text_content(answer));
                continue;
            }
            let mut args = step.args.clone();
            let cancelled_now = turn.is_cancelled();
            let owned_cleanup = owned.cleanup(&args);
            let runs = if turn.is_ended() {
                false
            } else if cancelled_now {
                owned_cleanup
            } else {
                !owned.holds(kind, &args)
            };
            if !runs {
                unmade.add(kind, step);
                owned.skipped(kind, &step.args);
                skipped.push(step.number);
                rest.push(sent.clone());
                continue;
            }
            if owned_cleanup {
                owned.pin_cleanup(&mut args, cancelled_now);
            }
            let projection = step_projection(&mut args);
            let later = steps[index + 1..].iter().map(|step| step.number);
            turn.begins((steps.len() > 1).then_some(step.number), later.collect());
            let queued = began.elapsed();
            let acquiring = Instant::now();
            if arguments.timing
                && self.use_workers
                && worker.is_none()
                && worker::uses_persistent_worker(&args)
            {
                worker = self.take_worker().ok();
            }
            let startup = acquiring.elapsed();
            let executing = Instant::now();
            let mut again = self.replay(
                step,
                &mut Running {
                    worker: &mut worker,
                    turn,
                    owned: &mut *owned,
                    images: arguments.images,
                },
            );
            let mut answer = match &mut again {
                Some(again) => Step {
                    text: std::mem::take(&mut again.text),
                    failed: again.failed,
                    cancelled: stop.now(),
                },
                None => self.run_step(
                    &mut worker,
                    &args,
                    step.stdin.as_deref(),
                    &step.cwd,
                    Stop {
                        turn,
                        cleans_up: owned_cleanup,
                    },
                ),
            };
            let mut said = turn.said.lock_recover();
            let turns::Said {
                content,
                images,
                reasons,
            } = &mut *said;
            let started = self.memory.note_session(&args, &answer);
            let early = unmade.seen_by(kind, step, answer.failed);
            let due_again = early || due_again(kind, answer.failed, &rest);
            if due_again {
                rest.push(sent.clone());
            } else if !answer.failed && queue::turn_of(&args).is_none() {
                sent.args.extend(started.taken);
                let lines = match &mut again {
                    Some(again) => std::mem::take(&mut again.lines),
                    None => vec![Line {
                        args: sent.args.clone(),
                        stdin: sent.stdin.clone(),
                        answer: (keep.is_some() && !started.joined)
                            .then(|| checks::facts(&args, &answer.text)),
                    }],
                };
                let errors = checks::errors(&answer.text);
                let also = checks::came_with(&args, &answer.text).names;
                ran.extend(lines.into_iter().map(|line| Ran {
                    number: step.number,
                    line,
                    errors: errors.clone(),
                    also: also.clone(),
                }));
            }
            owned.after(&args, &answer);
            if answer.failed {
                failed = true;
                unmade.add(kind, step);
                say_once(numbered, &mut told, step.number, &mut answer.text);
                reasons.push(reason(step.number, &answer.text));
                if steps.len() > 1 {
                    failures.push(step.number);
                    if !due_again {
                        gaps.push((rest.len(), step.number));
                    }
                }
            }
            if arguments.images != Some(Images::None) {
                let captures = match again {
                    Some(again) => again.images,
                    None => extract_step_images(
                        &args,
                        &answer.text,
                        &step.cwd,
                        self.replies.image_limit(),
                        arguments.images == Some(Images::Full),
                    ),
                };
                add_images(
                    images,
                    captures,
                    content.len(),
                    arguments.images == Some(Images::Last),
                );
            }
            let text = match projection {
                None => without_launch_nonce(&args, answer.text),
                fields => project_step_output(answer.text, fields),
            };
            content.push(text_content(under_number(text, numbered.then_some(step))));
            if arguments.timing {
                content.push(text_content(json!({"step":step.number,"batchQueueMs":queued.as_millis(),"workerStartupMs":startup.as_millis(),"executionMs":executing.elapsed().as_millis()}).to_string()));
            }
        }
        if batch && turn.is_cancelled() {
            self.end_owned(owned, &mut worker, &cwd, turn);
        }
        let worker_version = worker.as_ref().and_then(|w| w.version.clone());
        if let Some(worker) = worker {
            self.return_worker(worker);
        }
        let notice = self.update_notice(&cwd, stop, worker_version.as_deref());
        let mut said = std::mem::take(&mut *turn.said.lock_recover());
        let content = &mut said.content;
        if !failures.is_empty() || !skipped.is_empty() {
            let resumes = !rest.is_empty() || keep.is_some() && !gaps.is_empty();
            let more = resumes
                || !(skipped.is_empty() && unmade.reads.is_empty() && owned.play.is_empty());
            let mut message = failure_note(
                failures,
                skipped,
                unmade.reads,
                &held,
                !owned.play.is_empty(),
            );
            if resumes {
                options.insert("turn".to_string(), json!(turn.carried()));
                message.push_str(&self.stopped.keep(
                    options,
                    rest,
                    gaps,
                    ran.clone(),
                    &mut owned.tokens,
                ));
            }
            failed |= more;
            said.reasons.extend(more.then(|| message.clone()));
            content.push(text_content(message));
        }
        if let Some(check) = keep.filter(|_| !failed) {
            let name = check.name.clone();
            let kept = replay::keep(check, ran, &opened, &cwd);
            content.push(text_content(
                kept.unwrap_or_else(|error| format!("{name} is not kept: {error:#}")),
            ));
        }
        let overlap = self.calls.lock_recover().len() > 1;
        if let Some(hint) = record_single_step_streak(
            &mut self.single_step_streak.lock_recover(),
            &steps[0].args,
            began,
            steps.len() != 1 || failed || overlap,
        ) {
            content.push(text_content(hint.to_string()));
        }
        content.extend(self.condition_hint(&steps));
        content.extend(notice);
        (self.replies).finish(said.content, said.images, &said.reasons)
    }

    /// Says once how to wait for a condition, after a wait for a fixed time.
    fn condition_hint(&self, steps: &[Queued]) -> Option<Value> {
        let waits_a_fixed_time = |args: &[String]| {
            matches!(step_subcommand(args), Some((i, "wait")) if args.get(i + 1).is_some_and(|s| {
                crate::studio::automation::fixed_wait_seconds(s).is_some()
            }))
        };
        let hint = !self.suggested_conditions.load(Ordering::Relaxed)
            && steps.iter().any(|step| waits_a_fixed_time(&step.args))
            && !self.suggested_conditions.swap(true, Ordering::Relaxed);
        hint.then(|| text_content("Wait for readiness with wait --server EXPR --result EXPR, wait -p 1 Shop.Window --shot or inp wait-for PATH 5s. Clicks, --read, --result and --shot on a client need no wait before them: they wait for a still screen.".into()))
    }

    fn update_notice(&self, cwd: &Path, stop: Stop, worker_version: Option<&str>) -> Option<Value> {
        let notice = crate::app::update::take_mcp_update_notice()?;
        let version = self.run_step_subprocess(&["--version".into()], None, cwd, stop);
        let installed = version.text.split_whitespace().nth(1).unwrap_or_default();
        if version.failed || semver::Version::parse(installed).is_err() {
            return None;
        }
        let reload = reload_notice(crate::app::build::VERSION, worker_version, installed);
        if reload.is_some() {
            self.shutdown_workers();
        }
        Some(text_content(reload.unwrap_or(notice)))
    }

    fn refused(
        &self,
        worker: &mut Option<worker::Worker>,
        steps: &[Queued],
        stop: Stop,
    ) -> HashMap<usize, String> {
        let mut refused = HashMap::new();
        if !self.use_workers || steps.len() < 2 || stop.now() {
            return refused;
        }
        for (index, step) in steps.iter().enumerate() {
            if worker::is_update_command(&step.args)
                || matches!(step_subcommand(&step.args), Some((_, "plugin")))
            {
                break;
            }
            let input = step.stdin.as_deref();
            let answer = self.run_in_worker(worker, &step.args, input, &step.cwd, stop, true);
            let Some(answer) = answer.filter(|_| worker.is_some()) else {
                break;
            };
            if answer.failed {
                let told = given::shell_line(&step.args);
                refused.insert(index, told.unwrap_or(answer.text));
            } else if let Some(error) = replay::asks_wrongly(step) {
                refused.insert(index, error);
            }
        }
        refused
    }

    fn run_step(
        &self,
        worker: &mut Option<worker::Worker>,
        args: &[String],
        input: Option<&str>,
        cwd: &Path,
        stop: Stop,
    ) -> Step {
        stop.turn.runs(args);
        let of_turn = match option_value(args, &["--turn"]) {
            named if named.is_empty() => stop.turn.carried(),
            named => named,
        };
        let copy = crate::automation::turn::works_in(&of_turn, cwd);
        let cwd = copy.as_deref().unwrap_or(cwd);
        let args = &stop.turn.carry(args);
        let in_worker = if worker::is_update_command(args) {
            if let Some(active) = worker.take() {
                active.shutdown();
            }
            self.shutdown_workers();
            None
        } else if self.use_workers && worker::uses_persistent_worker(args) {
            self.run_in_worker(worker, args, input, cwd, stop, false)
        } else {
            None
        };
        let mut step =
            in_worker.unwrap_or_else(|| self.run_step_subprocess(args, input, cwd, stop));
        if step.failed
            && let Some(told) = given::shell_line(args)
        {
            step.text = told;
        }
        step
    }

    fn run_in_worker(
        &self,
        worker: &mut Option<worker::Worker>,
        args: &[String],
        input: Option<&str>,
        cwd: &Path,
        stop: Stop,
        check: bool,
    ) -> Option<Step> {
        for attempt in 0..2 {
            let active = match worker.as_mut() {
                Some(active) if active.is_alive() => active,
                _ => {
                    *worker = None;
                    let spawned = if attempt == 0 {
                        self.take_worker()
                    } else {
                        self.spawn_worker()
                    };
                    worker.insert(spawned.ok()?)
                }
            };
            let notes = active.notes();
            match active.run_step(args, input, cwd, &|| self.stops(stop, &notes), check) {
                worker::WorkerRun::Completed(step) => {
                    if !active.is_alive() {
                        *worker = None;
                    }
                    return Some(step);
                }
                worker::WorkerRun::BrokenBeforeStart => {
                    *worker = None;
                }
            }
        }
        None
    }

    fn run_step_subprocess(
        &self,
        args: &[String],
        input: Option<&str>,
        cwd: &Path,
        stop: Stop,
    ) -> Step {
        let mut command = Command::new(&self.program);
        command
            .args(args)
            .current_dir(cwd)
            .env("RENIUM_AGENT_CLI", "1")
            .env("RENIUM_VIA_MCP", std::process::id().to_string())
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                return Step {
                    text: format!("Could not start {}: {error}", self.program.display()),
                    failed: true,
                    cancelled: false,
                };
            }
        };
        #[cfg(windows)]
        self.job.adopt(&child);
        if let (Some(input), Some(mut pipe)) = (input, child.stdin.take()) {
            let input = input.to_owned();
            thread::spawn(move || {
                let _ = pipe.write_all(input.as_bytes());
            });
        }
        let stdout = Capture::start(child.stdout.take());
        let stderr = Capture::start(child.stderr.take());
        let ending = wait(&mut child, &|| self.stops(stop, &String::new));
        let drained = Instant::now() + OUTPUT_DRAIN;
        let output = [stdout.finish(drained), stderr.finish(drained)];
        let mut text = output
            .iter()
            .map(|part| part.trim_end())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let cancelled = matches!(ending, Ending::Cancelled);
        let note = match ending {
            Ending::Exited(status) if status.success() => {
                return Step {
                    text,
                    failed: false,
                    cancelled: false,
                };
            }
            Ending::Exited(_) if !text.is_empty() => None,
            Ending::Exited(status) => Some(match status.code() {
                Some(code) => format!("rbx exited with code {code}"),
                None => "rbx was stopped by a signal".to_string(),
            }),
            Ending::TimedOut => Some(format!(
                "rbx did not finish within {} minutes and was stopped",
                COMMAND_TIMEOUT.as_secs() / 60
            )),
            Ending::Cancelled => None,
            Ending::Lost(error) => Some(format!("Could not wait for rbx: {error}")),
        };
        if let Some(note) = note {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&note);
        }
        Step {
            text,
            failed: true,
            cancelled,
        }
    }
}

fn wait(child: &mut Child, stops: &dyn Fn() -> bool) -> Ending {
    let deadline = Instant::now() + COMMAND_TIMEOUT;
    let mut pause = Duration::from_millis(1);
    let ending = loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ending::Exited(status),
            Ok(None) if stops() => break Ending::Cancelled,
            Ok(None) if Instant::now() >= deadline => break Ending::TimedOut,
            Ok(None) => {}
            Err(error) => break Ending::Lost(error),
        }
        thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(20));
    };
    let _ = child.kill();
    let _ = child.wait();
    ending
}

struct Capture {
    bytes: Arc<Mutex<Vec<u8>>>,
    done: mpsc::Receiver<()>,
}

impl Capture {
    fn start(pipe: Option<impl Read + Send + 'static>) -> Self {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let (finished, done) = mpsc::channel();
        if let Some(mut pipe) = pipe {
            let sink = Arc::clone(&bytes);
            thread::spawn(move || {
                let mut chunk = [0; 8192];
                loop {
                    match pipe.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(read) => sink.lock_recover().extend_from_slice(&chunk[..read]),
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
                let _ = finished.send(());
            });
        }
        Self { bytes, done }
    }

    fn finish(self, deadline: Instant) -> String {
        let _ = self
            .done
            .recv_timeout(deadline.saturating_duration_since(Instant::now()));
        let bytes = std::mem::take(&mut *self.bytes.lock_recover());
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

fn initialize_result(params: &Value) -> Value {
    let version = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .filter(|version| PROTOCOL_VERSIONS.contains(version))
        .unwrap_or(PROTOCOL_VERSIONS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": {"tools": {}},
        "serverInfo": {"name": "renium", "version": crate::app::build::VERSION},
    })
}

const MAX_INLINE_IMAGE_BYTES: usize = 4 * 1024 * 1024;

fn text_content(text: String) -> Value {
    json!({"type": "text", "text": text})
}

fn tool_result(content: Vec<Value>, failed: bool) -> Value {
    json!({"content": content, "isError": failed})
}

fn step_captures_screenshot(args: &[String]) -> bool {
    if args
        .iter()
        .any(|a| matches!(a.as_str(), "--help" | "-h" | "--no-review"))
    {
        return false;
    }
    if matches!(
        step_subcommand(args).map(|(_, cmd)| cmd),
        Some(
            "sc" | "shot"
                | "screenshot"
                | "terrain"
                | "re"
                | "record-end"
                | "rf"
                | "record-frames"
                | "record-review"
        )
    ) {
        return true;
    }
    args.iter().any(|arg| {
        matches!(
            arg.split('=').next(),
            Some("--shot" | "--frames-ms" | "--failure-shot")
        )
    })
}

// Project only after the host has the capture paths and session ownership.
fn step_projection(args: &mut Vec<String>) -> Option<Vec<String>> {
    let given = |args: &[String]| {
        args.iter()
            .position(|a| a == "--fields" || a.starts_with("--fields="))
    };
    given(args)?;
    if !step_captures_screenshot(args)
        && !is_record_start_step(args)
        && !matches!(step_subcommand(args), Some((_, "play" | "test" | "gfx")))
    {
        return None;
    }
    let mut fields = Vec::new();
    while let Some(index) = given(args) {
        let raw = option_value(args, &["--fields"]);
        if raw.is_empty() || raw.starts_with('-') {
            break;
        }
        let count = if args[index] == "--fields" { 2 } else { 1 };
        args.drain(index..index + count);
        fields.extend(raw.split(',').map(|s| s.trim().to_owned()));
    }
    (!fields.is_empty()).then_some(fields)
}

fn project_step_output(text: String, projection: Option<Vec<String>>) -> String {
    if let Some(fields) = projection
        && let Some(value) = step_output(&text)
    {
        crate::app::output::project_fields(&value, &fields).to_string()
    } else {
        text
    }
}

/// What came after a skipped step may have needed it, and what acts in Play
/// is due again once a skipped start has run.
fn due_again(kind: StepKind, failed: bool, skipped: &[Queued]) -> bool {
    let missed = failed && !skipped.is_empty();
    match kind {
        StepKind::Read | StepKind::Check => missed,
        StepKind::Look | StepKind::Session => {
            missed || skipped.iter().any(|step| is_play_start_step(&step.args))
        }
        _ => false,
    }
}

/// What went wrong in a step, in a line.
fn reason(number: usize, answer: &str) -> String {
    let told = answer.lines().find(|line| line.contains("error"));
    format!(
        "step {number} failed: {}",
        checks::cut(told.unwrap_or(answer), 300)
    )
}

/// Whether a refused call may have held a write that later calls build on.
fn meant_to_write(arguments: &Value) -> bool {
    let given = |name| arguments.get(name);
    let steps = given::commands(given("run"), given("args"), given("steps"));
    arguments["resume"].is_string()
        || steps.map_or(true, |steps| {
            steps.iter().any(|(args, _)| step_kind(args).writes())
        })
}

/// Points to the step that failed in the same words before.
fn say_once(numbered: bool, told: &mut Vec<(usize, String)>, number: usize, answer: &mut String) {
    if !numbered {
        return;
    }
    match told.iter().find(|(_, before)| before == answer) {
        Some((before, _)) => *answer = format!("error: the same as step {before}"),
        None => told.push((number, answer.clone())),
    }
}

fn under_number(answer: String, step: Option<&Queued>) -> String {
    match step {
        Some(step) => format!("step {}: {answer}", step.number),
        None => answer,
    }
}

/// The edits a batch did not make, and the reads that ran without them.
#[derive(Default)]
struct Unmade {
    any: bool,
    reads: Vec<usize>,
}

impl Unmade {
    fn add(&mut self, kind: StepKind, step: &Queued) {
        self.any = self.any || kind.writes() && uses_files(&step.args);
    }

    /// Whether a step read the files without one of those edits.
    fn seen_by(&mut self, kind: StepKind, step: &Queued, failed: bool) -> bool {
        let seen = self.any && kind.reads() && uses_files(&step.args);
        if seen && !failed {
            self.reads.push(step.number);
        }
        seen
    }
}

fn failure_note(
    failures: Vec<usize>,
    skipped: Vec<usize>,
    unedited_reads: Vec<usize>,
    held: &str,
    play_open: bool,
) -> String {
    let mut parts = Vec::new();
    if !held.is_empty() && !skipped.is_empty() {
        parts.push(format!("in an earlier call {held}"));
    }
    if !failures.is_empty() {
        parts.push(format!("{} failed", named(failures.into_iter())));
    }
    if !skipped.is_empty() {
        parts.push(format!("skipped {}", named(skipped.into_iter())));
    }
    if !unedited_reads.is_empty() {
        parts.push(format!(
            "{} read the files without that edit",
            named(unedited_reads.into_iter())
        ));
    }
    if play_open {
        parts.push("Play stays open".to_string());
    }
    parts.join("; ")
}

/// Puts the pictures of a step beside its text; `only_last` drops the ones
/// before it.
fn add_images(
    images: &mut Vec<replies::Image>,
    mut captures: Vec<replies::Image>,
    beside: usize,
    only_last: bool,
) {
    for image in &mut captures {
        image.beside = beside;
    }
    if only_last && !captures.is_empty() {
        images.clear();
    }
    images.extend(captures);
}

/// The steps with a kept check's values in their slots.
fn with_values(steps: &[Queued], check: Option<&checks::Check>) -> Vec<Queued> {
    let mut steps = steps.to_vec();
    for text in steps
        .iter_mut()
        .flat_map(|step| step.args.iter_mut().chain(&mut step.stdin))
    {
        if let Some(check) = check {
            *text = checks::filled(text, &check.values);
        }
    }
    steps
}

fn without_launch_nonce(args: &[String], text: String) -> String {
    if !is_play_start_step(args) || option_value(args, &["--output-mode"]) == "json" {
        return text;
    }
    match step_output(&text)
        .as_ref()
        .and_then(|value| value["launchNonce"].as_str())
    {
        Some(nonce) => text.replacen(&format!("\"launchNonce\":\"{nonce}\","), "", 1),
        None => text,
    }
}

fn collect_image_paths_from_json(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for key in [
                "outputPath",
                "path",
                "screenshot",
                "shot",
                "file",
                "review",
                "framesReview",
                "more",
                "jumpsPicture",
                "devices",
                "clients",
            ] {
                if let Some(entry) = map.get(key) {
                    match entry {
                        Value::String(s) if is_image_file_name(s) => out.push(s.clone()),
                        Value::Object(_) | Value::Array(_) => {
                            collect_image_paths_from_json(entry, out);
                        }
                        _ => {}
                    }
                }
            }
            if let Some(shots) = map.get("screenshots") {
                collect_image_paths_from_json(shots, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                match item {
                    Value::String(s) if is_image_file_name(s) => out.push(s.clone()),
                    _ => collect_image_paths_from_json(item, out),
                }
            }
        }
        _ => {}
    }
}

fn mime_type_for_image(path: &Path) -> Option<&'static str> {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => Some("image/png"),
        Some("jpg" | "jpeg") => Some("image/jpeg"),
        _ => None,
    }
}

fn extract_step_images(
    args: &[String],
    output: &str,
    cwd: &Path,
    limit: usize,
    full: bool,
) -> Vec<replies::Image> {
    if !step_captures_screenshot(args) {
        return Vec::new();
    }
    // A crop and a frame of a video were asked for to see detail, and a sheet
    // of frames is shrunk as it is made.
    let detail = full
        || args
            .iter()
            .any(|arg| matches!(arg.split('=').next(), Some("--crop" | "--levels")))
        || matches!(
            step_subcommand(args),
            Some((
                _,
                "re" | "rf" | "record-end" | "record-frames" | "record-review"
            ))
        );
    let mut raw_paths = Vec::new();
    if let Some(value) = step_output(output) {
        collect_image_paths_from_json(&value, &mut raw_paths);
        // Compact input replies confirm the requested path with shot:true.
        // Never open a previous run's file after a failed shot or a help call.
        if value["shot"] == true {
            raw_paths.push(option_value(args, &["--shot"]));
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut blocks = Vec::new();
    for raw in raw_paths {
        let candidate = PathBuf::from(&raw);
        let full = if candidate.is_absolute() {
            candidate
        } else {
            cwd.join(candidate)
        };
        let key = full.to_string_lossy().to_ascii_lowercase();
        if !seen.insert(key) || !full.is_file() {
            continue;
        }
        let Some(mime) = mime_type_for_image(&full) else {
            continue;
        };
        let sheet = full
            .parent()
            .is_some_and(|folder| folder.extension().is_some_and(|name| name == "review"));
        let mut image = replies::capture(&full, mime, limit, detail || sheet);
        if option_value(args, &["--output-mode"]) == "json" {
            image.own_path = None;
        }
        blocks.push(image);
    }
    blocks
}

fn reply(id: &Value, result: Reply) -> Value {
    match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err((code, message)) => {
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
        }
    }
}

/// stdout carries only protocol messages, one per line.
fn send(message: &Value) {
    let mut line = message.to_string();
    line.push('\n');
    let mut stdout = io::stdout().lock();
    let _ = stdout
        .write_all(line.as_bytes())
        .and_then(|()| stdout.flush());
}

fn with_output_mode(mut args: Vec<String>, mode: Option<&str>) -> Vec<String> {
    if let Some(mode) = mode
        && !args
            .iter()
            .any(|a| a == "--output-mode" || a.starts_with("--output-mode="))
    {
        args.insert(0, format!("--output-mode={mode}"));
    }
    args
}

fn with_step_place(args: &[String], place: Option<&str>) -> Vec<String> {
    let Some(place) = place.map(str::trim).filter(|place| !place.is_empty()) else {
        return args.to_vec();
    };
    let has_place = args
        .iter()
        .any(|arg| arg == "--place" || arg.starts_with("--place="));
    if has_place {
        return args.to_vec();
    }
    let mut pinned = Vec::with_capacity(args.len() + 2);
    pinned.push("--place".to_string());
    pinned.push(place.to_string());
    pinned.extend(args.iter().cloned());
    pinned
}

#[derive(Clone, Copy, Default, PartialEq, PartialOrd)]
enum Hold {
    #[default]
    Nothing,
    /// After a write that failed in an earlier call: a Play start, until a
    /// write goes through.
    Starts,
    /// After a failed check or act: what pushes, saves or publishes.
    Pushes,
    /// After a write that failed or was skipped: a Play start as well.
    PushesAndStarts,
}

#[derive(Clone)]
struct LostGround {
    cause: String,
    /// Whether there is no Play at all, or an older one.
    no_play: bool,
    /// Whether steps that act in that Play or end it wait, so that it stays.
    waits: bool,
    /// Whether the agent may have read of it.
    known: bool,
}

#[derive(Clone, Default)]
struct OwnedSteps {
    hold: Hold,
    /// What set the hold, as a later call tells it.
    cause: String,
    /// The places whose Play is not as the steps after a failed click, wait,
    /// walk or start need it, each with that step.
    ground: HashMap<String, LostGround>,
    tokens: Vec<String>,
    play: HashMap<String, PlayCleanup>,
    recording: HashMap<String, String>,
    graphics: HashMap<(String, String), Value>,
}

fn option_value(args: &[String], names: &[&str]) -> String {
    args.iter()
        .enumerate()
        .find_map(|(i, arg)| {
            if names.contains(&arg.as_str()) {
                args.get(i + 1).cloned()
            } else if let Some((key, value)) = arg.split_once('=') {
                names.contains(&key).then(|| value.to_owned())
            } else {
                names
                    .iter()
                    .filter(|name| name.len() == 2)
                    .find_map(|name| arg.strip_prefix(name).map(str::to_owned))
            }
        })
        .unwrap_or_default()
}

#[derive(Clone)]
struct PlayCleanup {
    nonce: String,
    stop: Vec<String>,
}

impl PlayCleanup {
    fn from_start(args: &[String], text: &str, place: &str) -> Option<Self> {
        let value = step_output(text)?;
        if value["alreadyRunning"] == true || value["stopped"] == true {
            return None;
        }
        let nonce = value["launchNonce"]
            .as_str()
            .filter(|n| !n.is_empty())?
            .to_owned();
        let mut stop = with_step_place(&["play".into(), "-x".into()], Some(place));
        let pending = value["fixture"]["pending"] == true;
        for flag in [
            "--daemon",
            "--project",
            "--bridge-ports",
            "--fixture",
            "--teardown",
        ] {
            if !pending && matches!(flag, "--fixture" | "--teardown") {
                continue;
            }
            let arg = option_value(args, &[flag]);
            if !arg.is_empty() {
                stop.extend([flag.into(), arg]);
            }
        }
        stop.extend(["--owned-launch".into(), nonce.clone()]);
        Some(Self { nonce, stop })
    }
}

impl OwnedSteps {
    /// Goes on where an earlier call ended. `unread` tells that its answer
    /// cannot have been read, otherwise it is only likely.
    fn follow(&mut self, earlier: Self, unread: bool) {
        if matches!(earlier.hold, Hold::Starts | Hold::PushesAndStarts) {
            self.hold = if unread { earlier.hold } else { Hold::Starts };
            self.cause = earlier.cause;
        }
        self.ground
            .extend(earlier.ground.into_iter().map(|(place, lost)| {
                let known = lost.known || !unread;
                (place, LostGround { known, ..lost })
            }));
        self.tokens.extend(earlier.tokens);
        self.play.extend(earlier.play);
        self.recording.extend(earlier.recording);
        self.graphics.extend(earlier.graphics);
    }

    /// What goes on after a call was ended. What it did not get to holds nothing
    /// back.
    fn of_an_ended_call(self) -> Self {
        Self {
            tokens: self.tokens,
            play: self.play,
            recording: self.recording,
            graphics: self.graphics,
            ..Self::default()
        }
    }

    /// The commands that end the recordings and Play sessions left open.
    fn endings(&mut self) -> Vec<Vec<String>> {
        let recordings = self.recording.drain();
        let mut ends = recordings
            .map(|(id, _)| vec!["re".into(), id, "--no-review".into()])
            .collect::<Vec<_>>();
        ends.extend(self.play.drain().map(|(_, play)| play.stop));
        ends
    }

    /// What an earlier call left undone.
    fn told_before(&self) -> String {
        let lost = self.ground.values().next().map(|lost| &lost.cause);
        match lost {
            Some(lost) if self.cause.is_empty() => lost.clone(),
            _ => self.cause.clone(),
        }
    }

    fn holds(&self, kind: StepKind, args: &[String]) -> bool {
        match kind {
            StepKind::Push => self.hold >= Hold::Pushes,
            StepKind::Start if matches!(self.hold, Hold::Starts | Hold::PushesAndStarts) => true,
            _ => self.lost_ground(kind, args).is_some(),
        }
    }

    fn lost_ground(&self, kind: StepKind, args: &[String]) -> Option<&String> {
        let lost = self.ground.get(&option_value(args, &["--place"]))?;
        let needs = match queue::ground(args) {
            Ground::Lays if kind == StepKind::Start => {
                lost.waits && !(lost.known && restarts_play(args))
            }
            Ground::Lays | Ground::Needs => true,
            Ground::Asks => lost.no_play,
            Ground::Ends => (lost.waits || !lost.no_play) && !lost.known,
            Ground::Leaves => false,
        };
        needs.then_some(&lost.cause)
    }

    fn failed(&mut self, kind: StepKind, args: &[String]) {
        self.lacks(kind, args, format!("`{}` failed", shown(args)));
    }

    fn skipped(&mut self, kind: StepKind, args: &[String]) {
        let cause = self.lost_ground(kind, args).unwrap_or(&self.cause);
        let why = match cause.as_str() {
            "" => String::new(),
            cause => format!("{cause}, so "),
        };
        self.lacks(kind, args, format!("{why}`{}` did not run", shown(args)));
        if queue::ground(args) != Ground::Leaves
            && let Some(lost) = self.ground.get_mut(&option_value(args, &["--place"]))
        {
            lost.waits |= !lost.no_play;
        }
    }

    fn lacks(&mut self, kind: StepKind, args: &[String], cause: String) {
        if queue::ground(args) == Ground::Lays {
            let place = option_value(args, &["--place"]);
            let no_play = is_play_start_step(args);
            let before = self.ground.get(&place);
            if no_play || before.is_none() {
                let lost = LostGround {
                    cause: cause.clone(),
                    no_play,
                    waits: before.is_some_and(|lost| lost.waits),
                    known: false,
                };
                self.ground.insert(place, lost);
            }
        }
        self.missed(kind, cause);
    }

    fn missed(&mut self, kind: StepKind, cause: String) {
        let hold = match kind {
            StepKind::Read | StepKind::Look => Hold::Nothing,
            _ if kind.writes() || self.hold == Hold::Starts => Hold::PushesAndStarts,
            _ => Hold::Pushes,
        };
        if hold > self.hold {
            self.hold = hold;
            self.cause = cause;
        }
    }

    fn after(&mut self, args: &[String], step: &Step) {
        let start = is_play_start_step(args) && !step.cancelled;
        let answer = step_output(&step.text)
            .filter(|_| start)
            .unwrap_or_default();
        // A push went through where the Play after it came up.
        let launched = answer["alreadyRunning"] == true || answer["launchNonce"].is_string();
        if step.failed {
            let kind = if launched {
                StepKind::Start
            } else {
                step_kind(args)
            };
            self.failed(kind, args);
            if launched
                && answer["stopped"] != true
                && let Some(lost) = self.ground.get_mut(&option_value(args, &["--place"]))
            {
                lost.no_play = false;
            }
        } else if self.hold == Hold::Starts && step_kind(args).writes() {
            self.hold = Hold::Nothing;
            self.cause.clear();
        }
        let studio_closed = [NOT_OPEN, STUDIO_CLOSED, ENDED]
            .iter()
            .any(|said| step.text.contains(said));
        if !step.failed && (start || is_play_stop_step(args)) {
            self.ground.remove(&option_value(args, &["--place"]));
        }
        if studio_closed || start && (answer["stopped"] == true || step.failed && !launched) {
            self.play.remove(&option_value(args, &["--place"]));
        }
        if start || !step.failed {
            self.observe(args, &step.text);
        }
    }

    fn observe(&mut self, args: &[String], text: &str) {
        let place = option_value(args, &["--place"]);
        if is_play_start_step(args) {
            if let Some(cleanup) = PlayCleanup::from_start(args, text, &place) {
                self.play.insert(place, cleanup);
            }
        } else if is_play_stop_step(args) || queue::turn_of(args).is_some_and(|turn| turn.end) {
            self.play.remove(&place);
        } else if is_record_start_step(args) {
            if let Some(value) = step_output(text)
                && let Some(id) = value["recordingId"].as_str()
            {
                self.recording.insert(id.to_owned(), place);
            }
        } else if is_record_end_step(args) {
            if let Some(value) = step_output(text)
                && let Some(id) = value["recordingId"].as_str()
            {
                self.recording.remove(id);
            }
        } else if matches!(step_subcommand(args), Some((_, "gfx"))) {
            let key = (place, option_value(args, &["--player", "-p"]));
            if args.iter().any(|a| a == "restore") {
                self.graphics.remove(&key);
            } else if let Some(value) = step_output(text)
                && value["changed"].as_array().is_some_and(|s| !s.is_empty())
            {
                let previous = self.graphics.entry(key).or_insert_with(|| value.clone());
                if previous["runtimeId"] != value["runtimeId"] {
                    *previous = value;
                    return;
                }
                previous["settings"] = value["settings"].clone();
                for name in value["changed"].as_array().unwrap() {
                    let changed = previous["changed"].as_array_mut().unwrap();
                    if !changed.contains(name) {
                        changed.push(name.clone());
                    }
                }
            }
        }
    }
    fn recording_id(&self, args: &[String], place: &str) -> Option<&String> {
        if self.recording.is_empty() {
            return None;
        }
        let crate::cli::Commands::RecordEnd(end) = crate::cli::queue::read(args).ok()? else {
            return None;
        };
        if let Some(id) = end.recording_id {
            return self
                .recording
                .get_key_value(&id)
                .filter(|(_, location)| *location == place)
                .map(|(id, _)| id);
        }
        let mut ids = self
            .recording
            .iter()
            .filter(|(_, location)| *location == place);
        let (id, _) = ids.next()?;
        ids.next().is_none().then_some(id)
    }

    fn pin_cleanup(&self, args: &mut Vec<String>, recovering: bool) {
        let place = option_value(args, &["--place"]);
        if is_play_stop_step(args) {
            if let Some(play) = self.play.get(&place) {
                args.extend(["--owned-launch".into(), play.nonce.clone()]);
            }
        } else if is_record_end_step(args) {
            if let Some(id) = self.recording_id(args, &place)
                && !args.contains(id)
            {
                args.push(id.clone());
            }
        } else if recovering
            && matches!(step_subcommand(args), Some((_, "gfx")))
            && let Some(guard) = self
                .graphics
                .get(&(place, option_value(args, &["--player", "-p"])))
        {
            args.extend(["--restore-guard".into(), guard.to_string()]);
        }
    }

    fn cleanup(&self, args: &[String]) -> bool {
        let place = option_value(args, &["--place"]);
        (is_record_end_step(args) && self.recording_id(args, &place).is_some())
            || (is_play_stop_step(args) && self.play.contains_key(&place))
            || (matches!(step_subcommand(args), Some((_, "gfx")))
                && args.iter().any(|a| a == "restore")
                && self
                    .graphics
                    .contains_key(&(place, option_value(args, &["--player", "-p"]))))
    }
}

/// A step as a reply names it, without the options the call gave every step.
fn shown(args: &[String]) -> String {
    let at = step_subcommand(args).map_or(0, |(at, _)| at);
    checks::shown(&args[at..])
}

fn reload_notice(host: &str, worker: Option<&str>, installed: &str) -> Option<String> {
    if installed == host && worker.is_none_or(|v| v == installed) {
        return None;
    }
    let worker = worker.unwrap_or("unknown");
    Some(format!(
        "[renium] MCP host {host}, worker {worker}, installed CLI {installed}. Reconnect the renium MCP server to load the installed version."
    ))
}

fn record_single_step_streak(
    state: &mut (usize, Option<Instant>),
    args: &[String],
    began: Instant,
    skip: bool,
) -> Option<&'static str> {
    let overlapped = state
        .1
        .replace(Instant::now())
        .is_some_and(|end| end + turns::FASTEST_AGENT_TURN > began);
    if skip
        || overlapped
        || is_play_start_step(args)
        || step_kind(args).reads()
        || matches!(
            step_subcommand(args),
            None | Some((
                _,
                "help" | "init" | "docs" | "setup" | "update" | "upd" | "do"
            ))
        )
    {
        state.0 = 0;
        return None;
    }
    state.0 += 1;
    if state.0 == 4 {
        Some(
            "hint: 4 consecutive single-step rbx calls; send several in one `run` instead of one command per turn",
        )
    } else {
        None
    }
}

pub(crate) fn step_subcommand(args: &[String]) -> Option<(usize, &str)> {
    let mut index = 0;
    while index < args.len() {
        let token = args[index].as_str();
        if matches!(
            token,
            "--place"
                | "--turn"
                | "--project"
                | "--daemon"
                | "--fields"
                | "-r"
                | "--root"
                | "--project-root"
                | "--log-level"
                | "--color"
                | "--output-mode"
        ) {
            index += 2;
            continue;
        }
        if token.starts_with('-') {
            index += 1;
            continue;
        }
        let command = match token {
            "quality" => "gfx",
            "playtest" | "start-stop-play" => "play",
            _ => token,
        };
        return Some((index, command));
    }
    None
}

/// Whether a start gives the steps after it a new Play in any case.
fn restarts_play(args: &[String]) -> bool {
    let (index, _) = step_subcommand(args).unwrap_or_default();
    let options = args[index..].iter();
    options
        .map(String::as_str)
        .any(|arg| arg == "-r" || arg == "--restart")
}

fn is_play_stop_step(args: &[String]) -> bool {
    let Some((index, cmd)) = step_subcommand(args) else {
        return false;
    };
    if cmd != "play" {
        return false;
    }
    args[index + 1..]
        .iter()
        .any(|arg| arg == "-x" || arg == "--stop")
}

fn step_output(text: &str) -> Option<Value> {
    serde_json::Deserializer::from_str(text.trim())
        .into_iter::<Value>()
        .next()
        .and_then(Result::ok)
        .or_else(|| {
            text.lines()
                .find_map(|line| serde_json::from_str(line).ok())
        })
}

fn is_play_start_step(args: &[String]) -> bool {
    matches!(step_subcommand(args), Some((_, "play" | "test")))
        && !is_play_stop_step(args)
        && !args.iter().any(|arg| arg == "--probe")
}

fn is_record_start_step(args: &[String]) -> bool {
    matches!(
        step_subcommand(args).map(|(_, cmd)| cmd),
        Some("rs" | "record-start")
    )
}

fn is_record_end_step(args: &[String]) -> bool {
    matches!(
        step_subcommand(args).map(|(_, cmd)| cmd),
        Some("re" | "record-end")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_stops_its_commands_when_stdin_ends() {
        let (program, args) = if cfg!(windows) {
            ("ping", json!(["-n", "60", "127.0.0.1"]))
        } else {
            ("sleep", json!(["60"]))
        };
        let server = Server::with_workers(
            PathBuf::from(program),
            std::env::current_dir().unwrap(),
            false,
        )
        .unwrap();
        let call = |id: u64| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": {"name": "rbx", "arguments": {"args": args}},
            })
        };
        let calls = format!("{}\n{}\n", call(1), call(2));
        let (done, served) = mpsc::channel();
        thread::spawn(move || {
            let _ = done.send(server.serve(io::Cursor::new(calls)));
        });
        served
            .recv_timeout(Duration::from_secs(20))
            .expect("the server returns once its input has ended")
            .unwrap();
    }

    /// A client of a server whose commands are waits of some seconds.
    struct Client {
        server: Arc<Server>,
        answers: Arc<Batch>,
        calls: Vec<JoinHandle<()>>,
    }

    impl Client {
        fn new(patience: Duration) -> Self {
            let program = if cfg!(windows) { "ping" } else { "sleep" };
            Self::of(program.into(), std::env::current_dir().unwrap(), patience)
        }

        fn of(program: PathBuf, base: PathBuf, patience: Duration) -> Self {
            let mut server = Server::with_workers(program, base, false).unwrap();
            server.patience = patience;
            Self {
                server: Arc::new(server),
                answers: Arc::default(),
                calls: Vec::new(),
            }
        }

        fn send(&mut self, id: u64, arguments: Value) {
            let message = json!({
                "id": id,
                "method": "tools/call",
                "params": {"name": "rbx", "arguments": arguments},
            });
            let outlet = Outlet::Batch(Arc::clone(&self.answers));
            self.calls.extend(self.server.answer(&message, outlet));
        }

        fn run(&mut self, id: u64, seconds: &[u64]) {
            let steps = seconds.iter().map(|seconds| match cfg!(windows) {
                true => json!(["-n", seconds.max(&1).to_string(), "127.0.0.1"]),
                false => json!([seconds.to_string()]),
            });
            self.send(id, json!({ "steps": steps.collect::<Vec<_>>() }));
        }

        fn cancel(&self, id: u64) {
            let message = json!({
                "method": "notifications/cancelled",
                "params": {"requestId": id},
            });
            let outlet = Outlet::Batch(Arc::clone(&self.answers));
            assert!(self.server.answer(&message, outlet).is_none());
        }

        /// Waits until every call so far is done.
        fn ends(&mut self) {
            for call in self.calls.drain(..) {
                call.join().unwrap();
            }
        }

        fn told(&self, id: u64) -> String {
            let deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < deadline {
                let mut answers = self.answers.answers.lock_recover();
                if let Some(at) = answers.iter().position(|answer| answer["id"] == id) {
                    let answer = answers.remove(at);
                    let content = answer["result"]["content"].as_array().unwrap();
                    let texts = content.iter().map(|part| part["text"].as_str().unwrap());
                    return texts.collect::<Vec<_>>().join("\n");
                }
                drop(answers);
                thread::sleep(Duration::from_millis(10));
            }
            panic!("call {id} got no answer");
        }
    }

    impl Drop for Client {
        fn drop(&mut self) {
            self.server.turns.cancel();
            for call in self.calls.drain(..) {
                let _ = call.join();
            }
        }
    }

    fn token(told: &str) -> Value {
        let (_, more) = told.split_once("Continue with ").expect(told);
        let more = more.split_once(" to wait").unwrap().0;
        serde_json::from_str(more).unwrap()
    }

    /// A program in a project that writes down each command: `wait 60` takes
    /// that long, `play -s` starts a Play and a push of `Broken.luau` fails.
    struct StandIn {
        project: PathBuf,
        program: PathBuf,
    }

    impl StandIn {
        fn new(tag: &str) -> Self {
            let project = crate::tests::support::project_dir(tag);
            let asked = project.join("asked");
            std::fs::write(&asked, "").unwrap();
            let asked = asked.display();
            #[cfg(windows)]
            let text = format!(
                "@echo off\r\n>>\"{asked}\" echo %*\r\n\
                 set /a pings=%~2+1 2>nul\r\n\
                 if \"%~1\"==\"wait\" ping -n %pings% 127.0.0.1 >nul\r\n\
                 if \"%~1\"==\"play\" echo {{\"ok\":true,\"launchNonce\":\"n1\"}}\r\n\
                 if \"%~2\"==\"Broken.luau\" exit /b 1\r\nexit /b 0\r\n"
            );
            #[cfg(unix)]
            let text = format!(
                "#!/bin/sh\necho \"$*\" >> '{asked}'\n\
                 [ \"$1\" != wait ] || exec sleep \"$2\"\n\
                 [ \"$1\" != play ] || echo '{{\"ok\":true,\"launchNonce\":\"n1\"}}'\n\
                 [ \"$2\" != Broken.luau ]\n"
            );
            let program = project.join("rbx.cmd");
            std::fs::write(&program, text).unwrap();
            // While this process writes a program, one that a test beside it
            // starts holds the file open too, and nobody can start it.
            #[cfg(unix)]
            let program = {
                let copy = crate::tests::support::program_dir(tag).join("rbx");
                let made = Command::new("sh")
                    .args(["-c", "cp \"$0\" \"$1\" && chmod 755 \"$1\""])
                    .args([&program, &copy])
                    .status();
                assert!(made.unwrap().success());
                copy
            };
            Self { project, program }
        }

        fn client(&self, patience: Duration) -> Client {
            Client::of(self.program.clone(), self.project.clone(), patience)
        }

        fn asked(&self) -> Vec<String> {
            let asked = std::fs::read_to_string(self.project.join("asked")).unwrap();
            asked.lines().map(|line| line.trim().to_owned()).collect()
        }

        fn is_asked(&self, last: &str) {
            let deadline = Instant::now() + Duration::from_secs(20);
            while self.asked().last().is_none_or(|asked| asked != last) {
                assert!(Instant::now() < deadline, "{last} after {:?}", self.asked());
                thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[test]
    fn a_call_leaves_its_play_open_unless_it_is_cancelled() {
        let rbx = StandIn::new("mcp-cancelled");
        let mut client = rbx.client(Duration::from_secs(60));
        client.send(1, json!({"run": "play -s\nsg Shop"}));
        client.told(1);
        client.ends();
        assert_eq!(rbx.asked(), ["play -s", "sg Shop"]);
        assert!(client.server.calls.lock_recover().is_empty());

        client.send(2, json!({"run": "play -s\nwait 60\nps"}));
        rbx.is_asked("wait 60");
        client.cancel(2);
        client.ends();
        let asked = rbx.asked();
        assert_eq!(asked[2..4], ["play -s", "wait 60"]);
        assert!(asked[4].starts_with("play -x"), "{asked:?}");
        assert_eq!(asked.len(), 5, "{asked:?}");
        assert!(client.answers.answers.lock_recover().is_empty());
        assert!(client.server.calls.lock_recover().is_empty());
    }

    #[test]
    fn nobody_waits_for_the_rest_of_a_cancelled_call() {
        let rbx = StandIn::new("mcp-cancelled-more");
        let mut client = rbx.client(Duration::from_millis(400));
        client.send(1, json!({"run": "wait 60"}));
        let more = token(&client.told(1));
        client.send(2, more.clone());
        client.cancel(2);
        client.ends();
        client.send(3, more);
        assert!(client.told(3).starts_with("Nothing goes by this token"));
    }

    #[cfg(windows)]
    #[test]
    fn a_command_ends_with_its_job_and_what_it_started_only_with_a_whole_one() {
        use std::io::BufRead;
        use std::os::windows::process::CommandExt;

        let says_later = |job: CommandJob| {
            let started = "echo begun& ping -n 3 127.0.0.1 >nul& echo started";
            let mut command = crate::system::tools::hidden_command("cmd")
                .raw_arg(format!(
                    "/c \"set /p go=& cmd /c \"{started}\"& echo command\""
                ))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            job.adopt(&command);
            let mut input = command.stdin.take().unwrap();
            input.write_all(b"go\r\n").unwrap();
            let output = io::BufReader::new(command.stdout.take().unwrap());
            let mut lines = output.lines().map(|line| line.unwrap().trim().to_owned());
            assert_eq!(lines.next().as_deref(), Some("begun"));
            drop(job);
            let later = lines.collect::<Vec<_>>();
            command.wait().unwrap();
            later
        };
        assert_eq!(says_later(CommandJob::new().unwrap()), ["started"]);
        assert!(says_later(CommandJob::whole().unwrap()).is_empty());
    }

    /// Without one of its own, Windows opens a window for it where the server
    /// has no console.
    #[cfg(windows)]
    #[test]
    fn a_step_has_a_console_of_its_own_that_shows_no_window() {
        use windows_sys::Win32::System::Console::{GetConsoleProcessList, GetConsoleWindow};
        const NAME: &str = "app::mcp::tests::a_step_has_a_console_of_its_own_that_shows_no_window";
        const SERVER: &str = "RENIUM_TEST_STEP_CONSOLE";

        if std::env::var_os(SERVER).is_some() {
            let mut sharing = [0; 8];
            // SAFETY: the count is the one of the list; neither call takes more.
            let (count, window) = unsafe {
                let count = GetConsoleProcessList(sharing.as_mut_ptr(), sharing.len() as u32);
                (count, GetConsoleWindow())
            };
            assert!(count < 2, "it shares the console of {sharing:?}");
            assert!(window.is_null());
            return;
        }
        if !crate::tests::support::runs_in_its_own_process(NAME) {
            return;
        }
        // SAFETY: no other test runs in this process.
        unsafe { std::env::set_var(SERVER, "1") };
        let program = std::env::current_exe().unwrap();
        let folder = std::env::current_dir().unwrap();
        let mut client = Client::of(program, folder, Duration::from_secs(60));
        client.send(1, json!({"steps": [["--exact", NAME]]}));
        let told = client.told(1);
        assert!(told.contains(" 1 passed;"), "{told}");
    }

    #[test]
    fn an_ended_call_runs_none_of_its_later_steps() {
        let rbx = StandIn::new("mcp-ended");
        let mut client = rbx.client(Duration::from_millis(400));
        client.send(1, json!({"run": "wait 60\nsg Shop"}));
        let more = token(&client.told(1));
        let first = client.server.turns.known_as(more["more"].as_str().unwrap());
        rbx.is_asked("wait 60");
        thread::sleep(Duration::from_millis(600));
        client.send(2, json!({"run": "ps Shop.luau"}));
        assert!(client.told(2).contains("step 2 did not run"));
        client.ends();
        assert_eq!(rbx.asked(), ["wait 60", "ps Shop.luau"]);
        // One that was started and stopped at once may have written nothing.
        let last = first.unwrap().goes_on("");
        assert!(last.starts_with("step 1 `wait 60`"), "{last}");
    }

    #[test]
    fn a_call_that_waited_for_another_tells_then_what_it_does_itself() {
        let rbx = StandIn::new("mcp-behind");
        let mut client = rbx.client(Duration::from_millis(200));
        client.send(1, json!({"run": "wait 3"}));
        client.send(2, json!({"run": "wait 60"}));
        let mut told = client.told(2);
        assert!(told.starts_with("this call has not begun"), "{told}");
        rbx.is_asked("wait 60");
        for id in 3.. {
            client.send(id, token(&told));
            told = client.told(id);
            if told.starts_with("`wait 60` has run for") {
                break;
            }
            assert!(id < 6, "{told}");
        }
    }

    #[test]
    fn a_call_with_a_step_held_back_is_kept_as_no_check() {
        let rbx = StandIn::new("mcp-held");
        let mut client = rbx.client(Duration::from_secs(60));
        client.send(1, json!({"run": "ps Broken.luau"}));
        client.send(2, json!({"run": "sg Shop\nplay -s", "keep": "shop: opens"}));
        let held = client.told(2);
        client.ends();
        assert_eq!(rbx.asked(), ["ps Broken.luau", "sg Shop"]);
        assert!(!held.contains("kept"), "{held}");
        assert!(!rbx.project.join(checks::FOLDER).exists());
    }

    #[test]
    fn single_steps_that_fail_bring_no_hint_to_send_several() {
        let rbx = StandIn::new("mcp-single");
        let mut client = rbx.client(Duration::from_secs(60));
        for (id, step, hinted) in [(1, "ps Main.luau", true), (2, "ps Broken.luau", false)] {
            let before = Instant::now().checked_sub(Duration::from_secs(5));
            *client.server.single_step_streak.lock_recover() = (3, before);
            client.send(id, json!({ "run": step }));
            assert_eq!(client.told(id).contains("consecutive single-step"), hinted);
            client.ends();
        }
    }

    #[test]
    fn a_long_call_answers_early_and_makes_way_for_the_next() {
        let read = Duration::from_millis(600);
        let mut client = Client::new(Duration::from_millis(400));
        client.run(1, &[60, 0]);
        let long = client.told(1);
        assert!(long.starts_with("step 1 `60"), "{long}");
        assert!(long.contains("s and goes on, then step 2. "), "{long}");
        client.send(2, token(&long));
        assert_eq!(token(&client.told(2)), token(&long));

        thread::sleep(read);
        client.send(3, json!({"args": ["--version"]}));
        assert!(!client.told(3).contains("Ended"));
        client.send(4, token(&long));
        assert_eq!(token(&client.told(4)), token(&long));

        thread::sleep(read);
        client.run(5, &[0]);
        let next = client.told(5);
        let ended = "Ended your earlier call in step 1 `60";
        assert!(next.starts_with(ended), "{next}");
        assert!(next.contains("`; step 2 did not run"), "{next}");
        client.send(6, token(&long));
        assert!(client.told(6).starts_with("Nothing goes by this token"));
        // What is done meanwhile waits for its client.
        client.run(7, &[3]);
        let more = token(&client.told(7));
        let mut answers = (8..).map(|id| {
            client.send(id, more.clone());
            client.told(id)
        });
        assert!(answers.any(|told| !told.contains("Continue with")));
    }

    #[test]
    fn a_call_that_was_ended_holds_nothing_back() {
        let mut owned = OwnedSteps::default();
        owned.recording.insert("film".into(), String::new());
        owned.failed(StepKind::Edit, &["se".into()]);
        assert!(owned.hold == Hold::PushesAndStarts);
        let left = owned.of_an_ended_call();
        assert!(left.hold == Hold::Nothing && left.recording.len() == 1);
    }

    #[test]
    fn a_call_behind_a_long_one_says_so_and_ends_nothing() {
        let mut client = Client::new(Duration::from_millis(400));
        client.run(1, &[60]);
        client.run(2, &[60]);
        assert!(client.told(1).starts_with("`60"));
        let behind = client.told(2);
        assert!(
            behind.starts_with("this call has not begun: in an earlier one `60"),
            "{behind}"
        );
        // It was sent before anybody knew that the first one takes long.
        assert!(!behind.contains("Ended"), "{behind}");
        thread::sleep(Duration::from_millis(600));
        client.run(3, &[0]);
        let next = client.told(3);
        assert!(next.contains("Ended your earlier call in `60"), "{next}");
        assert!(next.contains("call before its first step"), "{next}");
    }

    #[test]
    fn an_outdated_host_or_worker_needs_a_reload() {
        assert!(reload_notice("0.7.1", None, "0.7.1").is_none());
        for host in ["0.7.0", "0.7.1"] {
            let note = reload_notice(host, Some("0.6.19"), "0.7.1").unwrap();
            assert!(note.contains("worker 0.6.19") && note.contains("Reconnect"));
        }
    }

    #[test]
    fn image_paths_survive_compaction_and_projection() {
        let root = crate::tests::support::temp_dir("step-images");
        let shot = root.join("shot.png");
        std::fs::write(&shot, b"image").unwrap();
        for cmd in [
            "sc",
            "shot -p 1 shot.png",
            "--output-mode pretty screenshot -o shot.png",
            "re",
            "rf video.mp4 --frame 1",
            "inp --frames-ms=0,250 click Panel",
            "dev set A B --shot shop.png",
        ] {
            let mut args = cmd
                .split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>();
            args.extend(["--fields=width", "--fields", "size,path"].map(str::to_string));
            assert_eq!(
                step_projection(&mut args).unwrap(),
                ["width", "size", "path"]
            );
            assert_eq!(args.join(" "), cmd);
            let file = json!({"path":"shot.png","width":5});
            let value = match args[0].as_str() {
                "re" => json!({"review":file}),
                "inp" => json!({"framesReview":file}),
                "dev" => json!({"devices":[{"clients":[{"shot":file["path"]}]}]}),
                _ => file,
            };
            let images = extract_step_images(
                &args,
                &serde_json::to_string_pretty(&value).unwrap(),
                &root,
                MAX_INLINE_IMAGE_BYTES,
                false,
            );
            let result =
                replies::Replies::default().finish(vec![text_content("after".into())], images, &[]);
            assert_eq!(result["content"][0]["text"], "after");
            assert_eq!(result["content"][1]["type"], "image", "{cmd}");
        }
        std::fs::File::create(&shot)
            .unwrap()
            .set_len(MAX_INLINE_IMAGE_BYTES as u64 + 1)
            .unwrap();
        let images = extract_step_images(
            &["sc".into()],
            r#"{"path":"shot.png"}"#,
            &root,
            MAX_INLINE_IMAGE_BYTES,
            false,
        );
        let result = replies::Replies::default().finish(Vec::new(), images, &[]);
        assert!(
            result["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("inline limit")
        );
    }

    #[test]
    fn a_large_capture_goes_inline_smaller_with_its_width_in_click_points() {
        let root = crate::tests::support::temp_dir("step-image-size");
        let write = |name: &str| {
            let file = std::fs::File::create(root.join(name)).unwrap();
            let encoder = png::Encoder::new(file, 2199, 886);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&vec![0; 2199 * 886]).unwrap();
        };
        write("shot.png");
        std::fs::create_dir(root.join("a.mp4.review")).unwrap();
        write("a.mp4.review/selection.png");
        let text = r#"{"path":"shot.png","clickAs":"X,Y@2199"}"#;
        let sheet = r#"{"framesReview":"a.mp4.review/selection.png"}"#;
        for (cmd, text, full, width) in [
            ("sc", text, false, 1391),
            ("sc", text, true, 2199),
            ("sc --crop Hud", text, false, 2199),
            ("inp click A --frames-ms 0,90", sheet, false, 2199),
        ] {
            let args = cmd.split(' ').map(str::to_string).collect::<Vec<_>>();
            let mut images = extract_step_images(&args, text, &root, MAX_INLINE_IMAGE_BYTES, full);
            assert_eq!(images.len(), 1, "{cmd}");
            images[0].beside = 1;
            let content = vec![text_content("before".into()), text_content(text.into())];
            let result = replies::Replies::default().finish(content, images, &[]);
            let shown = base64::decode(result["content"][2]["data"].as_str().unwrap()).unwrap();
            let shown = png::Decoder::new(&shown[..]).read_info().unwrap();
            assert_eq!(shown.info().width, width, "{cmd}");
            let expected = text.replace("2199", &width.to_string());
            assert_eq!(result["content"][1]["text"], expected);
        }
        let own = crate::system::captures::file("shot_inline.png").unwrap();
        std::fs::copy(root.join("shot.png"), &own).unwrap();
        for (text, kept) in [
            (
                json!({"ok": true, "path": own, "view": 1}),
                r#"{"ok":true,"view":1}"#,
            ),
            (json!({"changed": [], "shot": own}), r#"{"changed":[]}"#),
        ] {
            let images = extract_step_images(
                &["sc".into()],
                &text.to_string(),
                &root,
                MAX_INLINE_IMAGE_BYTES,
                false,
            );
            let content = vec![text_content(text.to_string())];
            let result = replies::Replies::default().finish(content, images, &[]);
            assert_eq!(result["content"][0]["text"], kept);
        }
    }

    #[test]
    fn read_only_and_overlapping_calls_do_not_trigger_advice() {
        let mut state = (3, None);
        let step = |cmd: &str| {
            cmd.split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        for cmd in [
            "sg word",
            "sr A",
            "ss foo",
            "ui",
            "co",
            "ps --help",
            "oc data get Logs abc",
            "oc server logs 1 abc",
            "oc analytics metrics",
            "oc product list",
            "oc request GET /cloud/v2/universes/1",
            "dev status",
            "ro --check",
            "dm status",
            "audio status --global",
            "fps status",
            "gfx show",
            "net presets",
            "rev --list",
            "rev --preview latest",
            "ck Main.luau",
            "ps --verify Main.luau",
            "do",
            "collab status",
            "access mode",
        ] {
            assert!(step_kind(&step(cmd)).reads(), "{cmd}");
            assert!(
                record_single_step_streak(&mut state, &step(cmd), Instant::now(), false).is_none()
            );
        }
        for cmd in ["play -s", "play -r", "test --push Main"] {
            state = (3, None);
            assert!(
                record_single_step_streak(&mut state, &step(cmd), Instant::now(), false).is_none(),
                "{cmd}"
            );
        }
        for cmd in [
            "oc request POST /cloud/v2/universes/1",
            "ro",
            "dm stop",
            "dev stop",
            "gfx auto",
            "net restore",
            "rev --through latest",
            "co --clear",
            "cmp A B --scripts src/F.luau --copy",
        ] {
            assert_ne!(step_kind(&step(cmd)), StepKind::Read, "{cmd}");
        }
        let began = Instant::now();
        state = (3, Some(began + Duration::from_secs(1)));
        assert!(record_single_step_streak(&mut state, &step("ps"), began, false).is_none());
        for (wait, hinted) in [(10, false), (1000, true)] {
            state = (3, Some(began));
            let next = began + Duration::from_millis(wait);
            let hint = record_single_step_streak(&mut state, &step("ps"), next, false);
            assert_eq!(hint.is_some(), hinted, "{wait} ms after the reply");
        }
        let mut owned = OwnedSteps::default();
        owned.observe(&step("gfx set --play 1 -p 2"), r#"{"changed":["play"]}"#);
        assert!(owned.cleanup(&step("gfx restore --player 2")));
        assert!(owned.cleanup(&step("quality restore -p2")));
        assert!(!owned.cleanup(&step("gfx restore --player 1")));
        assert!(!owned.cleanup(&step("--place 42 gfx restore --player 2")));
        let mut restore = step("gfx restore -p2");
        owned.pin_cleanup(&mut restore, false);
        assert_eq!(restore, ["gfx", "restore", "-p2"]);
        owned.pin_cleanup(&mut restore, true);
        assert_eq!(restore[3], "--restore-guard");
    }

    #[test]
    fn failed_launch_checks_still_identify_the_session_before_projection() {
        for command in [
            "play --until X",
            "play -p 2 --mode play",
            "test --keep-open",
            "play -s --console 5",
        ] {
            let mut args = command
                .split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>();
            args.extend(["--fields".into(), "ok".into()]);
            let fields = step_projection(&mut args);
            let mut owned = OwnedSteps::default();
            owned.observe(&args, r#"{"alreadyRunning":true,"launchNonce":"old"}"#);
            owned.observe(&args, r#"{"stopped":true,"launchNonce":"done"}"#);
            assert!(owned.play.is_empty());
            let text = "{\"ok\":false,\"launchNonce\":\"new\"}\nserver console:\nerror";
            owned.after(
                &args,
                &Step {
                    text: text.into(),
                    failed: true,
                    cancelled: false,
                },
            );
            assert_eq!(owned.play[""].stop, ["play", "-x", "--owned-launch", "new"]);
            assert_eq!(project_step_output(text.into(), fields), r#"{"ok":false}"#);
            let gone = Step {
                text: format!("error: Game.rbxl {NOT_OPEN}; `rbx ro` opens it."),
                failed: true,
                cancelled: false,
            };
            owned.after(&["lc".into(), "return 1".into()], &gone);
            assert!(owned.play.is_empty());
        }
    }

    #[test]
    fn a_failure_in_the_same_words_points_to_the_first() {
        let mut told = Vec::new();
        let mut say = |number, text: &str| {
            let mut text = text.to_string();
            super::say_once(true, &mut told, number, &mut text);
            text
        };
        assert_eq!(say(2, "error: no test runs"), "error: no test runs");
        assert_eq!(say(4, "error: no Shop"), "error: no Shop");
        assert_eq!(say(5, "error: no test runs"), "error: the same as step 2");
        assert_eq!(say(9, "error: no test runs"), "error: the same as step 2");
    }

    #[test]
    fn a_failure_holds_pushes_and_a_failed_write_play_starts_too() {
        const STARTED: &str = r#"{"ok":true,"launchNonce":"play-1"}"#;
        const TESTED: &str = r#"{"ok":false,"launchNonce":"play-1","stopped":true}"#;
        let ran = |mut owned: OwnedSteps, steps: &[&str], one_call: bool| {
            let mut ran = String::new();
            for command in steps {
                if !one_call {
                    let earlier = std::mem::take(&mut owned);
                    owned.follow(earlier, true);
                }
                let words = command.trim_start_matches('!').split_whitespace();
                let args = meant(words.map(str::to_string).collect());
                let kind = step_kind(&args);
                let held = owned.holds(kind, &args);
                ran.push(if held { '-' } else { 'x' });
                if held {
                    owned.skipped(kind, &args);
                    continue;
                }
                let text = match step_subcommand(&args) {
                    Some((_, "test")) => TESTED,
                    Some((_, "play")) if !command.starts_with('!') => STARTED,
                    _ => "",
                };
                let step = Step {
                    text: text.into(),
                    failed: command.starts_with('!'),
                    cancelled: false,
                };
                owned.after(&args, &step);
            }
            (ran, owned.play.len(), owned.cause)
        };
        for (steps, one_call, separate_calls, open, cause) in [
            (&["-w 30 play -s"][..], "x", "x", 1, ""),
            (
                &["!in Workspace Nope", "bs Lighting -p Brightness=1 --push"][..],
                "xx",
                "xx",
                0,
                "",
            ),
            (
                &[
                    "!sc --look-at Hound",
                    "cp ReplicatedStorage Models.Hound Workspace --push",
                    "play -s",
                    "ps",
                ][..],
                "xxxx",
                "xxxx",
                1,
                "",
            ),
            (
                &["!ck A.luau", "--place 5 ps A.luau", "play -s"],
                "x--",
                "xxx",
                0,
                "`ck A.luau` failed, so `ps A.luau` did not run",
            ),
            (
                &[
                    "!l error(1)",
                    "play -s",
                    "inp -p 1 click Shop",
                    "l return(1)",
                    "se --no-push A.luau a b",
                    "bs Lighting -p Brightness=1",
                    "play -x",
                    "bs Lighting -p Brightness=1 --push",
                    "publish",
                    "play -s",
                    "co",
                ],
                "xxxxxxx---x",
                "xxxxxxxxxxx",
                0,
                "`l 'error(1)'` failed, so `bs Lighting -p Brightness=1 --push` did not run",
            ),
            (
                &[
                    "play -s",
                    "!inp -p 1 click Shop",
                    "l --server return(1)",
                    "play -r",
                    "ps",
                ],
                "xxxx-",
                "xxxxx",
                1,
                "`inp -p 1 click Shop` failed, so `ps` did not run",
            ),
            (
                &[
                    "play -s",
                    "!wait -p 1 Shop",
                    "sc -p 1",
                    "inp -p 1 click Shop",
                    "l return(1)",
                    "rs -p 1",
                    "co",
                    "play -r",
                    "inp -p 1 click Shop",
                ],
                "xxx-x-x--",
                "xxx-x-x--",
                1,
                "`wait -p 1 Shop` failed",
            ),
            (
                &[
                    "play -s -p 2",
                    "!inp -p 1 click Shop",
                    "play --leave -p 2",
                    "l return(1)",
                    "play -x",
                    "play -s",
                    "l return(1)",
                    "test",
                    "play -r -p 2",
                    "play --leave -p 2",
                    "play -x",
                    "ps",
                ],
                "xx-x--------",
                "xx-x-------x",
                1,
                "`inp -p 1 click Shop` failed, so `ps` did not run",
            ),
            (
                &[
                    "play -s",
                    "!inp -p 1 click Shop --shot-before",
                    "wait -p 1 Shop",
                    "--place 5 inp -p 1 click Shop",
                    "ui",
                    "play -x",
                    "play -r",
                    "!l error(1)",
                    "inp -p 1 click Shop",
                ],
                "xx-xx----",
                "xx-xx----",
                1,
                "`inp -p 1 click Shop --shot-before` failed",
            ),
            (
                &[
                    "play -s",
                    "!se A.luau a b",
                    "play -r",
                    "inp -p 1 click Shop",
                    "sc -p 1",
                    "l return(1)",
                    "play -s",
                    "play -x",
                ],
                "xx--x--x",
                "xx--x--x",
                0,
                "`se A.luau a b` failed",
            ),
            (
                &[
                    "!ps Main.luau",
                    "play -s",
                    "do shop",
                    "play -x",
                    "lc return(1)",
                    "ps",
                    "ui",
                ],
                "x--xx-x",
                "x--xx-x",
                0,
                "`ps Main.luau` failed",
            ),
            (
                &[
                    "!se --no-push A.luau a b",
                    "bem Workspace",
                    "se A.luau a b",
                    "test",
                ],
                "xx--",
                "xx--",
                0,
                "`se --no-push A.luau a b` failed",
            ),
            (
                &[
                    "!refs Data",
                    "callers Data.Set",
                    "bim X --model a.rbxm",
                    "sx --save",
                ],
                "xxxx",
                "xxxx",
                0,
                "",
            ),
            (
                &[
                    "!test --push Main.luau --until X",
                    "test --until Y",
                    "play -r",
                    "ps",
                ],
                "xxx-",
                "xxxx",
                1,
                "`test --push Main.luau --until X` failed, so `ps` did not run",
            ),
        ] {
            let expected = (one_call.to_owned(), open, cause.to_owned());
            let fresh = OwnedSteps::default;
            assert_eq!(ran(fresh(), steps, true), expected, "{steps:?}");
            let (ran, ..) = ran(fresh(), steps, false);
            assert_eq!(ran, separate_calls, "{steps:?}");
        }
        for (steps, expected) in [
            (&["play -s", "inp -p 1 click Shop", "ps"][..], "---"),
            (&["l return(1)", "play -r", "sc -p 1"], "x-x"),
            (&["!se A.luau a b", "play -s"], "x-"),
            (&["se A.luau a b", "play -s", "inp -p 1 click Shop"], "xxx"),
        ] {
            let mut earlier = OwnedSteps::default();
            earlier.failed(StepKind::Push, &["se".into(), "A.luau".into()]);
            let mut owned = OwnedSteps::default();
            owned.follow(earlier, false);
            assert_eq!(ran(owned, steps, true).0, expected, "{steps:?}");
        }
    }

    #[test]
    fn a_play_reply_in_text_leaves_out_the_launch_nonce() {
        let text = "{\"clients\":1,\"launchNonce\":\"play-1\",\"ok\":true}\nserver console: empty";
        let reply = |command: &str| {
            let args = command
                .split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>();
            without_launch_nonce(&args, text.into())
        };
        assert_eq!(
            reply("--output-mode=text play -s"),
            "{\"clients\":1,\"ok\":true}\nserver console: empty"
        );
        assert_eq!(reply("--output-mode=json play -s"), text);
        assert_eq!(reply("lc print(1)"), text);
    }

    #[test]
    fn play_start_and_stop_detection_respects_already_running() {
        let start = vec!["--place".into(), "12".into(), "play".into(), "-s".into()];
        let stop = vec!["--place".into(), "12".into(), "play".into(), "-x".into()];
        let mut owned = OwnedSteps::default();
        owned.observe(
            &start,
            "{\"ok\":true,\"launchNonce\":\"play-123\"}\nserver console:",
        );
        assert!(owned.cleanup(&stop));
        let mut cleanup = stop.clone();
        owned.pin_cleanup(&mut cleanup, true);
        assert_eq!(cleanup.last().unwrap(), "play-123");
        let fixture = ["play".into(), "--fixture".into(), "shop.json".into()];
        let pending = PlayCleanup::from_start(
            &fixture,
            r#"{"launchNonce":"mine","fixture":{"pending":true}}"#,
            "12",
        )
        .unwrap();
        assert_eq!(
            pending.stop,
            [
                "--place",
                "12",
                "play",
                "-x",
                "--fixture",
                "shop.json",
                "--owned-launch",
                "mine"
            ]
        );
        assert!(is_play_stop_step(&stop));
        assert!(!is_play_stop_step(&start));
        assert!(is_record_start_step(&[
            "--place".into(),
            "BikeTag.rbxl".into(),
            "rs".into(),
            "-p".into(),
            "1".into(),
        ]));
        assert!(is_record_end_step(&[
            "--place".into(),
            "BikeTag.rbxl".into(),
            "re".into(),
        ]));
        assert!(!is_record_end_step(&start));
        let record = ["rs".into()];
        let mut end = vec!["re".into()];
        owned.observe(&record, r#"{"recordingId":"one"}"#);
        assert!(owned.cleanup(&end));
        owned.observe(&record, r#"{"recordingId":"two"}"#);
        assert!(!owned.cleanup(&end));
        owned.observe(&["re".into(), "one".into()], r#"{"recordingId":"one"}"#);
        owned.pin_cleanup(&mut end, false);
        assert_eq!(end, ["re", "two"]);
        let mut other = vec!["re".into(), "rec-OLD".into()];
        assert!(!owned.cleanup(&other));
        owned.pin_cleanup(&mut other, false);
        assert_eq!(other, ["re", "rec-OLD"]);
    }

    #[test]
    fn with_step_place_pins_only_when_step_has_no_place() {
        let step = vec![
            "inp".into(),
            "-p".into(),
            "1".into(),
            "click".into(),
            "Btn".into(),
        ];
        assert_eq!(
            with_step_place(&step, Some("12345")),
            vec!["--place", "12345", "inp", "-p", "1", "click", "Btn"]
        );
        let pinned = vec!["play".into(), "--place".into(), "99".into(), "-s".into()];
        assert_eq!(with_step_place(&pinned, Some("12345")), pinned);
        let eq_pinned = vec!["play".into(), "--place=99".into(), "-s".into()];
        assert_eq!(with_step_place(&eq_pinned, Some("12345")), eq_pinned);
    }
}
