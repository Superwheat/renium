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
use serde_json::{Value, json};

use crate::cli::queue::is_lookup;
use crate::system::LockRecover;

pub(crate) mod register;
mod worker;

pub(crate) use worker::run_worker;

const MAX_IDLE_WORKERS: usize = 4;

/// The newest first; a client asking for one of these gets it back.
const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
/// One command may run this long; then it is stopped and the call fails.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(15 * 60);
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
    let server = Server::with_workers(
        std::env::current_exe().context("Cannot locate the Renium executable")?,
        std::env::current_dir().context("Cannot read the working directory")?,
        true,
    )?;
    if io::stdin().is_terminal() {
        eprintln!(
            "rbx mcp speaks MCP on stdin and stdout for an agent; `rbx mcp --install` registers it"
        );
    }
    #[cfg(windows)]
    crate::studio::audio::keep_standard_handles_private();
    server.serve(io::stdin().lock())
}

fn tool() -> Value {
    let arguments = json!({"type": "array", "items": {"type": "string"}});
    json!({
        "name": "rbx",
        "description": "Renium `rbx` for Roblox Studio. Batch via `steps` (`[...]` or `{args,stdin}`) + `place`; screenshots return inline. Skip `status`/`cs`/`lst`. See RENIUM.md.",
        // One small tool: clients that defer MCP tools behind a search load
        // it with the session, so the first command needs no lookup turn.
        "_meta": {"anthropic/alwaysLoad": true},
        "inputSchema": {
            "type": "object",
            "properties": {
                "args": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Single command after rbx, e.g. [\"bs\",\"Workspace\",\"Lobby\",\"-p\",\"Anchored=true\",\"--push\"]",
                },
                "steps": {
                    "type": "array",
                    "items": arguments,
                    "description": "Preferred: argument lists run in order as one queue (failed writes stop and clean up Play; failed reads continue)",
                },
                "stdin": {
                    "type": "string",
                    "description": "Text fed to each command's stdin, for --batch -, -j - and se --new",
                },
                "cwd": {
                    "type": "string",
                    "description": "Only for a project in another folder; leave out for this one",
                },
                "place": {
                    "type": "string",
                    "description": "Pin --place once for every step that does not pass its own --place",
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
    workers: Mutex<Vec<worker::Worker>>,
    calls: Mutex<HashMap<String, Arc<AtomicBool>>>,
    single_step_streak: Mutex<usize>,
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
struct CommandJob(windows_sys::Win32::Foundation::HANDLE);

// SAFETY: a job handle may be used from any thread.
#[cfg(windows)]
unsafe impl Send for CommandJob {}
// SAFETY: as above; the calls made on it take no exclusive access.
#[cfg(windows)]
unsafe impl Sync for CommandJob {}

#[cfg(windows)]
impl CommandJob {
    fn new() -> io::Result<Self> {
        use windows_sys::Win32::System::JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectExtendedLimitInformation, SetInformationJobObject,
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
        // Only the command itself stays in the job: the daemon or the Studio
        // it starts must outlive the server.
        limits.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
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
    fn adopt(&self, child: &Child) {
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

#[derive(Deserialize)]
#[serde(untagged)]
enum StepInput {
    List(Vec<String>),
    Object {
        args: Vec<String>,
        #[serde(default)]
        stdin: Option<String>,
    },
}

impl StepInput {
    fn into_parts(self) -> (Vec<String>, Option<String>) {
        match self {
            Self::List(args) => (args, None),
            Self::Object { args, stdin } => (args, stdin),
        }
    }
}

#[derive(Deserialize)]
struct CallArguments {
    args: Option<Vec<String>>,
    steps: Option<Vec<StepInput>>,
    stdin: Option<String>,
    cwd: Option<PathBuf>,
    place: Option<String>,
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
            calls: Mutex::new(HashMap::new()),
            single_step_streak: Mutex::new(0),
            #[cfg(windows)]
            job: CommandJob::new().context("Could not create the job for the commands")?,
        })
    }

    fn prewarm_worker(self: &Arc<Self>) {
        if !self.use_workers {
            return;
        }
        let server = Arc::clone(self);
        thread::spawn(move || {
            if server.shutting_down.load(Ordering::Relaxed) {
                return;
            }
            if let Ok(worker) = server.spawn_worker() {
                if server.shutting_down.load(Ordering::Relaxed) {
                    worker.shutdown();
                    return;
                }
                let mut pool = server.workers.lock_recover();
                if pool.is_empty() {
                    pool.push(worker);
                } else {
                    drop(pool);
                    worker.shutdown();
                }
            }
        });
    }

    fn spawn_worker(&self) -> Result<worker::Worker> {
        worker::Worker::spawn(
            &self.program,
            &self.base,
            #[cfg(windows)]
            &self.job,
        )
    }

    fn take_worker(&self) -> Result<worker::Worker> {
        if let Some(worker) = self.workers.lock_recover().pop()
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
            pool.push(worker);
        } else {
            drop(pool);
            worker.shutdown();
        }
    }

    fn shutdown_workers(&self) {
        let workers = std::mem::take(&mut *self.workers.lock_recover());
        for worker in workers {
            worker.shutdown();
        }
    }

    fn serve(self, mut input: impl BufRead) -> Result<()> {
        let server = Arc::new(self);
        server.prewarm_worker();
        let mut calls: Vec<JoinHandle<()>> = Vec::new();
        let mut line = Vec::new();
        loop {
            line.clear();
            if input
                .read_until(b'\n', &mut line)
                .context("Could not read stdin")?
                == 0
            {
                break;
            }
            calls.retain(|call| !call.is_finished());
            calls.extend(server.receive(line.trim_ascii()));
        }
        // The end of stdin is the client leaving: nobody reads an answer any
        // more, so the running commands are stopped instead of waited for.
        server.shutting_down.store(true, Ordering::Relaxed);
        for cancelled in server.calls.lock_recover().values() {
            cancelled.store(true, Ordering::Relaxed);
        }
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
            "initialize" => Ok(initialize_result(&params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": [tool()]})),
            "tools/call" => return Some(self.spawn_call(id, params, outlet)),
            _ => Err((-32601, format!("Method not found: {method}"))),
        };
        outlet.send(reply(&id, result));
        None
    }

    fn notification(&self, method: &str, params: &Value) {
        if method == "notifications/cancelled"
            && let Some(id) = params.get("requestId")
            && let Some(cancelled) = self.calls.lock_recover().get(&id.to_string())
        {
            cancelled.store(true, Ordering::Relaxed);
        }
    }

    fn spawn_call(self: &Arc<Self>, id: Value, params: Value, outlet: Outlet) -> JoinHandle<()> {
        let key = id.to_string();
        let cancelled = Arc::new(AtomicBool::new(false));
        self.calls
            .lock_recover()
            .insert(key.clone(), Arc::clone(&cancelled));
        let server = Arc::clone(self);
        thread::spawn(move || {
            let result = server.call(&params, &cancelled);
            server.calls.lock_recover().remove(&key);
            if !cancelled.load(Ordering::Relaxed) {
                outlet.send(reply(&id, result));
            }
        })
    }

    fn call(&self, params: &Value, cancelled: &AtomicBool) -> Result<Value, (i64, String)> {
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        if name != "rbx" {
            return Err((INVALID_PARAMS, format!("Unknown tool: {name}")));
        }
        let arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let arguments: CallArguments = serde_json::from_value(arguments)
            .map_err(|error| (INVALID_PARAMS, format!("Invalid arguments: {error}")))?;
        let steps: Vec<(Vec<String>, Option<String>)> = match (arguments.args, arguments.steps) {
            (Some(args), None) => vec![(args, None)],
            (None, Some(steps)) if !steps.is_empty() => {
                steps.into_iter().map(StepInput::into_parts).collect()
            }
            _ => {
                return Err((
                    INVALID_PARAMS,
                    "Pass exactly one of args (a list of strings) or steps (a list of such lists)"
                        .to_string(),
                ));
            }
        };
        let cwd = match arguments.cwd {
            Some(folder) => self.base.join(folder),
            None => self.base.clone(),
        };
        if !cwd.is_dir() {
            return Ok(tool_result(
                vec![text_content(format!(
                    "cwd {} is not a folder",
                    cwd.display()
                ))],
                true,
            ));
        }
        // A step the rest may build on stops the queue when it fails. A
        // search or a read leaves nothing behind, so the steps after a failed
        // one still run instead of being sent again.
        let mut content = Vec::new();
        let mut failed = false;
        let mut started_play = false;
        let mut started_recording = false;
        let mut worker: Option<worker::Worker> = None;
        for (index, (raw_args, step_stdin)) in steps.iter().enumerate() {
            let args = with_step_place(raw_args, arguments.place.as_deref());
            let input = step_stdin.as_deref().or(arguments.stdin.as_deref());
            let step = self.run_step(&mut worker, &args, input, &cwd, cancelled);
            if !step.failed {
                if step_started_new_play(&args, &step.text) {
                    started_play = true;
                } else if is_play_stop_step(&args) {
                    started_play = false;
                }
                if is_record_start_step(&args) {
                    started_recording = true;
                } else if is_record_end_step(&args) {
                    started_recording = false;
                }
                let images = extract_step_image_blocks(&args, &step.text, &cwd);
                content.push(text_content(step.text));
                content.extend(images);
                continue;
            }
            content.push(text_content(step.text));
            failed = true;
            if step.cancelled || !is_lookup(&args) {
                let remaining = &steps[index + 1..];
                let unrun = remaining.len();
                if unrun > 0 && !step.cancelled {
                    content.push(text_content(format!(
                        "step {} failed; the {unrun} after it did not run",
                        index + 1
                    )));
                    if started_recording
                        && let Some((end_raw, _)) = remaining.iter().rev().find(|(step, _)| {
                            is_record_end_step(&with_step_place(step, arguments.place.as_deref()))
                        })
                    {
                        let end_args = with_step_place(end_raw, arguments.place.as_deref());
                        let cleanup = self.run_step(&mut worker, &end_args, None, &cwd, cancelled);
                        if !cleanup.text.is_empty() {
                            content.push(text_content(format!(
                                "cleanup (`re`) ran because this batch started recording:\n{}",
                                cleanup.text
                            )));
                        }
                    }
                    if started_play
                        && let Some((stop_raw, _)) = remaining.iter().rev().find(|(step, _)| {
                            is_play_stop_step(&with_step_place(step, arguments.place.as_deref()))
                        })
                    {
                        let stop_args = with_step_place(stop_raw, arguments.place.as_deref());
                        let cleanup = self.run_step(&mut worker, &stop_args, None, &cwd, cancelled);
                        if !cleanup.text.is_empty() {
                            content.push(text_content(format!(
                                "cleanup (`play -x`) ran because this batch started Play:\n{}",
                                cleanup.text
                            )));
                        }
                    }
                }
                break;
            }
        }
        if let Some(worker) = worker {
            self.return_worker(worker);
        }
        let arg_lists: Vec<Vec<String>> = steps.into_iter().map(|(args, _)| args).collect();
        if !failed
            && let Some(hint) =
                record_single_step_streak(&mut self.single_step_streak.lock_recover(), &arg_lists)
        {
            content.push(text_content(hint.to_string()));
        }
        if let Some(notice) = crate::app::update::take_mcp_update_notice() {
            content.push(text_content(notice));
        }
        Ok(tool_result(content, failed))
    }

    fn run_step(
        &self,
        worker: &mut Option<worker::Worker>,
        args: &[String],
        input: Option<&str>,
        cwd: &Path,
        cancelled: &AtomicBool,
    ) -> Step {
        if !self.use_workers || !worker::uses_persistent_worker(args) {
            if worker::is_update_command(args) {
                if let Some(active) = worker.take() {
                    active.shutdown();
                }
                self.shutdown_workers();
            }
            return self.run_step_subprocess(args, input, cwd, cancelled);
        }
        for attempt in 0..2 {
            let active = match worker.as_mut() {
                Some(active) if active.is_alive() => active,
                _ => {
                    *worker = None;
                    let Ok(spawned) = (if attempt == 0 {
                        self.take_worker()
                    } else {
                        self.spawn_worker()
                    }) else {
                        return self.run_step_subprocess(args, input, cwd, cancelled);
                    };
                    worker.insert(spawned)
                }
            };
            match active.run_step(args, input, cwd, cancelled) {
                worker::WorkerRun::Completed(step) => {
                    if !active.is_alive() {
                        *worker = None;
                    }
                    return step;
                }
                worker::WorkerRun::BrokenBeforeStart => {
                    *worker = None;
                }
            }
        }
        self.run_step_subprocess(args, input, cwd, cancelled)
    }

    fn run_step_subprocess(
        &self,
        args: &[String],
        input: Option<&str>,
        cwd: &Path,
        cancelled: &AtomicBool,
    ) -> Step {
        let mut command = Command::new(&self.program);
        command
            .args(args)
            .current_dir(cwd)
            .env("RENIUM_AGENT_CLI", "1")
            .env("RENIUM_VIA_MCP", "1")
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
        let ending = wait(&mut child, cancelled);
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

fn wait(child: &mut Child, cancelled: &AtomicBool) -> Ending {
    let deadline = Instant::now() + COMMAND_TIMEOUT;
    let mut pause = Duration::from_millis(1);
    let ending = loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ending::Exited(status),
            Ok(None) if cancelled.load(Ordering::Relaxed) => break Ending::Cancelled,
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
    if matches!(
        step_subcommand(args).map(|(_, cmd)| cmd),
        Some("sc" | "shot" | "screenshot" | "capture")
    ) {
        return true;
    }
    args.iter()
        .any(|arg| arg == "--shot" || arg.starts_with("--shot="))
}

fn collect_image_paths_from_json(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for key in ["outputPath", "path", "screenshot", "shot", "file"] {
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

fn is_image_file_name(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".png") || lower.ends_with(".jpg") || lower.ends_with(".jpeg")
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

fn extract_step_image_blocks(args: &[String], output: &str, cwd: &Path) -> Vec<Value> {
    if !step_captures_screenshot(args) {
        return Vec::new();
    }
    let mut raw_paths = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('{')
            && let Ok(value) = serde_json::from_str::<Value>(trimmed)
        {
            collect_image_paths_from_json(&value, &mut raw_paths);
        }
    }
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if let Some(val) = arg.strip_prefix("--shot=") {
            if is_image_file_name(val) {
                raw_paths.push(val.to_string());
            }
        } else if arg == "--shot"
            && let Some(val) = args.get(i + 1)
        {
            if is_image_file_name(val) {
                raw_paths.push(val.clone());
            }
            i += 1;
        }
        i += 1;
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
        let Ok(bytes) = std::fs::read(&full) else {
            continue;
        };
        if bytes.is_empty() || bytes.len() > MAX_INLINE_IMAGE_BYTES {
            continue;
        }
        let encoded = base64::encode_config(&bytes, base64::STANDARD);
        blocks.push(json!({
            "type": "image",
            "data": encoded,
            "mimeType": mime,
        }));
    }
    blocks
}

fn reply(id: &Value, result: Result<Value, (i64, String)>) -> Value {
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

fn record_single_step_streak(streak: &mut usize, steps: &[Vec<String>]) -> Option<&'static str> {
    if steps.len() > 1 {
        *streak = 0;
        return None;
    }
    let first = steps.first()?;
    let (_, cmd) = step_subcommand(first)?;
    if matches!(cmd, "help" | "init" | "docs" | "setup" | "update" | "upd") {
        return None;
    }
    *streak += 1;
    if (*streak).is_multiple_of(4) {
        Some(
            "hint: 4 consecutive single-step rbx calls; queue multi-step work in one call with `steps` + `place` instead of one command per turn",
        )
    } else {
        None
    }
}

fn step_subcommand(args: &[String]) -> Option<(usize, &str)> {
    let mut index = 0;
    while index < args.len() {
        let token = args[index].as_str();
        if matches!(
            token,
            "--place" | "--project" | "--daemon" | "--fields" | "-r" | "--root" | "--project-root"
        ) {
            index += 2;
            continue;
        }
        if token.starts_with('-') {
            index += 1;
            continue;
        }
        return Some((index, token));
    }
    None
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

fn step_started_new_play(args: &[String], output: &str) -> bool {
    let Some((index, cmd)) = step_subcommand(args) else {
        return false;
    };
    if cmd != "play" {
        return false;
    }
    let starts = args[index + 1..]
        .iter()
        .any(|arg| matches!(arg.as_str(), "-s" | "--start" | "-r" | "--restart"));
    if !starts {
        return false;
    }
    serde_json::from_str::<Value>(output.trim())
        .ok()
        .and_then(|value| value.get("alreadyRunning").and_then(Value::as_bool))
        != Some(true)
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

    #[test]
    fn play_start_and_stop_detection_respects_already_running() {
        let start = vec!["--place".into(), "12".into(), "play".into(), "-s".into()];
        assert!(step_started_new_play(
            &start,
            r#"{"ok":true,"running":true}"#
        ));
        assert!(!step_started_new_play(
            &start,
            r#"{"alreadyRunning":true,"ok":true,"running":true}"#
        ));
        let stop = vec!["--place".into(), "12".into(), "play".into(), "-x".into()];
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
    }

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
        let call = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": "rbx", "arguments": {"args": args}},
        });
        let (done, served) = mpsc::channel();
        thread::spawn(move || {
            let _ = done.send(server.serve(io::Cursor::new(format!("{call}\n"))));
        });
        served
            .recv_timeout(Duration::from_secs(20))
            .expect("the server returns once its input has ended")
            .unwrap();
    }

    #[test]
    fn step_subcommand_skips_leading_root_and_batch_hint_fires_on_single_step_streaks() {
        let stop_with_root: Vec<String> =
            ["--place", "123", "-r", "scratch/main_proj", "play", "-x"]
                .into_iter()
                .map(String::from)
                .collect();
        assert_eq!(step_subcommand(&stop_with_root), Some((4, "play")));
        assert!(is_play_stop_step(&stop_with_root));

        let mut streak = 0usize;
        let single = vec![vec!["ps".to_string()]];
        let ignored = vec![vec!["init".to_string()]];
        let batched = vec![vec!["ck".to_string()], vec!["ps".to_string()]];

        assert!(record_single_step_streak(&mut streak, &single).is_none());
        assert!(record_single_step_streak(&mut streak, &ignored).is_none());
        assert!(record_single_step_streak(&mut streak, &single).is_none());
        assert!(record_single_step_streak(&mut streak, &single).is_none());
        let hint = record_single_step_streak(&mut streak, &single);
        assert!(
            hint.is_some_and(|text| text.contains("steps")),
            "expected batching hint on 4th single-step call, got {hint:?}"
        );
        assert!(record_single_step_streak(&mut streak, &batched).is_none());
        assert_eq!(streak, 0);

        let wrapped: CallArguments = serde_json::from_value(json!({
            "place": "123",
            "steps": [
                {"args": ["ba", "--batch", "-"], "stdin": "{\"ops\":[]}"},
                ["ps", "src/A.luau"]
            ]
        }))
        .unwrap();
        let normalized: Vec<(Vec<String>, Option<String>)> = wrapped
            .steps
            .unwrap()
            .into_iter()
            .map(StepInput::into_parts)
            .collect();
        assert_eq!(
            normalized,
            vec![
                (
                    vec!["ba".to_string(), "--batch".to_string(), "-".to_string()],
                    Some("{\"ops\":[]}".to_string()),
                ),
                (vec!["ps".to_string(), "src/A.luau".to_string()], None),
            ]
        );
    }

    #[test]
    fn screenshot_steps_attach_inline_mcp_image_blocks() {
        let dir = crate::tests::support::temp_dir("mcp-inline-shot");
        let shot_path = dir.join("shop.png");
        let bytes = b"\x89PNG\r\n\x1a\nfake-png";
        std::fs::write(&shot_path, bytes).unwrap();
        let args: Vec<String> = ["inp", "-p", "1", "click", "Main.Shop", "--shot", "shop.png"]
            .into_iter()
            .map(String::from)
            .collect();
        let out = json!({"ok": true, "shot": {"outputPath": shot_path}}).to_string();
        let blocks = extract_step_image_blocks(&args, &out, &dir);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0]["type"], "image");
        assert_eq!(blocks[0]["mimeType"], "image/png");
        assert_eq!(
            blocks[0]["data"],
            base64::encode_config(bytes, base64::STANDARD)
        );
        let non_shot: Vec<String> = ["ps", "src/A.luau"].into_iter().map(String::from).collect();
        assert!(extract_step_image_blocks(&non_shot, &out, &dir).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
