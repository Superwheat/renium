use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

const RENIUM: &str = env!("CARGO_BIN_EXE_renium");
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A scratch folder that is also the home of every process started in it,
/// so the agent configs of the real home are never touched, the user's
/// Renium settings are not read, and no Studio audio helper starts.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("renium-mcp-{tag}-{}-{stamp}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(RENIUM);
        command
            .args(args)
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("LOCALAPPDATA", &self.0)
            .env("APPDATA", &self.0)
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CONFIG_HOME")
            .env("RENIUM_NO_AUDIO_HELPERS", "1")
            .env_remove("RENIUM_AGENT_CLI");
        command
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Server {
    child: Child,
    input: ChildStdin,
    lines: mpsc::Receiver<String>,
    id: u64,
}

impl Server {
    fn start(scratch: &Scratch) -> Self {
        let mut child = scratch
            .command(&["mcp"])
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
    let steps = &tools[0]["inputSchema"]["properties"]["steps"]["items"]["anyOf"];
    assert_eq!(steps[0]["type"], "array");
    assert_eq!(steps[1]["properties"]["stdin"]["type"], "string");
    assert_eq!(steps[1]["required"], json!(["args"]));
    assert_eq!(
        server.call(json!({"args": ["--version"]})),
        json!({"content": [{"type": "text", "text": format!("renium {VERSION}")}], "isError": false})
    );
    assert_eq!(
        server.request("resources/list", json!({}))["error"]["code"],
        -32601
    );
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
    let check_b = server.call(json!({"cwd": "proj_b", "args": ["ck", "b.luau"]}));
    assert_eq!(check_b["isError"], false, "{check_b}");
    let missing_a_in_b = server.call(json!({"cwd": "proj_b", "args": ["ck", "a.luau"]}));
    assert_eq!(missing_a_in_b["isError"], true, "{missing_a_in_b}");
}

/// Whether something accepts connections on this local port.
#[cfg(windows)]
fn listening(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(500),
    )
    .is_ok()
}

#[cfg(windows)]
fn wait_until(what: &str, mut holds: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !holds() {
        assert!(std::time::Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// `docs --serve` never ends by itself and is reachable on its port for as
/// long as it runs.
#[cfg(windows)]
#[test]
fn a_running_command_ends_when_the_server_is_killed() {
    let scratch = Scratch::new("killed");
    // A fresh update check on record keeps the command from starting one.
    let checked = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    fs::create_dir_all(scratch.0.join("Renium")).unwrap();
    fs::write(
        scratch.0.join("Renium").join("update-check.json"),
        json!({"schemaVersion": 2, "checkedAtUnixMs": checked, "error": "not checked in tests"})
            .to_string(),
    )
    .unwrap();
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
        fs::canonicalize(RENIUM).unwrap()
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
}

fn texts(result: &Value) -> Vec<&str> {
    let content = result["content"].as_array().unwrap().iter();
    content.map(|item| item["text"].as_str().unwrap()).collect()
}

fn batch_token(result: &Value) -> String {
    let last = *texts(result).last().unwrap();
    let (_, token) = last.split_once("{\"resume\":\"").expect(last);
    token.split('"').next().unwrap().to_string()
}

#[test]
fn a_stopped_batch_goes_on_with_only_the_corrected_step() {
    for (index, failing) in [
        json!({"args": ["ck", "-"], "stdin": "local = 1\n"}),
        json!(["rf", "missing.mp4"]),
    ]
    .into_iter()
    .enumerate()
    {
        let scratch = Scratch::new(&format!("stopped-{index}"));
        let guide = scratch.0.join("RENIUM.md");
        let mut server = Server::start(&scratch);
        let result = server.call(json!({
            "steps": [["ck", "-"], failing, ["init"], ["ps", "--help"], ["ck", "-"]],
            "stdin": "return 1\n",
        }));
        assert_eq!(result["isError"], true, "{result}");
        let shown = texts(&result);
        assert_eq!(shown.len(), 5, "{result}");
        assert!(shown[2].contains("Usage:"), "{result}");
        assert!(shown[3].contains("\"checked\":1"), "{result}");
        assert!(
            shown[4].starts_with("step 2 failed; skipped step 3. "),
            "{result}"
        );
        assert!(!guide.exists());

        let resume = json!({"resume": batch_token(&result), "steps": [["ck", "-"]]});
        let resumed = server.call(resume.clone());
        assert_eq!(resumed["isError"], false, "{resumed}");
        let shown = texts(&resumed);
        assert_eq!(shown.len(), 2, "{resumed}");
        assert!(shown[0].contains("\"checked\":1"), "{resumed}");
        assert!(guide.exists());
        let again = server.request("tools/call", json!({"name": "rbx", "arguments": resume}));
        assert_eq!(again["error"]["code"], -32602, "{again}");
    }
}

#[test]
fn a_step_that_cannot_run_stops_only_the_steps_that_wait_for_it() {
    let scratch = Scratch::new("refused");
    let guide = scratch.0.join("RENIUM.md");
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
        (json!(["inp", "click"]), "needs a value"),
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
    steps.push(json!(["init"]));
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
    assert!(guide.exists(), "{result}");
    fs::remove_file(&guide).unwrap();

    std::thread::sleep(Duration::from_secs(1));
    let result = server.call(json!({
        "steps": [["ck", "--bogus"], ["init"]],
    }));
    assert_eq!(result["isError"], true, "{result}");
    assert!(guide.exists(), "{result}");
    fs::remove_file(&guide).unwrap();

    std::thread::sleep(Duration::from_secs(1));
    let result = server.call(json!({
        "steps": [["init", "--bogus"], ["init"], ["--version"]],
        "stdin": "return 1\n",
    }));
    assert!(!guide.exists(), "{result}");
    assert!(texts(&result)[1].contains(VERSION), "{result}");
    let resumed = server.call(json!({"resume": batch_token(&result), "args": ["ck", "-"]}));
    assert_eq!(resumed["isError"], false, "{resumed}");
    let shown = texts(&resumed);
    assert_eq!(shown.len(), 2, "{resumed}");
    assert!(shown[0].contains("\"checked\":1"), "{resumed}");
    assert!(guide.exists());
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
fn a_call_written_before_the_one_ahead_failed_is_kept_until_that_is_put_right() {
    for together in [true, false] {
        let scratch = Scratch::new(&format!("held-{together}"));
        let guide = scratch.0.join("RENIUM.md");
        let mut server = Server::start(&scratch);
        let calls = [
            json!({"steps": [["wait", "1s"], ["rf", "missing.mp4"]]}),
            json!({"args": ["init"]}),
            json!({"args": ["--version"]}),
        ];
        let answers = if together {
            for call in calls {
                server.send_call(call);
            }
            [1, 2, 3].map(|id| {
                let answer = server.receive();
                assert_eq!(answer["id"], id, "{answer}");
                answer["result"].clone()
            })
        } else {
            calls.map(|call| server.call(call))
        };
        assert_eq!(answers[0]["isError"], true, "{answers:?}");
        assert_eq!(answers[1]["isError"], true, "{answers:?}");
        let held = texts(&answers[1]);
        assert_eq!(held.len(), 1, "{answers:?}");
        assert!(
            held[0].starts_with("the call before this one failed; skipped step 1. "),
            "{answers:?}"
        );
        assert!(texts(&answers[2])[0].contains(VERSION), "{answers:?}");
        assert!(!guide.exists());

        let resumed = server.call(json!({"resume": batch_token(&answers[1])}));
        assert_eq!(resumed["isError"], false, "{resumed}");
        assert!(guide.exists());

        fs::remove_file(&guide).unwrap();
        let failed = server.call(json!({"args": ["rf", "missing.mp4"]}));
        assert_eq!(failed["isError"], true, "{failed}");
        std::thread::sleep(Duration::from_secs(1));
        let answered = server.call(json!({"args": ["init"]}));
        assert_eq!(answered["isError"], false, "{answered}");
        assert!(guide.exists());
    }
}

#[test]
fn a_cancelled_call_holds_the_calls_sent_with_it() {
    let scratch = Scratch::new("cancelled");
    let mut server = Server::start(&scratch);
    for args in [&["wait", "60s"][..], &["init"], &["--version"]] {
        server.send_call(json!({"args": args}));
    }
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
        said.contains(r#"coins: kept (2 steps). Next time: ["ps"],["do","coins"]"#),
        "{said}"
    );
    assert!(said.contains("\nLeft out: steps 1, 2\n"), "{said}");
    let file = kept("coins");
    assert!(
        file.contains("\n> q Shop.rbxlx -n {item} --props Value\n| {"),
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
    assert_eq!(kept("coins"), file);

    coins(0);
    let changed = server.call(json!({"steps": [["do", "coins"]]}));
    let said = text(&changed);
    assert_eq!(changed["isError"], true, "{said}");
    assert!(
        said.contains("1 changed") && said.contains(" 40 -> 0\n"),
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
        (json!(["do", "7"]), "number 7"),
    ] {
        let wrong = server.call(json!({"steps": [["--version"], step]}));
        let said = text(&wrong);
        assert_eq!(wrong["isError"], true, "{said}");
        assert!(
            said.contains(reason) && said.contains(VERSION) && said.contains("step 2 failed"),
            "{said}"
        );
    }
    let unused = server.request(
        "tools/call",
        json!({"name": "rbx", "arguments": {"keep": "a x=1", "args": ["wait", "1ms"]}}),
    );
    assert_eq!(unused["error"]["code"], -32602, "{unused}");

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

#[test]
fn steps_sent_again_are_offered_under_a_number_that_works_at_once() {
    let scratch = Scratch::new("offered");
    let mut server = Server::start(&scratch);
    let place = r#"<roblox version="4"><Item class="Folder" referent="A"><Properties><string name="Name">Coins</string></Properties></Item></roblox>"#;
    fs::write(scratch.0.join("Shop.rbxlx"), place).unwrap();
    let steps = json!([
        ["--version"],
        ["q", "Shop.rbxlx", "-n", "Coins", "-n", "a".repeat(100)],
        ["wait", "1ms"],
    ]);
    let first = server.call(json!({"steps": steps}));
    assert!(!first.to_string().contains("Next time"), "{first}");
    let again = server.call(json!({"steps": steps}));
    let shown = texts(&again);
    let offer = r#"Steps 2-3 ran before. Next time: ["do","1"]"#;
    assert!(shown.contains(&offer), "{again}");
    let repeated = server.call(json!({"args": ["do", "1"]}));
    assert_eq!(repeated["isError"], false, "{repeated}");
    let said = texts(&repeated);
    assert_eq!(said, [format!("{}\n{}", shown[1], shown[2])]);
}
