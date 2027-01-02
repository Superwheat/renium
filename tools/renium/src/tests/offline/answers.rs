//! What a command prints of what the daemon answered it.

use std::collections::VecDeque;
use std::sync::Mutex;

use super::requests::words;
use super::*;
use crate::system::LockRecover as _;
use crate::tests::support::{TEST_FOLDER_ENV, said_alone};

/// The answers the running command is to get, and what it asked that none of
/// them is for.
static ANSWERS: Mutex<(VecDeque<String>, Vec<String>)> = Mutex::new((VecDeque::new(), Vec::new()));

fn answer(operation: u16, parameters: &Value) -> Value {
    let name = crate::automation::opcode_by_id(operation).unwrap().name;
    let (answers, unmet) = &mut *ANSWERS.lock_recover();
    // Some commands ask two things at once.
    let given = answers.iter().position(|given| {
        let asked = given.split_once(' ').unwrap().0;
        let (asked, with) = asked.split_once('?').unwrap_or((asked, "{}"));
        let with: Map<String, Value> = serde_json::from_str(with).unwrap();
        asked == name && with.iter().all(|(key, value)| parameters[key] == *value)
    });
    let Some(given) = given.and_then(|at| answers.remove(at)) else {
        unmet.push(format!("asked {name} {parameters}"));
        return json!({ "daemonRefuses": "nothing stands here for this request" });
    };
    let told = given.split_once(' ').unwrap().1;
    match told.strip_prefix("! ") {
        Some(reason) => json!({ "daemonRefuses": reason }),
        None => serde_json::from_str(told).unwrap_or_else(|error| panic!("{error}: {told}")),
    }
}

/// `answers.txt` holds command lines (`$`), below each the daemon's answers to
/// its requests (`<`, with `!` what it refuses with) as a Studio gave them, and
/// then what the program prints, with `2` before what goes to stderr. What a
/// request has to hold stands after a `?`. After a wanted change the block goes
/// in as shown.
#[test]
fn answers_print_as_told() {
    const MARK: &str = "@@";
    let blocks = include_str!("answers.txt").split("\n$ ");
    let blocks = blocks.map(|block| {
        let mut lines = block.trim_start_matches("$ ").lines();
        let command = lines.next().unwrap();
        let (answers, printed) = lines.partition::<Vec<_>, _>(|line| line.starts_with("< "));
        (command, answers, printed)
    });
    let name = "tests::offline::answers::answers_print_as_told";
    let fx = Fixture::new("answers");
    let talks = r#"print("server ready") warn("slow save") for i=1,3 do print("again") end"#;
    let talks = format!("{talks} task.spawn(function() error(\"no coins\") end)");
    fs::create_dir_all(fx.path("src/ServerScriptService")).unwrap();
    fs::write(fx.path("src/ServerScriptService/Talks.server.luau"), talks).unwrap();
    let home = fx.path("home");
    let user = ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"].map(|it| (it, home.as_str()));
    let daemon = [("RENIUM_DAEMON_NAME", "answers")];
    let Some((said, beside)) = said_alone(name, &fx.root, &[&user[..], &daemon].concat()) else {
        let root = std::env::var(TEST_FOLDER_ENV).unwrap().replace('\\', "/");
        let _ = crate::daemon::TEST_DAEMON_OF_ALL.set(answer);
        let mut session = crate::WorkerSession::new();
        // The first command of a project adds the guides and says so.
        let first = ["tr", "Workspace"].map(str::to_owned);
        crate::run_worker_step(&first, Path::new(&root), None, false, &mut session);
        for (command, answers, _) in blocks {
            println!("\n{MARK}");
            eprintln!("\n{MARK}");
            let answers = answers.iter().map(|line| line[2..].replace("ROOT", &root));
            ANSWERS.lock_recover().0.extend(answers);
            let args = words(command).into_iter();
            let args = args.map(|word| word.replace("ROOT", &root).replace("\\n", "\n"));
            let args = args.collect::<Vec<_>>();
            crate::run_worker_step(&args, Path::new(&root), None, false, &mut session);
            let (left, unmet) = std::mem::take(&mut *ANSWERS.lock_recover());
            let left = left.iter().map(|one| format!("never asked: {one}"));
            unmet
                .into_iter()
                .chain(left)
                .for_each(|it| eprintln!("{it}"));
        }
        println!("\n{MARK}");
        eprintln!("\n{MARK}");
        return;
    };
    let told = |said: &str| {
        let said = said.replace("\r\n", "\n");
        let said = normalize_text(&said, &fx.root).replace("<root>", "ROOT");
        let mark = format!("\n{MARK}\n");
        let told = said.split(&mark).skip(1).map(str::to_owned);
        told.collect::<Vec<_>>()
    };
    let (said, beside) = (told(&said), told(&beside));
    let mut wrong = Vec::new();
    for (at, (command, answers, printed)) in blocks.enumerate() {
        let said = said[at].lines().map(|line| format!("  {line}"));
        let beside = beside[at].lines().map(|line| format!("2 {line}"));
        let now = said.chain(beside).collect::<Vec<_>>();
        if now != printed {
            wrong.push(format!("$ {command}"));
            wrong.extend(answers.into_iter().map(str::to_owned));
            wrong.extend(now);
        }
    }
    assert!(
        wrong.is_empty(),
        "these print something else now:\n{}\n(end)",
        wrong.join("\n")
    );
}

/// `status` and `doctor` name a newer release once a look has found one.
#[test]
fn a_newer_release_stands_in_status_and_doctor() {
    let name = "tests::offline::answers::a_newer_release_stands_in_status_and_doctor";
    if !crate::tests::support::runs_for_a_new_user(name) {
        return;
    }
    let _ = crate::daemon::TEST_DAEMON_OF_ALL.set(|_, _| json!({ "clients": [] }));
    let fx = Fixture::new("newer-release");
    std::env::set_current_dir(&fx.root).unwrap();
    fs::write(fx.path("renium.project.jsonc"), r#"{"schemaVersion":1}"#).unwrap();
    let state = crate::app::update::lifecycle_state_dir().unwrap();
    fs::create_dir_all(&state).unwrap();
    for (version, told) in [("99.0.0", json!("99.0.0")), ("0.1.0", Value::Null)] {
        let found = json!({
            "schemaVersion": 2,
            "checkedAtUnixMs": crate::app::timing::current_millis() as u64,
            "latestVersion": version,
        });
        fs::write(state.join("update-check.json"), found.to_string()).unwrap();
        for command in ["status", "doctor"] {
            let answer = fx.json(&[command]).value;
            assert_eq!(answer["updateAvailable"], told, "{command}: {answer}");
        }
    }
}

/// A result past what is printed stays whole in a file, and the command that
/// stands in its place goes on where the print stops.
#[test]
fn what_is_cut_can_be_read_on() {
    let name = "tests::offline::answers::what_is_cut_can_be_read_on";
    if !crate::tests::support::runs_in_its_own_process(name) {
        return;
    }
    let fx = Fixture::new("read-on");
    std::env::set_current_dir(&fx.root).unwrap();
    fs::write(fx.path("renium.project.jsonc"), r#"{"schemaVersion":1}"#).unwrap();
    crate::daemon::TEST_DAEMON.set(Some(answer));
    let lines = (1..=2000).map(|at| format!("line {at}"));
    let whole = lines.collect::<Vec<_>>().join("\n");
    let told = json!({ "ok": true, "context": "edit", "output": [], "results": [whole] });
    ANSWERS.lock_recover().0.push_back(format!("luau {told}"));
    let cut = fx.text(&["l", "--edit", "return all"]).stdout;
    let (first, rest) = cut.split_once("\n... (").unwrap();
    let (told, last) = rest.split_once(")\n").unwrap();
    assert!(whole.starts_with(first) && whole.ends_with(last.trim_end()));
    assert!(cut.len() < 12_300, "{}", cut.len());
    let command = told.split('`').nth(1).unwrap();
    let args = words(command.strip_prefix("rbx ").unwrap());
    let args = args.iter().map(|word| word.trim_matches('"'));
    let args = args.collect::<Vec<_>>();
    let on = fx.text(&args).ok();
    let page = on["text"].as_str().unwrap();
    assert!(whole[first.len()..].starts_with(page.trim_end()), "{page}");
    let found = ["l", "--read-output", args[2], "--grep", "line 1999"];
    assert_eq!(fx.text(&found).ok()["text"], "line 1999");
    fs::write(fx.path("luau-output-1.txt"), "not one of these").unwrap();
    let other = fx.text(&["l", "--read-output", "luau-output-1.txt"]).err();
    assert!(other.contains("with a cached result from this project"));
    crate::daemon::TEST_DAEMON.set(None);
}
