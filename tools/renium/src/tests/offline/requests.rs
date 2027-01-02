//! What each option of a command that works in Studio asks the daemon for.

use std::sync::Mutex;

use super::*;
use crate::system::LockRecover as _;
use crate::tests::web::{Asked, Web};

static ASKED: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());

/// The words of a command line; what stands in single quotes is one.
pub(super) fn words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    for (at, part) in line.split('\'').enumerate() {
        match at % 2 {
            0 => words.extend(part.split_whitespace().map(str::to_owned)),
            _ => words.push(part.to_owned()),
        }
    }
    words
}

/// A request in one line, without what is empty or differs from run to run.
fn shown(name: &str, parameters: &Value, fx: &Fixture) -> String {
    let mut parameters = parameters.clone();
    if let Some(fields) = parameters.as_object_mut() {
        fields.retain(|key, value| {
            !matches!(
                key.as_str(),
                "bridgePorts" | "bridgeWaitSeconds" | "stoppedBy" | "sentEdit"
            ) && (key != "outputPath" || value.to_string().contains("requests"))
                && !value.is_null()
                && *value != json!([])
                && *value != json!({})
        });
        // What is left of a limit varies by what came before it.
        for value in fields.values_mut().filter(|value| value.is_f64()) {
            *value = json!((value.as_f64().unwrap() * 100.0).round() / 100.0);
        }
        if let Some(code) = fields.get("code").and_then(Value::as_str) {
            let code = code.chars().take(80).collect::<String>();
            fields.insert("code".to_owned(), code.into());
        }
    }
    let line = normalize(parameters, &fx.root);
    format!("  {name} {line}")
}

/// What goes with a request to Roblox.
fn sent_along(asked: &Asked) -> Value {
    let mut sent = serde_json::Map::new();
    let kind = asked.header("content-type").unwrap_or_default();
    if kind == "application/json" {
        sent.insert("body".to_owned(), asked.json());
    } else if kind.starts_with("multipart/") {
        let parts = asked
            .parts()
            .into_iter()
            .map(|[name, file, kind, content]| {
                let content = if file.is_empty() { content } else { file };
                json!([name, kind, content])
            });
        sent.insert("form".to_owned(), parts.collect());
    } else if !asked.body.is_empty() {
        let body = std::str::from_utf8(&asked.body);
        let body = body.map_or_else(|_| format!("{} bytes", asked.body.len()), str::to_owned);
        sent.insert(kind.to_owned(), body.into());
    }
    for (name, value) in asked.own_headers() {
        sent.insert(name.to_owned(), value.into());
    }
    sent.into()
}

/// `requests.txt` holds command lines and below each what it asks Studio's
/// daemon or Roblox for. After a wanted change the block goes in as shown.
#[test]
fn options_reach_studio() {
    let name = "tests::offline::requests::options_reach_studio";
    if !crate::tests::support::runs_in_its_own_process(name) {
        return;
    }
    let fx = Fixture::new("requests");
    // Many commands take the project they stand in.
    std::env::set_current_dir(&fx.root).unwrap();
    fs::write(fx.path("icon.png"), b"\x89PNG\r\n\x1a\n").unwrap();
    fs::write(fx.path("renium.project.jsonc"), r#"{"schemaVersion":1}"#).unwrap();
    fs::write(
        fx.path("uploads.json"),
        r#"[{"source":"icon.png","name":"A","assetType":"Image","userId":1}]"#,
    )
    .unwrap();
    fs::create_dir(fx.path("add")).unwrap();
    fs::write(fx.path("add/Added.luau"), "return 1\n").unwrap();
    fs::write(fx.path("body.json"), r#"{"a":1}"#).unwrap();
    fs::write(fx.path("batch.json"), r#"{"requests":[{"method":"GET","path":"/cloud/v2/users/1"},{"method":"DELETE","path":"/y"}]}"#).unwrap();
    crate::daemon::TEST_DAEMON.set(Some(|operation, parameters| {
        let mut name = crate::automation::opcode_by_id(operation)
            .unwrap()
            .name
            .to_owned();
        if crate::daemon::TEST_APPROVED.get() {
            name += " (approved)";
        }
        ASKED.lock_recover().push((name, parameters.clone()));
        json!({ "ok": true })
    }));
    let _web = Web::saying(|asked| {
        let request = json!([asked.method, asked.address, sent_along(asked)]);
        ASKED.lock_recover().push(("web".to_owned(), request));
        let creator =
            json!({ "data": [{ "requestedUsername": "Roblox", "id": 1, "name": "Roblox" }] });
        let answer = if asked.address.ends_with("/usernames/users") {
            creator
        } else {
            json!({})
        };
        Some(answer.into())
    });
    // A process that runs and is no Studio.
    let own = std::process::id().to_string();
    let mut lines = include_str!("requests.txt").lines().peekable();
    let mut wrong = Vec::new();
    while let Some(line) = lines.next() {
        let mut expected = Vec::new();
        while let Some(below) = lines.next_if(|line| line.starts_with("  ")) {
            let heard = !cfg!(target_os = "macos");
            expected.push(below.replace("NOT_ON_A_MAC", &heard.to_string()));
        }
        let root = fx.path("");
        let args = words(line)
            .iter()
            .map(|word| {
                word.replace("ROOT", root.trim_end_matches(['/', '\\']))
                    .replace("SELF", &own)
            })
            .collect::<Vec<_>>();
        let args = args.iter().map(String::as_str).collect::<Vec<_>>();
        let told = fx.json(&args);
        let mut asked = Vec::new();
        for (name, parameters) in std::mem::take(&mut *ASKED.lock_recover()) {
            asked.push(shown(&name, &parameters, &fx));
        }
        if let Some(error) = told.error.filter(|_| asked.is_empty()) {
            let error = error.lines().next().unwrap_or_default();
            asked.push(format!("  ! {}", error.replace(&own, "SELF")));
        }
        // Some commands ask for two things at once.
        let sorted = |lines: &[String]| {
            let mut lines = lines.to_vec();
            lines.sort();
            lines
        };
        if sorted(&asked) != sorted(&expected) {
            wrong.push(format!("{line}\n{}", asked.join("\n")));
        }
    }
    crate::daemon::TEST_DAEMON.set(None);
    assert!(
        wrong.is_empty(),
        "these ask for something else now:\n{}\n(end)",
        wrong.join("\n")
    );
}
