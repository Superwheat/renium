//! What each option of a command that works in Studio asks the daemon for.

use std::cell::RefCell;

use super::*;

thread_local! {
    static ASKED: RefCell<Vec<(String, Value)>> = const { RefCell::new(Vec::new()) };
}

/// The words of a command line; what stands in single quotes is one.
fn words(line: &str) -> Vec<String> {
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
    let line = normalize_text(&parameters.to_string(), &fx.root);
    format!("  {name} {line}")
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
        ASKED.with_borrow_mut(|asked| asked.push((name, parameters.clone())));
        json!({ "ok": true })
    }));
    crate::cloud::transport::TEST_ROBLOX.set(Some(|method, address, parts| {
        let parts = parts.as_object().unwrap().iter();
        let parts = parts.filter(|(_, value)| !value.is_null() && **value != json!({}));
        let parts: serde_json::Map<_, _> = parts
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        let address = address.trim_end_matches('?');
        ASKED.with_borrow_mut(|asked| {
            asked.push(("roblox".to_owned(), json!([method, address, parts])))
        });
        Ok(json!({ "status": 200, "body": {} }))
    }));
    let mut lines = include_str!("requests.txt").lines().peekable();
    let mut wrong = Vec::new();
    while let Some(line) = lines.next() {
        let mut expected = Vec::new();
        while let Some(below) = lines.next_if(|line| line.starts_with("  ")) {
            expected.push(below.to_owned());
        }
        let root = fx.path("");
        let args = words(line)
            .iter()
            .map(|word| word.replace("ROOT", root.trim_end_matches(['/', '\\'])))
            .collect::<Vec<_>>();
        let args = args.iter().map(String::as_str).collect::<Vec<_>>();
        let told = fx.json(&args);
        let mut asked = Vec::new();
        for (name, parameters) in ASKED.take() {
            asked.push(shown(&name, &parameters, &fx));
        }
        if let Some(error) = told.error.filter(|_| asked.is_empty()) {
            asked.push(format!("  ! {}", error.lines().next().unwrap_or_default()));
        }
        if asked != expected {
            wrong.push(format!("{line}\n{}", asked.join("\n")));
        }
    }
    crate::daemon::TEST_DAEMON.set(None);
    crate::cloud::transport::TEST_ROBLOX.set(None);
    assert!(
        wrong.is_empty(),
        "these ask for something else now:\n{}\n(end)",
        wrong.join("\n")
    );
}
