use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use serde_json::{Value, json};

mod scratch;

use scratch::{Scratch, renium};

const VERSION: &str = env!("CARGO_PKG_VERSION");

struct Server {
    child: Child,
    input: ChildStdin,
    lines: mpsc::Receiver<String>,
    id: u64,
}

impl Server {
    fn start(scratch: &Scratch) -> Self {
        Self::of(&mut scratch.command(&["mcp"]))
    }

    fn of(command: &mut Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let (sender, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            input,
            lines,
            id: 0,
        }
    }

    fn send(&mut self, message: Value) {
        writeln!(self.input, "{message}").unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let id = self.id;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let response = self.receive();
        assert_eq!(response["jsonrpc"], "2.0", "{response}");
        assert_eq!(response["id"], id, "{response}");
        response
    }

    fn send_call(&mut self, arguments: Value) {
        self.id += 1;
        self.send(json!({
            "jsonrpc": "2.0",
            "id": self.id,
            "method": "tools/call",
            "params": {"name": "rbx", "arguments": arguments},
        }));
    }

    fn receive(&self) -> Value {
        let line = self
            .lines
            .recv_timeout(Duration::from_secs(60))
            .expect("the server answers every request");
        serde_json::from_str(&line).expect("one JSON message per line")
    }

    fn call(&mut self, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": "rbx", "arguments": arguments}))["result"].clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn a_client_initializes_lists_the_tool_and_runs_rbx() {
    let scratch = Scratch::new("handshake");
    // What is wrong with a project is for its commands to say.
    fs::write(scratch.0.join("renium.project.jsonc"), "{").unwrap();
    let mut server = Server::start(&scratch);
    let client = json!({"name": "test", "version": "1"});
    let initialized = server.request(
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": client}),
    );
    assert_eq!(
        initialized["result"],
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "renium", "version": VERSION},
        })
    );
    server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    assert_eq!(server.request("ping", json!({}))["result"], json!({}));
    let listed = server.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "rbx");
    assert_eq!(tools[0]["_meta"]["anthropic/alwaysLoad"], true);
    // Every conversation pays for this text, which says what goes into one call.
    let costs = listed.to_string().len();
    assert!(costs < 4000, "{costs} bytes");
    for shortcut in ["sg TEXT --fn", "sr A B:20-45", "all in one call"] {
        let description = tools[0]["description"].as_str().unwrap();
        assert!(description.contains(shortcut), "{shortcut}");
    }
    #[cfg(any(windows, target_os = "linux"))]
    {
        let (kilobytes, threads, workers) = cost(server.child.id());
        assert!(
            kilobytes < 3 * 1024 && threads < 5 && workers == 0,
            "a server no call reached yet: {kilobytes} KB, {threads} threads, {workers} workers"
        );
    }
    assert_eq!(
        tools[0]["inputSchema"]["properties"]["run"]["type"],
        "string"
    );
    assert_eq!(
        server.call(json!({"run": "rbx --version"})),
        json!({"content": [{"type": "text", "text": format!("renium {VERSION}")}], "isError": false})
    );
    fs::remove_file(scratch.0.join("renium.project.jsonc")).unwrap();
    let endless = server.call(json!({"args": ["co", "--follow"]}));
    assert!(texts(&endless)[0].contains("--since"), "{endless}");
    assert_eq!(
        server.request("resources/list", json!({}))["error"]["code"],
        -32601
    );
    let name = |name: &str| json!({"name": name, "arguments": {}});
    let of_roblox = server.request("tools/call", name("generate_mesh"));
    let told = of_roblox["error"]["message"].as_str().unwrap();
    assert!(
        told.starts_with("Unknown tool: generate_mesh; ") && told.contains("`gm"),
        "{told}"
    );
    let unknown = server.request("tools/call", name("nobodys_tool"));
    assert_eq!(unknown["error"]["message"], "Unknown tool: nobodys_tool");
    let older = server.request(
        "initialize",
        json!({"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": client}),
    );
    assert_eq!(older["result"]["protocolVersion"], "2024-11-05");
}

#[test]
fn persistent_worker_isolates_per_step_stdin_fields_and_cwd() {
    let scratch = Scratch::new("worker-isolation");
    let dir_a = scratch.0.join("proj_a");
    let dir_b = scratch.0.join("proj_b");
    fs::create_dir_all(&dir_a).unwrap();
    fs::create_dir_all(&dir_b).unwrap();
    fs::write(dir_a.join("a.luau"), "return 1\n").unwrap();
    fs::write(dir_b.join("b.luau"), "return 2\n").unwrap();

    let mut server = Server::start(&scratch);
    let batch = server.call(json!({
        "outputMode": "json",
        "steps": [
            ["--version"],
            {"args": ["--output-mode", "text", "--fields", "ok", "ck", "-"], "stdin": "return 1\n"},
            {"args": ["--output-mode=text", "ck", "-"], "stdin": "return 2\n"},
            {"args": ["ck", "-"], "stdin": "local = broken\n"},
            {"args": ["ck", "-"], "stdin": "return 3\n"}
        ]
    }));
    assert_eq!(batch["isError"], true, "{batch}");
    let content = batch["content"].as_array().unwrap();
    assert_eq!(content.len(), 6, "{batch}");
    assert_eq!(content[5]["text"], "step 4 failed");
    let text = |index: usize| content[index]["text"].as_str().unwrap();
    assert!(text(0).contains(VERSION), "{batch}");

    let step1: Value = serde_json::from_str(text(1)).unwrap();
    assert_eq!(
        step1,
        json!({"ok": true}),
        "step 1 should project --fields ok"
    );

    let step2: Value = serde_json::from_str(text(2)).unwrap();
    assert_eq!(step2["ok"], true, "{step2}");
    assert_eq!(
        step2["checked"], 1,
        "step 2 must not inherit --fields from step 1: {step2}"
    );

    let step3: Value = serde_json::from_str(text(3)).unwrap();
    assert_eq!(
        step3["ok"], false,
        "step 3 must read its own broken stdin: {step3}"
    );
    let after_error: Value = serde_json::from_str(text(4)).unwrap();
    assert_eq!(after_error["ok"], true, "{batch}");
    assert!(after_error["files"].is_array(), "uses the call's JSON mode");

    let recovered = server.call(json!({"args": ["ck", "-"], "stdin": "return 3\n"}));
    assert_eq!(recovered["isError"], false, "{recovered}");
    let recovered_body: Value =
        serde_json::from_str(recovered["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        recovered_body["checked"], 1,
        "next call must recover in text mode: {recovered_body}"
    );

    let check_a = server.call(json!({"cwd": "proj_a", "args": ["ck", "a.luau"]}));
    assert_eq!(check_a["isError"], false, "{check_a}");
    let check_b = server.call(json!({"cwd": "~/proj_b", "args": ["ck", "b.luau"]}));
    assert_eq!(check_b["isError"], false, "{check_b}");
    let missing_a_in_b = server.call(json!({"cwd": "proj_b", "args": ["ck", "a.luau"]}));
    assert_eq!(missing_a_in_b["isError"], true, "{missing_a_in_b}");
}

/// The memory this process filled for itself in KB, its threads and its children.
#[cfg(target_os = "linux")]
fn cost(process: u32) -> (usize, usize, usize) {
    let read = |file: &str| fs::read_to_string(format!("/proc/{process}/{file}")).unwrap();
    let memory = read("smaps_rollup");
    let memory = memory.split("Anonymous:").nth(1).unwrap();
    let children = read(&format!("task/{process}/children"));
    (
        memory.split_whitespace().next().unwrap().parse().unwrap(),
        fs::read_dir(format!("/proc/{process}/task"))
            .unwrap()
            .count(),
        children.split_whitespace().count(),
    )
}

#[cfg(windows)]
fn cost(process: u32) -> (usize, usize, usize) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, PAGE_WRITECOPY, VirtualQueryEx,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
    };

    const PAGE: usize = 4096;
    // SAFETY: the structures are plain data, told their size, the buffer holds
    // the region read into it, and all outlive the calls.
    unsafe {
        let access = PROCESS_QUERY_INFORMATION | PROCESS_VM_READ;
        let handle = OpenProcess(access, 0, process);
        let mut region: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        let (mut filled, mut at) = (0, std::ptr::null::<std::ffi::c_void>());
        while VirtualQueryEx(handle, at, &raw mut region, size_of_val(&region)) != 0 {
            let writable = matches!(region.Protect, PAGE_READWRITE | PAGE_WRITECOPY);
            if region.State == MEM_COMMIT && writable {
                let mut bytes = vec![0u8; region.RegionSize];
                let (into, none) = (bytes.as_mut_ptr().cast(), std::ptr::null_mut());
                ReadProcessMemory(handle, region.BaseAddress, into, bytes.len(), none);
                let pages = bytes.chunks(PAGE);
                filled += pages
                    .filter(|page| page.iter().any(|byte| *byte != 0))
                    .count();
            }
            at = region.BaseAddress.byte_add(region.RegionSize);
        }
        CloseHandle(handle);
        assert_ne!(filled, 0);
        let (mut threads, mut children) = (0, 0);
        // Windows runs the hidden console of a program beside it.
        let console = Vec::from_iter("conhost.exe".encode_utf16());
        let processes = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of_val(&entry) as u32;
        let mut more = Process32FirstW(processes, &raw mut entry);
        while more != 0 {
            if entry.th32ProcessID == process {
                threads = entry.cntThreads as usize;
            }
            let works = !entry.szExeFile.starts_with(&console);
            children += usize::from(entry.th32ParentProcessID == process && works);
            more = Process32NextW(processes, &raw mut entry);
        }
        CloseHandle(processes);
        (filled * PAGE / 1024, threads, children)
    }
}

/// Whether something accepts connections on this local port.
fn listening(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(500),
    )
    .is_ok()
}

fn wait_until(what: &str, mut holds: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !holds() {
        assert!(std::time::Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// `docs --serve` never ends by itself and is reachable on its port for as
/// long as it runs.
#[test]
fn a_running_command_ends_when_the_server_is_killed() {
    let scratch = Scratch::new("killed");
    scratch.checked_for_updates();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut server = Server::start(&scratch);
    let arguments = json!({"args": ["docs", "--serve", "--port", port.to_string()]});
    server.send(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": "rbx", "arguments": arguments},
    }));
    wait_until("the command serves its port", || {
        if let Ok(answer) = server.lines.try_recv() {
            panic!("the command ended instead of serving port {port}: {answer}");
        }
        listening(port)
    });
    server.child.kill().unwrap();
    server.child.wait().unwrap();
    wait_until("the command ended with the server", || !listening(port));
}

#[test]
fn an_agent_is_told_once_an_hour_of_a_newer_renium() {
    let scratch = Scratch::new("newer");
    scratch.checked_for_updates();
    let record = scratch.state().join("update-check.json");
    let mut checked: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    checked.as_object_mut().unwrap().remove("error");
    checked["latestVersion"] = json!("99.0.0");
    fs::write(&record, checked.to_string()).unwrap();
    let told_with = |silent: &str| {
        let mut command = scratch.command(&["mcp"]);
        let answer =
            Server::of(command.env("RENIUM_NO_ADVICE", silent)).call(json!({"run": "help ck"}));
        texts(&answer).concat()
    };
    let told = || told_with("0");
    let notice = format!("99.0.0 is available (installed {VERSION}): ");
    assert!(!told_with("1").contains(&notice));
    let first = told();
    assert!(
        first.contains(&notice) && first.contains("rbx upd"),
        "{first}"
    );
    assert!(!told().contains(&notice));
    // Nothing is said of one that is no newer.
    fs::remove_file(scratch.state().join("update-notice.stamp")).unwrap();
    checked["latestVersion"] = json!("0.1.0");
    fs::write(&record, checked.to_string()).unwrap();
    assert!(!told().contains("is available"));
}

#[test]
fn a_daemon_that_cannot_start_says_why() {
    let scratch = Scratch::new("no-start");
    let project = scratch.command(&["init"]).output().unwrap();
    assert!(project.status.success(), "{project:?}");
    let home = scratch.0.join("home");
    fs::write(&home, "a file, so no folder can be made in it").unwrap();
    let start = || {
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let began = std::time::Instant::now();
        let status = scratch
            .command(&["status"])
            .env("HOME", &home)
            .env("LOCALAPPDATA", &home)
            .env("RENIUM_DAEMON_CONTROL_PORT", port.to_string())
            .output()
            .unwrap();
        let took = began.elapsed().as_secs();
        assert!(took < 10, "waited {took} s for a daemon that had ended");
        String::from_utf8_lossy(&status.stderr).into_owned()
    };
    let mut error = start();
    // Another process may have taken the port in between.
    for _ in 0..4 {
        if error.contains("is held by another program") {
            error = start();
        }
    }
    let folder = serde_json::to_string(&home).unwrap();
    let why = format!("Could not create {}", folder.trim_matches('"'));
    let said = error.split_once("The Renium daemon did not start: ");
    assert!(said.is_some_and(|(_, said)| said.contains(&why)), "{error}");
}

#[test]
fn install_registers_claude_code_and_codex_once_and_uninstall_restores_them() {
    let home = Scratch::new("install");
    fs::create_dir_all(home.0.join(".claude")).unwrap();
    fs::create_dir_all(home.0.join(".codex")).unwrap();
    let claude_path = home.0.join(".claude.json");
    let codex_path = home.0.join(".codex").join("config.toml");
    let claude = "{\n  \"numStartups\": 3,\n  \"mcpServers\": {\n    \"other\": {\n      \"command\": \"node\"\n    }\n  }\n}\n";
    let codex = "model = \"gpt-5\"\n# keep this comment\n\n[projects.\"C:\\\\work\"]\ntrust_level = \"trusted\"\n";
    fs::write(&claude_path, claude).unwrap();
    fs::write(&codex_path, codex).unwrap();
    let register = |flag: &str| -> Value {
        let output = home
            .command(&["--output-mode", "json", "mcp", flag])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    };

    let installed = register("--install");
    assert_eq!(installed["ok"], true, "{installed}");
    assert_eq!(
        installed["changed"],
        json!([claude_path, codex_path]),
        "{installed}"
    );
    let command = installed["command"].as_str().unwrap().to_string();
    assert_eq!(
        fs::canonicalize(&command).unwrap(),
        fs::canonicalize(renium()).unwrap()
    );
    let claude_after: Value =
        serde_json::from_str(&fs::read_to_string(&claude_path).unwrap()).unwrap();
    assert_eq!(
        claude_after,
        json!({
            "numStartups": 3,
            "mcpServers": {
                "other": {"command": "node"},
                "renium": {"command": command, "args": ["mcp"]},
            },
        })
    );
    let codex_after = fs::read_to_string(&codex_path).unwrap();
    assert!(codex_after.starts_with(codex), "{codex_after}");
    let table: toml::Table = toml::from_str(&codex_after).unwrap();
    let entry = &table["mcp_servers"]["renium"];
    assert_eq!(entry["command"].as_str(), Some(command.as_str()));
    assert_eq!(entry["args"], toml::Value::Array(vec!["mcp".into()]));
    assert_eq!(table["model"].as_str(), Some("gpt-5"));
    assert_eq!(
        fs::read_to_string(home.0.join(".claude.json.renium.bak")).unwrap(),
        claude
    );
    assert_eq!(
        fs::read_to_string(home.0.join(".codex").join("config.toml.renium.bak")).unwrap(),
        codex
    );
    assert!(!home.0.join(".cursor").exists());

    let again = register("--install");
    assert_eq!(again["changed"], json!([]), "{again}");
    assert_eq!(
        again["present"],
        json!([claude_path, codex_path]),
        "{again}"
    );
    assert_eq!(fs::read_to_string(&codex_path).unwrap(), codex_after);

    let removed = register("--uninstall");
    assert_eq!(
        removed["changed"],
        json!([claude_path, codex_path]),
        "{removed}"
    );
    assert_eq!(fs::read_to_string(&claude_path).unwrap(), claude);
    assert_eq!(fs::read_to_string(&codex_path).unwrap(), codex);

    let moved = ["c", "x", "g"].map(|name| home.0.join("moved").join(name));
    fs::create_dir_all(moved[2].join("opencode")).unwrap();
    moved[..2].iter().for_each(|m| fs::create_dir(m).unwrap());
    let variables = ["CLAUDE_CONFIG_DIR", "CODEX_HOME", "XDG_CONFIG_HOME"];
    let output = home
        .command(&["--output-mode", "json", "mcp", "--install"])
        .envs(variables.iter().zip(&moved))
        .output()
        .unwrap();
    let installed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        installed["changed"],
        json!([
            moved[0].join(".claude.json"),
            moved[1].join("config.toml"),
            moved[2].join("opencode").join("opencode.json"),
        ]),
        "{installed}"
    );
}

/// A publish that only says what it would do, held like any other.
fn dry_publish(scratch: &Scratch) -> Value {
    fs::write(scratch.0.join("a.rbxlx"), "<roblox version=\"4\"></roblox>").unwrap();
    let words = "publish --open-cloud --file a.rbxlx --universe 1 --place-id 2 --dry-run";
    json!(words.split(' ').collect::<Vec<_>>())
}

fn texts(result: &Value) -> Vec<&str> {
    let content = result["content"].as_array().unwrap().iter();
    content.map(|item| item["text"].as_str().unwrap()).collect()
}

fn batch_token(result: &Value) -> String {
    let last = *texts(result).last().unwrap();
    let (_, token) = last.split_once("\"resume\":\"").expect(last);
    token.split('"').next().unwrap().to_string()
}

#[test]
fn a_stopped_batch_goes_on_with_only_the_corrected_step() {
    for (index, failing) in ["ck - <<'EOF'\nlocal = 1\nEOF", "ck missing.luau"]
        .into_iter()
        .enumerate()
    {
        let scratch = Scratch::new(&format!("stopped-{index}"));
        let publish = dry_publish(&scratch);
        let publish = publish.as_array().unwrap().iter().filter_map(Value::as_str);
        let publish = publish.collect::<Vec<_>>().join(" ");
        let check = "ck <<EOF\nreturn 1\nEOF";
        let mut server = Server::start(&scratch);
        let result = server.call(json!({
            "run": format!("{check}\n{failing}\n{publish}\ninit\nps --help\n{check}"),
        }));
        assert_eq!(result["isError"], true, "{result}");
        let shown = texts(&result);
        assert_eq!(shown.len(), 6, "{result}");
        assert!(scratch.0.join("RENIUM.md").exists(), "{result}");
        assert!(shown[3].contains("Usage:"), "{result}");
        assert!(shown[4].contains("\"checked\":1"), "{result}");
        assert!(
            shown[5].starts_with("step 2 failed; skipped step 3. "),
            "{result}"
        );

        let run = format!("{check}\n{publish}");
        let resume = json!({"resume": batch_token(&result), "run": run});
        let resumed = server.call(resume.clone());
        assert_eq!(resumed["isError"], false, "{resumed}");
        let shown = texts(&resumed);
        assert_eq!(shown.len(), 2, "{resumed}");
        assert!(shown[0].contains("\"checked\":1"), "{resumed}");
        assert!(shown[1].contains("dryRun"), "{resumed}");
        let again = server.request("tools/call", json!({"name": "rbx", "arguments": resume}));
        assert_eq!(again["error"]["code"], -32602, "{again}");
    }

    let scratch = Scratch::new("stopped-edit");
    let script = scratch.0.join("src/ReplicatedStorage/Prices.luau");
    fs::create_dir_all(script.parent().unwrap()).unwrap();
    fs::write(
        scratch.0.join("renium.project.jsonc"),
        "{\"schemaVersion\": 1}",
    )
    .unwrap();
    fs::write(&script, "return 1\n").unwrap();
    let mut server = Server::start(&scratch);
    let result = server.call(json!({"steps": [
        ["sr", "Prices"],
        ["se", "Prices", "--no-push", "return 7", "return 2"],
        ["sr", "Prices"],
    ]}));
    let shown = texts(&result);
    assert!(shown[0].starts_with("step 1: "), "{result}");
    assert!(
        shown[3].starts_with("step 2 failed; step 3 read the files without that edit. "),
        "{result}"
    );
    let edit = json!(["se", "Prices", "--no-push", "return 1", "return 2"]);
    let resumed = server.call(json!({"resume": batch_token(&result), "steps": [edit]}));
    let shown = texts(&resumed);
    assert_eq!(shown.len(), 2, "{resumed}");
    assert!(
        shown[1].starts_with("step 3: ") && shown[1].contains("return 2"),
        "{resumed}"
    );
}

#[test]
fn a_step_that_cannot_run_stops_only_the_steps_that_wait_for_it() {
    let scratch = Scratch::new("refused");
    let publish = dry_publish(&scratch);
    let mut server = Server::start(&scratch);
    let refused = [
        (json!(["pl", "--bogus"]), "--bogus"),
        (json!(["no-such-command"]), "Unknown command"),
        (json!(["l", "return ("]), "Invalid Luau syntax"),
        (json!(["l", "-a", "{key", "return ..."]), "not valid JSON"),
        (
            json!({"args": ["lc", "-"], "stdin": "return function() return ... end"}),
            "Invalid Luau syntax",
        ),
        (json!(["wait", "--server", "game.Ready and"]), "condition"),
        (json!(["play", "-s", "--until", "=="]), "condition"),
        (json!(["test", "--setup", "local = 1"]), "syntax"),
        (json!(["play", "-s", "-x"]), "--start or --stop"),
        (json!(["inp", "click"]), "needs a GUI path"),
        (
            json!(["inp", "click", "Hud.Shop", "--result", "return ("]),
            "result expression",
        ),
        (
            json!({"args": ["se", "src/A.luau", "--new"], "stdin": "local = 1"}),
            "src/A.luau",
        ),
    ];
    let mut steps = vec![json!(["init"])];
    steps.extend(refused.iter().map(|(step, _)| step.clone()));
    steps.push(publish.clone());
    let result = server.call(json!({"steps": steps}));
    assert_eq!(result["isError"], true, "{result}");
    let shown = texts(&result);
    assert_eq!(shown.len(), refused.len() + 2, "{result}");
    for (index, (_, reason)) in refused.iter().enumerate() {
        let number = format!("step {}: ", index + 2);
        let shown = &shown[index + 1];
        assert!(
            shown.starts_with(&number) && shown.contains(reason),
            "{reason}: {result}"
        );
    }
    let held = format!("skipped step {}. ", refused.len() + 2);
    assert!(shown.last().unwrap().contains(&held), "{result}");
    assert!(scratch.0.join("RENIUM.md").exists(), "{result}");

    let result = server.call(json!({
        "steps": [["init", "--bogus"], publish, ["--version"]],
        "stdin": "return 1\n",
    }));
    assert!(texts(&result)[1].contains(VERSION), "{result}");
    let resumed = server.call(json!({"resume": batch_token(&result), "args": ["ck", "-"]}));
    assert_eq!(resumed["isError"], false, "{resumed}");
    let shown = texts(&resumed);
    assert_eq!(shown.len(), 2, "{resumed}");
    assert!(shown[0].contains("\"checked\":1"), "{resumed}");
    assert!(shown[1].contains("dryRun"), "{resumed}");
}

#[test]
fn calls_sent_together_run_in_order_for_one_place_and_beside_another() {
    let scratch = Scratch::new("together");
    fs::create_dir_all(scratch.0.join("other")).unwrap();
    let mut server = Server::start(&scratch);
    server.send_call(json!({"steps": [["wait", "5s"], ["init"]]}));
    server.send_call(json!({"args": ["pv"]}));
    server.send_call(json!({"args": ["--version"], "cwd": "other"}));
    for id in [3, 1, 2] {
        let answer = server.receive();
        assert_eq!(answer["id"], id, "{answer}");
        assert_eq!(answer["result"]["isError"], false, "{answer}");
    }
}

#[test]
fn a_push_sent_with_a_write_that_failed_is_kept_until_that_is_put_right() {
    for together in [true, false] {
        let scratch = Scratch::new(&format!("held-{together}"));
        let publish = dry_publish(&scratch);
        let mut server = Server::start(&scratch);
        let mut answers = |calls: &[Value]| {
            let first = server.id + 1;
            let answers = calls.iter().map(|call| {
                server.send_call(call.clone());
                (!together).then(|| server.receive())
            });
            let answers = answers.collect::<Vec<_>>().into_iter().zip(first..);
            let answers = answers.map(|(answer, id)| {
                let answer = answer.unwrap_or_else(|| server.receive());
                assert_eq!(answer["id"], id, "{answer}");
                answer["result"].clone()
            });
            answers.collect::<Vec<_>>()
        };
        let failing = json!(["bim", "ServerStorage", "--model", "none.rbxl"]);
        let answered = answers(&[
            json!({"steps": [["wait", "1s"], failing]}),
            json!({"args": publish}),
            json!({"args": ["init"]}),
            json!({"args": ["rf", "missing.mp4"]}),
        ]);
        let failed = answered.iter().map(|answer| answer["isError"].clone());
        assert!(failed.eq([true, true, false, true]), "{answered:?}");
        let held = texts(&answered[1]);
        let cause =
            "in an earlier call `bim ServerStorage --model none.rbxl` failed; skipped step 1. ";
        assert!(
            held.len() == 1 && held[0].starts_with(cause),
            "{answered:?}"
        );
        let resumed = answers(&[json!({"resume": batch_token(&answered[1])})]);
        assert!(texts(&resumed[0])[0].contains("dryRun"), "{resumed:?}");

        std::thread::sleep(Duration::from_secs(1));
        let answered = answers(&[
            json!({"args": ["ck", "none.luau"]}),
            json!({"steps": []}),
            json!({"args": publish}),
            json!({"steps": [["rf", "missing.mp4"], publish]}),
        ]);
        assert_eq!(answered[0]["isError"], true, "{answered:?}");
        assert_eq!(answered[2]["isError"], false, "{answered:?}");
        assert!(texts(&answered[3])[1].contains("dryRun"), "{answered:?}");
    }
}

#[test]
fn a_cancelled_call_holds_the_pushes_sent_with_it() {
    let scratch = Scratch::new("cancelled");
    let publish = dry_publish(&scratch);
    let mut server = Server::start(&scratch);
    server.send_call(json!({"steps": [["wait", "60s"], ["init"]]}));
    server.send_call(json!({"args": publish}));
    server.send_call(json!({"args": ["--version"]}));
    server.send(json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": {"requestId": 1},
    }));
    for (id, held) in [(2, true), (3, false)] {
        let answer = server.receive();
        assert_eq!(answer["id"], id, "{answer}");
        assert_eq!(answer["result"]["isError"], held, "{answer}");
    }
    assert!(!scratch.0.join("RENIUM.md").exists());
}

#[test]
fn edits_of_one_script_from_several_processes_all_land() {
    let scratch = Scratch::new("edits");
    let script = scratch.0.join("src/ReplicatedStorage/Prices.luau");
    fs::create_dir_all(script.parent().unwrap()).unwrap();
    fs::write(
        scratch.0.join("renium.project.jsonc"),
        "{\"schemaVersion\": 1}",
    )
    .unwrap();
    let source = |changed: &str| {
        let lines = (10..26).map(|n| format!("local price{n} = {n}{changed}\n"));
        lines.collect::<String>() + "return price10\n"
    };
    fs::write(&script, source("")).unwrap();
    let edits = (10..26).map(|n| {
        let old = format!("price{n} = {n}");
        let args = ["se", "--no-push", "Prices", &old, &format!("{old} * 2")];
        let mut edit = scratch.command(&args);
        edit.stdout(Stdio::null()).spawn().unwrap()
    });
    for mut edit in edits.collect::<Vec<_>>() {
        assert!(edit.wait().unwrap().success());
    }
    assert_eq!(fs::read_to_string(&script).unwrap(), source(" * 2"));
}

/// The notes of Codex are kept by something else here, so nobody writes them.
#[test]
#[cfg(target_os = "linux")]
fn setup_reaches_the_agents_before_studio_has_run() {
    let home = Scratch::new("setup");
    for folder in [".claude", ".codex", ".renium/bin"] {
        fs::create_dir_all(home.0.join(folder)).unwrap();
    }
    let link = |to: std::path::PathBuf, name: &str| {
        std::os::unix::fs::symlink(to, home.0.join(name)).unwrap();
    };
    link(renium(), ".renium/bin/rbx");
    link("/proc/version".into(), ".codex/AGENTS.md");
    let setup = |more: &[&str]| -> Value {
        let words = [&["--output-mode", "json", "setup"], more].concat();
        let ran = home.command(&words).output().unwrap();
        serde_json::from_slice(&ran.stdout).unwrap_or_else(|_| panic!("{ran:?}"))
    };
    let told = |said: &Value, key: &str| {
        let agents = said[key].as_array().unwrap().iter();
        let agents = agents.map(|agent| agent["present"] == true);
        agents.collect::<Vec<_>>()
    };
    let before = setup(&["--status"]);
    assert_eq!(before["installed"], false, "{before}");
    assert_eq!(told(&before, "agentHints"), [false, false], "{before}");
    assert_eq!(told(&before, "mcp"), [false, false], "{before}");
    let lines = || {
        let text = home.command(&["setup", "--status"]).output().unwrap();
        let text = String::from_utf8_lossy(&text.stdout).into_owned();
        let lines = text
            .lines()
            .filter(|line| line.contains("rbx setup` adds it") || line.contains(" in "));
        let lines = lines.map(|line| {
            (
                line.split(" /").next().unwrap().to_owned(),
                line.matches(", /").count() + 1,
            )
        });
        lines.collect::<Vec<_>>()
    };
    let line = |said: &str, files: usize| (said.to_owned(), files);
    assert_eq!(
        lines(),
        [
            line("Renium note missing from", 2),
            line("MCP server missing from", 2)
        ]
    );

    let done = setup(&[]);
    assert_eq!(done["ok"], true, "{done}");
    assert_eq!(done["installedTo"], Value::Null, "{done}");
    let notes = home.0.join(".claude/CLAUDE.md");
    assert_eq!(done["agentHintsWritten"], json!([notes]), "{done}");
    assert_eq!(told(&done, "agentHints"), [true, false], "{done}");
    let servers = [".claude.json", ".codex/config.toml"].map(|file| home.0.join(file));
    assert_eq!(done["mcpRegistered"], json!(servers), "{done}");
    assert_eq!(done["mcpFailed"], Value::Null, "{done}");
    let notes = fs::read_to_string(notes).unwrap();
    assert!(notes.contains(&format!("Renium {VERSION} is installed")));
    let after = setup(&["--status"]);
    assert_eq!(told(&after, "agentHints"), [true, false], "{after}");
    assert_eq!(told(&after, "mcp"), [true, true], "{after}");
    assert_eq!(
        lines(),
        [
            line("Renium note in", 1),
            line("Renium note missing from", 1),
            line("MCP server in", 2)
        ]
    );
    let again = home.command(&["setup"]).output().unwrap();
    let again = String::from_utf8_lossy(&again.stdout).into_owned();
    assert!(again.contains("; an agent got no Renium note: "), "{again}");

    let text = home.command(&["setup", "--status"]).output().unwrap();
    let text = String::from_utf8_lossy(&text.stdout).into_owned();
    for said in [
        "Studio has not run here yet",
        "missing from",
        ".codex/AGENTS.md",
    ] {
        assert!(text.contains(said), "{text}");
    }

    let broken = home.0.join(".codex/config.toml");
    fs::write(&broken, "[mcp_servers.renium\n").unwrap();
    let gone = setup(&["--uninstall"]);
    let notes = home.0.join(".claude/CLAUDE.md");
    assert_eq!(gone["removed"], Value::Null, "{gone}");
    assert_eq!(gone["agentHintsRemoved"], json!([notes]), "{gone}");
    assert_eq!(gone["mcpRemoved"], json!([home.0.join(".claude.json")]));
    assert_eq!(gone["mcpFailed"][0]["path"], json!(broken), "{gone}");
    assert!(!notes.exists());
}

#[test]
fn an_agent_connects_whatever_is_wrong_in_the_settings() {
    for (broken, named) in [
        ("renium.project.jsonc", "renium.project.jsonc"),
        (".renium/config.json", "config.json"),
    ] {
        let scratch = Scratch::new("broken");
        fs::create_dir(scratch.0.join(".renium")).unwrap();
        fs::write(
            scratch.0.join("renium.project.jsonc"),
            "{\"schemaVersion\": 1}",
        )
        .unwrap();
        fs::write(scratch.0.join(broken), "{ \"schemaVersion\": ").unwrap();
        let mut server = Server::start(&scratch);
        let params = json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}});
        let first = server.request("initialize", params);
        assert_eq!(first["result"]["serverInfo"]["version"], VERSION, "{first}");
        let tools = server.request("tools/list", json!({}));
        assert_eq!(tools["result"]["tools"][0]["name"], "rbx", "{tools}");
        let answer = server.call(json!({"args": ["tr", "Workspace"]}));
        assert_eq!(answer["isError"], true, "{answer}");
        assert!(texts(&answer)[0].contains(named), "{broken}: {answer}");
    }
}

#[test]
fn a_key_or_place_that_does_not_exist_is_named() {
    let scratch = Scratch::new("named");
    fs::write(
        scratch.0.join("renium.project.jsonc"),
        "{\"schemaVersion\": 1}",
    )
    .unwrap();
    fs::write(
        scratch.0.join("Shop.rbxlx"),
        "<roblox version=\"4\"></roblox>",
    )
    .unwrap();
    fs::write(scratch.0.join("Exported.rbxl"), "").unwrap();
    fs::create_dir(scratch.0.join(".renium")).unwrap();
    fs::write(
        scratch.0.join(".renium/studio-target.json"),
        json!({"file": scratch.0.join("Shop.rbxlx")}).to_string(),
    )
    .unwrap();
    let mut server = Server::start(&scratch);
    for (arguments, named) in [
        (json!({"keep": "a x=1", "args": ["wait", "1ms"]}), "{x}"),
        (json!({"args": ["ck", "-"], "input": "x"}), "`input`"),
    ] {
        let wrong = server.request("tools/call", json!({"name": "rbx", "arguments": arguments}));
        assert_eq!(wrong["error"]["code"], -32602, "{wrong}");
        let said = wrong["error"]["message"].as_str().unwrap();
        assert!(said.contains(named), "{wrong}");
    }
    for (place, wrong) in [
        (json!("shop"), false),
        (json!(42), false),
        (json!("Nowhere"), true),
    ] {
        let answer = server.call(json!({"args": ["pv"], "place": place}));
        assert_eq!(answer["isError"], wrong, "{answer}");
        let named = texts(&answer)[0]
            .contains("--alias Nowhere` adds it, with 0 as the id of one that is not published. This project's place is Shop.rbxlx");
        assert_eq!(named, wrong, "{answer}");
    }
}

#[test]
fn a_kept_check_runs_by_name_and_tells_only_what_changed() {
    let scratch = Scratch::new("checks");
    let coins = |value: u32| {
        let place = format!(
            r#"<roblox version="4"><Item class="ReplicatedStorage" referent="A"><Properties><string name="Name">ReplicatedStorage</string></Properties><Item class="IntValue" referent="B"><Properties><string name="Name">Coins</string><int64 name="Value">{value}</int64></Properties></Item></Item></roblox>"#
        );
        fs::write(scratch.0.join("Shop.rbxlx"), place).unwrap();
    };
    let kept = |name: &str| {
        let path = scratch.0.join(format!("RENIUM/checks/{name}.txt"));
        fs::read_to_string(path).unwrap_or_default()
    };
    let text = |result: &Value| texts(result).join("\n");
    coins(40);
    let mut server = Server::start(&scratch);

    let result = server.call(json!({
        "keep": "Coins item=Coins: the shop starts with 40",
        "steps": [
            ["init"],
            ["--version"],
            ["q", "Shop.rbxlx", "-n", "{item}", "--props", "Value"],
            ["wait", "1ms"],
        ],
    }));
    let said = text(&result);
    assert_eq!(result["isError"], false, "{said}");
    assert!(
        said.contains("coins: kept (2 steps). Next time: ps, then do coins"),
        "{said}"
    );
    assert!(said.contains("\nLeft out: steps 1, 2\n"), "{said}");
    let file = kept("coins");
    assert!(
        file.contains(
            "\n> q Shop.rbxlx -n {item} --props Value\n| ReplicatedStorage.Coins IntValue Value=40"
        ),
        "{file}"
    );
    let map = fs::read_to_string(scratch.0.join("RENIUM/map.md")).unwrap();
    assert!(
        map.contains("- `rbx do coins item=Coins`: the shop starts with 40\n"),
        "{map}"
    );

    let same = server.call(json!({"steps": [["do", "coins"]]}));
    let said = text(&same);
    assert_eq!(same["isError"], false, "{said}");
    assert!(
        said.starts_with("coins: same as before (2 steps, ") && said.len() < 50,
        "{said}"
    );
    let unkept = server.call(json!({"keep": "none", "steps": [["init"], ["--version"]]}));
    let said = text(&unkept);
    assert_eq!(unkept["isError"], false, "{said}");
    assert!(said.contains("none is not kept: "), "{said}");
    assert_eq!(kept("coins"), file);

    coins(0);
    let changed = server.call(json!({"steps": [["do", "coins"]]}));
    let said = text(&changed);
    assert_eq!(changed["isError"], true, "{said}");
    assert!(
        said.contains("1 changed")
            && said.contains(" 40 -> 0\n")
            && said.contains("Changed since it last passed 0 min ago: no script"),
        "{said}"
    );
    let shell = scratch.command(&["do", "coins"]).output().unwrap();
    let said = String::from_utf8_lossy(&shell.stdout).into_owned();
    assert!(
        !shell.status.success() && said.contains(" 40 -> 0\n"),
        "{said}"
    );
    assert_eq!(kept("coins"), file);
    let accepted = server.call(json!({"args": ["do", "coins", "--accept"]}));
    assert_eq!(accepted["isError"], false, "{}", text(&accepted));
    let shell = scratch.command(&["do", "coins"]).output().unwrap();
    let said = String::from_utf8_lossy(&shell.stdout).into_owned();
    assert!(
        shell.status.success() && said.contains("same as before"),
        "{said}"
    );

    let other = server.call(json!({"args": ["do", "coins", "item=Nobody"]}));
    let said = text(&other);
    assert_eq!(other["isError"], false, "{said}");
    assert!(
        !said.contains("as before") && !said.contains("Coins"),
        "{said}"
    );
    for (step, reason) in [
        (json!(["do", "coin"]), "`rbx do coins item=Coins`: the shop"),
        (
            json!(["do", "coins", "price=1"]),
            "coins takes item, not price",
        ),
    ] {
        let wrong = server.call(json!({"steps": [["--version"], step]}));
        let said = text(&wrong);
        assert_eq!(wrong["isError"], true, "{said}");
        assert!(
            said.contains(reason) && said.contains(VERSION) && said.contains("step 2 failed"),
            "{said}"
        );
    }

    let mut keeping = scratch.command(&["do", "--keep", "typed: from a shell"]);
    let mut keeping = keeping
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = keeping.stdin.take().unwrap();
    input
        .write_all(b"rbx q Shop.rbxlx -n 'Coins'\nwait 1ms\n")
        .unwrap();
    drop(input);
    assert!(keeping.wait().unwrap().success());
    assert!(
        kept("typed").contains("> q Shop.rbxlx -n Coins\n"),
        "{}",
        kept("typed")
    );
}

#[test]
fn a_batch_is_kept_whole_after_one_step_was_corrected() {
    let scratch = Scratch::new("kept-whole");
    let mut server = Server::start(&scratch);
    server.call(json!({"steps": [["init"], ["wait", "1ms"]]}));
    let stopped = server.call(json!({
        "keep": "waits",
        "steps": [["wait", "1ms"], ["rf", "missing.mp4"], ["wait", "3ms"]],
    }));
    assert_eq!(stopped["isError"], true, "{stopped}");
    let resume = json!({"resume": batch_token(&stopped), "steps": [["wait", "2ms"]]});
    let resumed = server.call(resume);
    assert_eq!(resumed["isError"], false, "{resumed}");
    let file = fs::read_to_string(scratch.0.join("RENIUM/checks/waits.txt")).unwrap();
    let steps = file.lines().filter(|line| line.starts_with('>'));
    assert_eq!(
        steps.collect::<Vec<_>>(),
        ["> wait 1ms", "> wait 2ms", "> wait 3ms"]
    );
}
