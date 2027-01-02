//! Studio's own MCP program, by which Roblox lets an agent do what needs the
//! rights the user gave it there: Open Cloud calls without a key, a save with a
//! note and Roblox's generators. Renium asks for none of these rights itself.
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};

use base64_fast::Engine as _;
use base64_fast::engine::general_purpose::STANDARD;

use super::*;
use crate::studio::renium::Kind;
use crate::system::LockRecover;

const START_LIMIT: Duration = Duration::from_secs(20);
/// A Studio is there for its MCP program up to 4 s after that one started.
const JOIN_LIMIT: Duration = Duration::from_secs(10);
const UNLIKELY_JOIN_LIMIT: Duration = Duration::from_secs(1);
const ASK_LIMIT: Duration = Duration::from_secs(30);
/// Studio itself ends a run of a tool after at most 15 minutes.
const TOOL_LIMIT: Duration = Duration::from_secs(930);
const GENERATION_LIMIT: Duration = Duration::from_secs(45 * 60);
const IDLE: Duration = Duration::from_secs(120);
const JOBS_KEPT: usize = 32;
/// What tells this Studio from others by a run in it; it is there only while
/// the MCP program looks for the Studio.
const MARK: &str = "ReniumStudio";

/// One run of Studio's MCP program, which serves one Studio here.
struct Server {
    input: Mutex<Option<ChildStdin>>,
    waiting: Mutex<BTreeMap<u64, mpsc::Sender<Value>>>,
    asked: AtomicU64,
    used: Mutex<Instant>,
    tools: Mutex<Vec<Value>>,
    /// The runtime of the open place and the id the program knows it by.
    studio: Mutex<Option<(String, String)>>,
}

fn program(pid: u32) -> Result<PathBuf> {
    #[cfg(target_os = "linux")]
    let program = {
        let _ = pid;
        crate::project::workflows::studio_content()?.with_file_name("StudioMCP.exe")
    };
    #[cfg(windows)]
    let program = input_inject::process_executable_path(pid)?.with_file_name("StudioMCP.exe");
    #[cfg(target_os = "macos")]
    let program = {
        let beside = input_inject::process_executable_path(pid)?.with_file_name("StudioMCP");
        match beside.is_file() {
            true => beside,
            false => "/Applications/RobloxStudio.app/Contents/MacOS/StudioMCP".into(),
        }
    };
    ensure!(
        program.is_file(),
        "This Studio comes without its MCP program, {}; a newer Studio has it",
        program.display()
    );
    Ok(program)
}

/// The program that a test has in place of Studio's own, by its Studio.
#[cfg(test)]
static TEST_PROGRAMS: Mutex<BTreeMap<u32, fn() -> Command>> = Mutex::new(BTreeMap::new());

fn command(pid: u32) -> Result<Command> {
    #[cfg(test)]
    if let Some(program) = TEST_PROGRAMS.lock_recover().get(&pid) {
        return Ok(program());
    }
    ensure!(
        Kind::of(pid) != Kind::Headless,
        "Studio's own MCP program works only with a Studio that has a window, and this one runs without. `rbx sx --save` closes it and keeps its changes, then `rbx so PLACE --headless=false` opens the place in a window"
    );
    let program = program(pid)?;
    #[cfg(target_os = "linux")]
    let command = {
        let mut command = crate::studio::native::serializer::wine_command(pid)?;
        command.arg(program);
        command
    };
    #[cfg(target_os = "macos")]
    let command = Command::new(program);
    #[cfg(windows)]
    let command = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut command = Command::new(program);
        command.creation_flags(CREATE_NO_WINDOW);
        command
    };
    Ok(command)
}

/// Where Studio keeps what each account set for its Assistant.
fn assistant_settings() -> Option<PathBuf> {
    #[cfg(windows)]
    let data = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Roblox");
    #[cfg(target_os = "macos")]
    let data = PathBuf::from(std::env::var_os("HOME")?).join("Library/Roblox");
    #[cfg(target_os = "linux")]
    let data = crate::project::workflows::vinegar::roblox_directory()?;
    Some(data.join("AssistantSettings"))
}

/// Whether Studio's settings say that no account lets the MCP program in, which
/// is so until the user turns it on.
fn shut_out(settings: &Path) -> bool {
    let Ok(accounts) = fs::read_dir(settings) else {
        return false;
    };
    !accounts.flatten().any(|account| {
        let text = fs::read(account.path()).unwrap_or_default();
        let settings = serde_json::from_slice::<Value>(&text).unwrap_or_default();
        settings["mcp-server"]["enabled"] == true
    })
}

impl Server {
    fn of(pid: u32) -> Result<Arc<Self>> {
        static SERVERS: Mutex<BTreeMap<u32, Arc<Server>>> = Mutex::new(BTreeMap::new());
        let mut servers = SERVERS.lock_recover();
        servers.retain(|_, server| server.input.lock_recover().is_some());
        if let Some(server) = servers.get(&pid) {
            *server.used.lock_recover() = Instant::now();
            return Ok(Arc::clone(server));
        }
        let server = Self::start(command(pid)?, IDLE);
        let server = server.context("Studio's MCP program did not start")?;
        servers.insert(pid, Arc::clone(&server));
        Ok(server)
    }

    /// Starts the program, which ends once it is asked nothing for as long as
    /// `rest`.
    fn start(mut command: Command, rest: Duration) -> Result<Arc<Self>> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let output = child.stdout.take().context("It has no output")?;
        let server = Arc::new(Self {
            input: Mutex::new(child.stdin.take()),
            waiting: Mutex::default(),
            asked: AtomicU64::new(1),
            used: Mutex::new(Instant::now()),
            tools: Mutex::default(),
            studio: Mutex::default(),
        });
        let hears = Arc::clone(&server);
        thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                hears.hear(&line);
            }
            hears.end();
            hears.waiting.lock_recover().clear();
            let _ = child.kill();
            let _ = child.wait();
        });
        let rests = Arc::clone(&server);
        thread::spawn(move || {
            while rests.input.lock_recover().is_some() {
                thread::sleep(rest);
                let idle = rests.used.lock_recover().elapsed() >= rest;
                if idle && rests.waiting.lock_recover().is_empty() {
                    rests.end();
                }
            }
        });
        let hello = json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "renium", "version": crate::app::build::VERSION },
        });
        let begun = server.ask("initialize", hello, START_LIMIT).and_then(|_| {
            server.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        });
        if let Err(error) = begun {
            server.end();
            return Err(error);
        }
        Ok(server)
    }

    /// The program ends once nothing more can come.
    fn end(&self) {
        self.input.lock_recover().take();
    }

    fn send(&self, message: &Value) -> Result<()> {
        let mut input = self.input.lock_recover();
        let input = input.as_mut().context("Studio's MCP program has ended")?;
        writeln!(input, "{message}").context("Studio's MCP program has ended")
    }

    /// Takes one line of the program. A question of its own, such as a form
    /// that would widen the rights of an agent, is the user's and stays
    /// unanswered.
    fn hear(&self, line: &str) {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let id = &message["id"];
        if let Some(method) = message["method"].as_str() {
            if method == "notifications/tools/list_changed" {
                self.tools.lock_recover().clear();
            }
            let mut answer = json!({ "jsonrpc": "2.0", "id": id });
            match method {
                "ping" => answer["result"] = json!({}),
                _ => answer["error"] = json!({ "code": -32601, "message": "Not supported" }),
            }
            if !id.is_null() {
                let _ = self.send(&answer);
            }
            return;
        }
        let asked = id.as_u64();
        if let Some(waiting) = asked.and_then(|id| self.waiting.lock_recover().remove(&id)) {
            let _ = waiting.send(message);
        }
    }

    fn ask(&self, method: &str, params: Value, limit: Duration) -> Result<Value> {
        let id = self.asked.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = mpsc::channel();
        self.waiting.lock_recover().insert(id, sender);
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let answer = self.send(&request).and_then(|()| {
            receiver.recv_timeout(limit).map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => anyhow!(
                    "Studio's MCP program did not answer within {} s",
                    limit.as_secs()
                ),
                mpsc::RecvTimeoutError::Disconnected => anyhow!("Studio's MCP program has ended"),
            })
        });
        self.waiting.lock_recover().remove(&id);
        *self.used.lock_recover() = Instant::now();
        let mut answer = answer?;
        if let Some(message) = answer["error"]["message"].as_str() {
            bail!("Studio's MCP program refused this: {message}");
        }
        Ok(answer["result"].take())
    }

    fn tool(&self, name: &str, arguments: &Value, limit: Duration) -> Result<Value> {
        let call = json!({ "name": name, "arguments": arguments });
        self.ask("tools/call", call, limit)
    }

    /// The tools of the Studio that joined: until one did the program names few.
    fn tools(&self) -> Result<Vec<Value>> {
        let mut listed = self.ask("tools/list", json!({}), ASK_LIMIT)?;
        let tools = listed["tools"].as_array_mut().map(std::mem::take);
        let mut tools = tools.unwrap_or_default();
        // It has the client show a form that lets an agent do more.
        tools.retain(|tool| tool["name"] != "request_permission_change");
        self.tools.lock_recover().clone_from(&tools);
        Ok(tools)
    }

    /// What a tool takes, by its schema.
    fn takes(&self, tool: &str) -> Result<Value> {
        let of = |tools: &[Value]| {
            let known = tools.iter().find(|known| known["name"] == tool);
            known.map(|known| known["inputSchema"]["properties"].clone())
        };
        let known = of(&self.tools.lock_recover());
        match known {
            Some(known) => Ok(known),
            None => of(&self.tools()?).with_context(|| {
                format!("Studio's MCP program has no tool {tool}; `rbx tool` lists what it has")
            }),
        }
    }

    /// The id by which the program knows the Studio of this runtime.
    fn studio(&self, bridge: &BridgeServer, runtime: &str) -> Result<String> {
        let mut known = self.studio.lock_recover();
        if let Some((of, id)) = &*known
            && of == runtime
        {
            return Ok(id.clone());
        }
        mark(bridge, runtime, &format!("{runtime:?}"))?;
        let found = self.marked_studio(runtime);
        let _ = mark(bridge, runtime, "nil");
        let id = found?;
        *known = Some((runtime.to_string(), id.clone()));
        Ok(id)
    }

    fn marked_studio(&self, runtime: &str) -> Result<String> {
        let started = Instant::now();
        let limit = match assistant_settings().is_some_and(|settings| shut_out(&settings)) {
            true => UNLIKELY_JOIN_LIMIT,
            false => JOIN_LIMIT,
        };
        let code = format!("return game:GetService('CoreGui'):GetAttribute('{MARK}')");
        let mut others = HashSet::new();
        loop {
            let listed = content(&self.tool("list_roblox_studios", &json!({}), ASK_LIMIT)?);
            for id in (listed.result["studios"].as_array().into_iter().flatten())
                .filter_map(|studio| studio["id"].as_str())
            {
                if others.contains(id) {
                    continue;
                }
                let look = json!({ "studio_id": id, "datamodel_type": "Edit", "code": code });
                let seen = content(&self.tool("execute_luau", &look, ASK_LIMIT)?);
                if seen.text.trim() == runtime {
                    return Ok(id.to_string());
                }
                if !seen.failed {
                    others.insert(id.to_string());
                }
            }
            ensure!(
                started.elapsed() < limit,
                "Studio does not let its MCP program in. The user turns that on in this Studio: MCP at the bottom right, Enable Studio as MCP server"
            );
            thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Sets the mark of this Studio to a Luau value.
fn mark(bridge: &BridgeServer, runtime: &str, value: &str) -> Result<()> {
    let code = format!("game:GetService('CoreGui'):SetAttribute('{MARK}', {value})");
    let mut request = luau_request(&code, "ReniumTools", BridgeTarget::Edit, 5.0)?;
    request["ownRead"] = json!(true);
    let result = bridge.call_for_runtime_with_timeout(
        "executeLuau",
        request,
        BridgeTarget::Edit,
        runtime,
        Some(Duration::from_secs(8)),
    )?;
    ensure_luau_api_ok(&result)
}

/// What a tool answered: its data, the text beside that and its pictures.
#[derive(Default)]
struct Content {
    failed: bool,
    text: String,
    result: Value,
    pictures: Vec<(String, Vec<u8>)>,
}

fn content(answer: &Value) -> Content {
    let mut read = Content {
        failed: answer["isError"] == true,
        ..Content::default()
    };
    let mut texts = Vec::new();
    for item in answer["content"].as_array().into_iter().flatten() {
        if let Some(text) = item["text"].as_str() {
            match serde_json::from_str::<Value>(text) {
                Ok(data) if data.is_object() || data.is_array() => read.result = data,
                _ => texts.push(text),
            }
        } else if let Some(data) = item["data"].as_str()
            && let Ok(bytes) = STANDARD.decode(data)
        {
            let kind = item["mimeType"].as_str().unwrap_or("image/png");
            let extension = kind.rsplit('/').next().unwrap_or("png");
            read.pictures
                .push((extension.replace("jpeg", "jpg"), bytes));
        }
    }
    read.text = texts.join("\n");
    if answer["structuredContent"].is_object() {
        read.result = answer["structuredContent"].clone();
    }
    read
}

/// What a tool answered, as a command of Renium gives it.
fn told(answer: &Value) -> Result<Value> {
    let read = content(answer);
    if read.failed {
        match read.result["message"].as_str() {
            Some(message) => bail!("{message}"),
            None if read.text.is_empty() => bail!("{}", read.result),
            None => bail!("{}", read.text),
        }
    }
    let mut told = json!({});
    if !read.text.is_empty() {
        told["text"] = json!(read.text);
    }
    if !read.result.is_null() {
        told["result"] = read.result;
    }
    for (extension, bytes) in read.pictures {
        let file = captures::new_file("tool", &extension)?;
        fs::write(&file, bytes)?;
        let files = told["files"].take();
        let mut files = files.as_array().cloned().unwrap_or_default();
        files.push(json!(file));
        told["files"] = json!(files);
    }
    Ok(told)
}

/// Studio in Wine names a file of Linux by a path of its own.
#[cfg(target_os = "linux")]
fn as_studio_reads(value: &mut Value) {
    match value {
        Value::String(text) if text.starts_with('/') && Path::new(text).is_file() => {
            let path = crate::project::workflows::vinegar::wine_path(text.as_ref());
            *text = path.to_string_lossy().into_owned();
        }
        Value::Array(values) => values.iter_mut().for_each(as_studio_reads),
        Value::Object(values) => values.values_mut().for_each(as_studio_reads),
        _ => {}
    }
}

/// Runs a tool in the Studio of `runtime` and gives what it answered.
pub(crate) fn call(
    bridge: &BridgeServer,
    runtime: &str,
    tool: &str,
    arguments: &Value,
) -> Result<Value> {
    let server = Server::of(bridge.studio_pid_for_runtime(BridgeTarget::Edit, runtime)?)?;
    let studio = server.studio(bridge, runtime)?;
    let schema = server.takes(tool)?;
    let takes = |name: &str| !schema[name].is_null();
    let mut arguments = arguments.clone();
    for (name, value) in arguments.as_object_mut().into_iter().flatten() {
        ensure!(
            takes(name),
            "{tool} takes no {name}; `rbx tool {tool} --about` lists what it takes"
        );
        // A command line gives every value as text.
        if let Some(text) = value.as_str()
            && schema[name]["type"]
                .as_str()
                .is_some_and(|kind| kind != "string")
        {
            *value = serde_json::from_str(text)
                .with_context(|| format!("{name} of {tool} is {}", schema[name]["type"]))?;
        }
    }
    #[cfg(target_os = "linux")]
    as_studio_reads(&mut arguments);
    if takes("studio_id") {
        arguments["studio_id"] = json!(studio);
    }
    if takes("datamodel_type") && arguments["datamodel_type"].is_null() {
        arguments["datamodel_type"] = json!("Edit");
    }
    if !takes("async") {
        return told(&server.tool(tool, &arguments, TOOL_LIMIT)?);
    }
    arguments["async"] = json!(true);
    let begun = server.tool(tool, &arguments, TOOL_LIMIT)?;
    let Some(job) = content(&begun).result["jobId"].as_str().map(str::to_string) else {
        return told(&begun);
    };
    let started = Instant::now();
    while started.elapsed() < GENERATION_LIMIT {
        let wait = json!({ "studio_id": arguments["studio_id"], "jobId": job, "timeout": 45 });
        let state = server.tool("wait_job_finished", &wait, ASK_LIMIT * 3)?;
        let state = content(&state);
        ensure!(!state.failed, "{}", state.text);
        match state.result["status"].as_str() {
            Some("Completed" | "Failed") => return told(&state.result["jobResult"]),
            Some("Cancelled") => bail!("{tool} was cancelled in Studio"),
            _ => {}
        }
    }
    bail!(
        "{tool} is still not done after {} minutes; Roblox may end it later in the place",
        GENERATION_LIMIT.as_secs() / 60
    )
}

/// A tool that runs beside its command.
struct Job {
    id: String,
    answer: Mutex<Option<std::result::Result<Value, String>>>,
    done: Condvar,
}

static JOBS: Mutex<VecDeque<Arc<Job>>> = Mutex::new(VecDeque::new());

impl Job {
    fn start(run: impl FnOnce() -> Result<Value> + Send + 'static) -> Result<Arc<Self>> {
        static STARTED: AtomicU64 = AtomicU64::new(1);
        let mut jobs = JOBS.lock_recover();
        if jobs.len() >= JOBS_KEPT {
            let ended = jobs
                .iter()
                .position(|job| job.answer.lock_recover().is_some());
            let ended = ended.context("Too many tools of Studio still run")?;
            jobs.remove(ended);
        }
        let job = Arc::new(Self {
            id: format!("t{}", STARTED.fetch_add(1, Ordering::Relaxed)),
            answer: Mutex::default(),
            done: Condvar::new(),
        });
        jobs.push_back(Arc::clone(&job));
        drop(jobs);
        let runs = Arc::clone(&job);
        thread::spawn(move || {
            let answer = run().map_err(|error| format!("{error:#}"));
            *runs.answer.lock_recover() = Some(answer);
            runs.done.notify_all();
        });
        Ok(job)
    }

    /// The answer, or that it still runs after `wait`.
    fn told(&self, wait: Duration) -> Result<Value> {
        let answer = self.answer.lock_recover();
        let (answer, _) = (self.done)
            .wait_timeout_while(answer, wait, |answer| answer.is_none())
            .map_err(|_| anyhow!("The tool ended without an answer"))?;
        match &*answer {
            None => Ok(json!({ "status": "running", "jobId": self.id })),
            Some(Ok(answer)) => Ok(answer.clone()),
            Some(Err(error)) => bail!("{error}"),
        }
    }
}

/// Whether `rbx js` asks for a job of this daemon.
pub(crate) fn is_job(id: &str) -> bool {
    id.strip_prefix('t')
        .is_some_and(|number| number.parse::<u64>().is_ok())
}

/// Puts what a generator `made` where the command wants it, names it and says
/// what it is. Before anything is made it only looks whether that place can be
/// reached.
fn place(bridge: &BridgeServer, runtime: &str, made: &Value, wanted: &Value) -> Result<Value> {
    let mut wanted = wanted.clone();
    if made.is_null() {
        wanted["name"] = Value::Null;
    } else {
        wanted["tag"] = made["tag"].clone();
        if let Some(path) = made["clipPath"].as_str().or(wanted["made"].as_str()) {
            wanted["path"] = json!(path);
        }
    }
    let mut placed = bridge.call_for_runtime_with_timeout(
        "placeMade",
        wanted,
        BridgeTarget::Edit,
        runtime,
        Some(Duration::from_secs(20)),
    )?;
    ensure_plugin_api_ok(&placed)?;
    if let Some(id) = made["publishedAssetId"].as_str() {
        placed["assetId"] = json!(id.trim_start_matches("rbxassetid://"));
    }
    Ok(placed)
}

/// Serves `rbx tool` and what is built on it: `tool` with its `arguments`, an
/// `image` file one of them names, and `place` for what it makes; the answer of
/// a `job`; or the `tools` there are.
pub(crate) fn request(parameters: &Value, bridge: &Arc<BridgeServer>) -> Result<Value> {
    let wait = parameters["waitSeconds"].as_f64().unwrap_or(0.0);
    let wait = Duration::from_secs_f64(wait.clamp(0.0, 120.0));
    if let Some(id) = parameters["job"].as_str() {
        let job = JOBS.lock_recover().iter().find(|job| job.id == id).cloned();
        let job = job.with_context(|| {
            format!("There is no job {id} now; what a finished one made is in the place")
        })?;
        return job.told(wait);
    }
    let runtime = bridge
        .runtime_pin_for_selector(BridgeTarget::Edit, None)?
        .runtime_id;
    if parameters["games"] == true {
        return crate::cloud::games_under_login(bridge);
    }
    let Some(tool) = parameters["tool"].as_str().map(str::to_string) else {
        let server = Server::of(bridge.studio_pid_for_runtime(BridgeTarget::Edit, &runtime)?)?;
        server.studio(bridge, &runtime)?;
        return Ok(json!({ "tools": server.tools()? }));
    };
    let (parameters, bridge) = (parameters.clone(), Arc::clone(bridge));
    let job = Job::start(move || {
        let wanted = &parameters["place"];
        if wanted.is_object() {
            place(&bridge, &runtime, &Value::Null, wanted)?;
        }
        let mut arguments = parameters["arguments"].clone();
        if let Some(file) = parameters["image"]["file"].as_str() {
            let stored = json!({ "filePath": file });
            let stored = call(&bridge, &runtime, "store_image", &stored)?;
            let name = parameters["image"]["as"].as_str().unwrap_or_default();
            arguments[name] = stored["text"].clone();
        }
        let made = call(&bridge, &runtime, &tool, &arguments)?;
        if !wanted.is_object() {
            return Ok(made);
        }
        // What was made is not null, also where the tool says nothing of it.
        let made = json!({
            "tag": made["result"]["tag"],
            "clipPath": made["result"]["clipPath"],
            "publishedAssetId": made["result"]["publishedAssetId"],
        });
        place(&bridge, &runtime, &made, wanted)
            .with_context(|| format!("It is made, but not in its place: {made}"))
    })?;
    let answer = job.told(wait);
    if !matches!(&answer, Ok(answer) if answer["status"] == "running") {
        JOBS.lock_recover().retain(|known| known.id != job.id);
    }
    answer
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn a_tools_answer_is_its_data_beside_its_text() {
        let answer = json!({ "isError": false, "content": [
            { "type": "text", "text": "Saved: Saved to Roblox." },
            { "type": "text", "text": "{\"status\":\"Saved\",\"version\":3}" },
        ] });
        let told = told(&answer).unwrap();
        assert_eq!(told["text"], "Saved: Saved to Roblox.");
        assert_eq!(told["result"]["version"], 3);
        let refused = json!({ "isError": true, "content": [{ "type": "text", "text": "No" }] });
        assert_eq!(super::told(&refused).unwrap_err().to_string(), "No");
    }

    #[test]
    fn only_settings_without_the_switch_shut_the_program_out() {
        let folder = crate::tests::support::temp_dir("assistant-settings");
        assert!(!shut_out(&folder.join("none")));
        fs::write(folder.join("1.json"), r#"{"other":true}"#).unwrap();
        assert!(shut_out(&folder));
        let on = r#"{"mcp-server":{"enabled":true}}"#;
        fs::write(folder.join("2.json"), on).unwrap();
        assert!(!shut_out(&folder));
    }

    #[test]
    fn a_job_is_read_until_it_ends() {
        let (end, ended) = mpsc::channel::<()>();
        let job = Job::start(move || {
            ended.recv()?;
            Ok(json!({ "text": "made" }))
        })
        .unwrap();
        assert!(is_job(&job.id));
        assert_eq!(job.told(Duration::ZERO).unwrap()["status"], "running");
        end.send(()).unwrap();
        assert_eq!(job.told(ASK_LIMIT).unwrap()["text"], "made");
    }
    const STANDS_IN: &str = "RENIUM_TEST_STUDIO_MCP";

    /// No test of its own: others start it in place of Studio's MCP program. It
    /// serves the Studio `mine` beside another one, asks for more rights, and
    /// its tool `heard` tells what came to it.
    #[test]
    fn stands_in_for_the_program_of_studio() {
        if std::env::var_os(STANDS_IN).is_none() {
            return;
        }
        let kinds = |kinds: &[(&str, &str)]| {
            let kinds = kinds.iter();
            let kinds = kinds.map(|(name, kind)| (name.to_string(), json!({ "type": kind })));
            json!({ "properties": Value::Object(kinds.collect()) })
        };
        let tools = json!([
            { "name": "request_permission_change", "inputSchema": kinds(&[]) },
            { "name": "heard", "inputSchema": kinds(&[]) },
            { "name": "store_image", "inputSchema": kinds(&[("filePath", "string")]) },
            { "name": "fails", "inputSchema": kinds(&[("studio_id", "string")]) },
            { "name": "save_place", "inputSchema": kinds(&[
                ("studio_id", "string"),
                ("notes", "string"),
            ]) },
            { "name": "generate_mesh", "inputSchema": kinds(&[
                ("studio_id", "string"),
                ("async", "boolean"),
                ("datamodel_type", "string"),
                ("textPrompt", "string"),
                ("maxTriangles", "integer"),
                ("hintImage", "string"),
            ]) },
        ]);
        let text = |text: &str| json!({ "content": [{ "type": "text", "text": text }] });
        let data = |data: Value| json!({ "structuredContent": data });
        // The harness prints the name of this test without an end of its line.
        std::println!();
        let mut heard = Vec::new();
        let mut waited = 0;
        for line in std::io::stdin().lines() {
            let asked = serde_json::from_str::<Value>(&line.unwrap()).unwrap();
            if asked["method"] == "notifications/initialized" {
                for (id, method) in [(900, "elicitation/create"), (901, "ping")] {
                    std::println!("{}", json!({ "id": id, "method": method, "params": {} }));
                }
                continue;
            }
            if asked["method"].is_null() {
                heard.push(asked);
                continue;
            }
            let call = &asked["params"];
            let result = match call["name"].as_str() {
                None if asked["method"] == "tools/list" => json!({ "tools": tools }),
                None => json!({}),
                Some("list_roblox_studios") => {
                    data(json!({ "studios": [{ "id": "other" }, { "id": "mine" }] }))
                }
                Some("execute_luau") if call["arguments"]["studio_id"] == "mine" => text("one"),
                Some("execute_luau") => text("nil"),
                Some("heard") => data(json!({ "heard": heard })),
                Some("save_place") => {
                    let busy = call["arguments"]["notes"] == "busy";
                    let status = if busy { "Failed" } else { "Saved" };
                    data(json!({ "status": status, "took": call["arguments"] }))
                }
                Some("fails") => {
                    let mut answer = text("Roblox has no room for it");
                    answer["isError"] = json!(true);
                    answer
                }
                Some("wait_job_finished") => {
                    waited += 1;
                    data(match waited {
                        1 => json!({ "status": "Running" }),
                        _ => json!({
                            "status": "Completed",
                            "jobResult": data(json!({ "tag": "made-1" })),
                        }),
                    })
                }
                Some(tool) => {
                    heard.push(json!([tool, call["arguments"]]));
                    match tool {
                        "store_image" => text("rbxtemp://1"),
                        _ => data(json!({ "jobId": "7" })),
                    }
                }
            };
            std::println!("{}", json!({ "id": asked["id"], "result": result }));
        }
    }

    fn stand_in() -> Command {
        let mut program = Command::new(std::env::current_exe().unwrap());
        let test = "studio::automation::roblox_tools::tests::stands_in_for_the_program_of_studio";
        program.args(["--exact", test, "--nocapture"]);
        program.env(STANDS_IN, "1");
        program
    }

    /// What the plugins of these Studios were asked, by the process of each.
    static ASKED: Mutex<Vec<(u32, Value)>> = Mutex::new(Vec::new());

    /// A bridge with the Studio `one`, whose MCP program a test stands in for.
    /// Its plugin says what it was asked to place, and whether several people
    /// edit its place.
    pub(crate) fn studio_with_tools(pid: u32, team_create: bool) -> Arc<BridgeServer> {
        use tungstenite::{Message, WebSocket, protocol::Role};
        TEST_PROGRAMS.lock_recover().insert(pid, stand_in);
        let bridge = Arc::new(crate::studio::bridge::routing_tests::fixture());
        let info = crate::studio::bridge::routing_tests::edit_info("one", 5);
        let peer = crate::studio::bridge::routing_tests::connect_from(pid, &bridge, 0, info);
        let mut peer = WebSocket::from_raw_socket(peer, Role::Client, None);
        thread::spawn(move || {
            while let Ok(Message::Text(text)) = peer.read() {
                let asked = serde_json::from_str::<Value>(&text).unwrap();
                ASKED.lock_recover().push((pid, asked.clone()));
                let result =
                    json!({ "ok": true, "placed": asked["params"], "teamCreate": team_create });
                let answer = json!({ "id": asked["id"], "ok": true, "result": result });
                if peer.send(Message::text(answer.to_string())).is_err() {
                    break;
                }
            }
        });
        bridge
    }

    #[test]
    fn a_tool_runs_in_the_studio_of_the_project_and_what_it_makes_goes_to_its_place() {
        let bridge = studio_with_tools(4_000_000_001, false);
        let picture = crate::tests::support::temp_dir("tool-picture").join("chest.png");
        fs::write(&picture, "").unwrap();
        let wanted = json!({ "name": "Chest", "parentPath": "Workspace.Made" });
        let order = json!({
            "tool": "generate_mesh",
            "arguments": { "textPrompt": "12", "maxTriangles": "500" },
            "image": { "file": picture, "as": "hintImage" },
            "place": wanted,
        });
        let begun = request(&order, &bridge).unwrap();
        assert_eq!(begun["status"], "running");
        let wait = json!({ "job": begun["jobId"], "waitSeconds": 60 });
        let made = request(&wait, &bridge).unwrap();
        for (name, value) in [
            ("name", "Chest"),
            ("parentPath", "Workspace.Made"),
            ("tag", "made-1"),
        ] {
            assert_eq!(made["placed"][name], value, "{made}");
        }
        let heard = request(&json!({ "tool": "heard", "waitSeconds": 60 }), &bridge).unwrap();
        let heard = heard["result"]["heard"].as_array().unwrap();
        let of = |name: &str| heard.iter().find(|call| call[0] == name).unwrap();
        let stored = of("store_image")[1]["filePath"].as_str().unwrap();
        assert!(stored.ends_with("chest.png"), "{stored}");
        assert_eq!(
            of("generate_mesh")[1],
            json!({
                "studio_id": "mine",
                "async": true,
                "datamodel_type": "Edit",
                "textPrompt": "12",
                "maxTriangles": 500,
                "hintImage": "rbxtemp://1",
            })
        );
        // Its form for more rights is the user's; only the other question is answered.
        let answer = |id: u64| heard.iter().find(|answer| answer["id"] == id).unwrap();
        assert!(answer(900)["error"].is_object() && answer(900)["result"].is_null());
        assert!(answer(901)["result"].is_object());
    }

    #[test]
    fn the_program_of_studio_runs_while_it_is_used_and_looks_for_its_studio_once() {
        let pid = 4_000_000_003;
        let bridge = studio_with_tools(pid, false);
        let works = || {
            let heard = request(&json!({ "tool": "heard", "waitSeconds": 60 }), &bridge);
            assert!(heard.unwrap()["result"]["heard"].is_array());
        };
        works();
        works();
        let asked = ASKED.lock_recover().clone();
        let marks = (asked.iter())
            .filter(|(of, asked)| *of == pid && asked["method"] == "executeLuau")
            .map(|(_, asked)| {
                (
                    asked["params"]["code"].as_str().unwrap(),
                    &asked["params"]["ownRead"],
                )
            });
        let code = |value: &str| {
            format!("game:GetService('CoreGui'):SetAttribute('ReniumStudio', {value})")
        };
        let own = json!(true);
        assert_eq!(
            marks.collect::<Vec<_>>(),
            [(&*code("\"one\""), &own), (&*code("nil"), &own)]
        );

        let server = Server::of(pid).unwrap();
        let known = || server.tools.lock_recover().len();
        assert_eq!(known(), 5);
        server.hear(r#"{"method":"notifications/message"}"#);
        assert_eq!(known(), 5);
        server.hear(r#"{"method":"notifications/tools/list_changed"}"#);
        assert_eq!(known(), 0);
        let used = *server.used.lock_recover();
        thread::sleep(Duration::from_millis(20));
        assert!(Arc::ptr_eq(&server, &Server::of(pid).unwrap()));
        assert!(*server.used.lock_recover() > used, "it is about to be used");
        server.end();
        works();

        let server = Server::start(stand_in(), Duration::from_secs(1)).unwrap();
        let began = Instant::now();
        while server.input.lock_recover().is_some() {
            assert!(began.elapsed() < ASK_LIMIT, "nobody asked it anything");
            thread::sleep(Duration::from_millis(20));
        }
        let ended = server.tools().unwrap_err().to_string();
        assert_eq!(ended, "Studio's MCP program has ended");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_a_file_that_is_there_gets_the_path_that_wine_has_for_it() {
        let file = crate::tests::support::temp_dir("tool-path").join("a.png");
        fs::write(&file, "").unwrap();
        let mut values = json!({ "file": [file], "asset": "/game/Workspace", "text": "12" });
        as_studio_reads(&mut values);
        let told = values["file"][0].as_str().unwrap();
        assert!(!told.starts_with('/') && told.ends_with("a.png"), "{told}");
        assert_eq!(
            [&values["asset"], &values["text"]],
            ["/game/Workspace", "12"]
        );
    }

    #[test]
    fn the_tools_of_studio_are_listed_and_a_wrong_call_says_what_is_wrong() {
        let bridge = studio_with_tools(4_000_000_002, false);
        let listed = request(&json!({}), &bridge).unwrap();
        let names = listed["tools"].as_array().unwrap().iter();
        let names = names
            .map(|tool| tool["name"].as_str().unwrap())
            .collect::<Vec<_>>();
        let all = [
            "heard",
            "store_image",
            "fails",
            "save_place",
            "generate_mesh",
        ];
        assert_eq!(names, all);
        for (tool, arguments, told) in [
            ("fails", json!({}), "Roblox has no room for it"),
            ("fly", json!({}), "has no tool fly; `rbx tool` lists"),
            ("fails", json!({ "far": "1" }), "fails takes no far"),
            (
                "generate_mesh",
                json!({ "maxTriangles": "many" }),
                "maxTriangles of generate_mesh is",
            ),
        ] {
            let order = json!({ "tool": tool, "arguments": arguments, "waitSeconds": 60 });
            let error = format!("{:#}", request(&order, &bridge).unwrap_err());
            assert!(error.contains(told), "{tool}: {error}");
        }
        let gone = request(&json!({ "job": "t0" }), &bridge).unwrap_err();
        assert!(
            gone.to_string().contains("There is no job t0 now"),
            "{gone}"
        );
    }
}
