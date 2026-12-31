//! A Studio that is there when a command needs it: one that is starting is
//! waited for, the project's one known place is opened, and a command that
//! asks for its turn waits until the Play someone else runs has ended.
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{StudioReopenTarget, commands, op};
use crate::app::output::print_json_output;
use crate::daemon::{
    daemon_control_request, daemon_project_root, try_scoped_daemon_control_request,
};
use crate::studio::diagnosis;
use crate::studio::target::{place_filter, selects};

/// What `-w` waits for a connection when it is not given.
pub(crate) const DEFAULT_WAIT_SECONDS: f64 = 8.0;
/// How long a Studio that is starting may take to connect.
pub(crate) const STUDIO_CONNECT_WAIT: Duration = Duration::from_secs(120);
const TURN_POLL: Duration = Duration::from_millis(500);
/// The time between two looks at the running Studios.
pub(crate) const LOOK_EVERY: Duration = Duration::from_millis(400);
/// The time between the two looks that find a place closed.
const SECOND_LOOK: Duration = Duration::from_millis(50);
/// How long a command waits before it says what for.
const SILENT_WAIT: Duration = Duration::from_secs(1);
/// The parameter of a request that is all its command came for. A pull, a
/// push or a look at Studio beside work in the files leaves a closed Studio
/// closed.
pub(crate) const OPENS_STUDIO: &str = "opensStudio";

/// Says once what a command waits for, after its first second: to its
/// terminal, or from the daemon to the command it serves.
pub(crate) struct WaitNote {
    since: Instant,
    told: bool,
}

impl WaitNote {
    pub(crate) fn new() -> Self {
        Self {
            since: Instant::now(),
            told: false,
        }
    }

    pub(crate) fn tell(&mut self, what: impl FnOnce() -> String) {
        if self.told || self.since.elapsed() < SILENT_WAIT {
            return;
        }
        self.told = true;
        let what = what();
        if crate::daemon::request_takes_notices() {
            crate::daemon::emit_request_notice(&what);
        } else {
            eprintln!("{what}");
        }
    }
}

/// Whether a `-w` asks for more than the connection wait: a turn behind the
/// request or the Play another session has going.
pub(crate) fn waits_for_turn(wait_seconds: f64) -> bool {
    wait_seconds > DEFAULT_WAIT_SECONDS
}

/// Whether a `status` answer shows a Play, or a runtime one left.
pub(crate) fn play_runs(status: &Value) -> bool {
    matches!(status["playState"].as_str(), Some("running" | "starting"))
        || status["clients"].as_array().is_some_and(|clients| {
            clients.iter().any(|client| {
                matches!(client["role"].as_str(), Some("play-server" | "play-client"))
            })
        })
}

/// Waits until no Play runs in the project's Studio, for up to `seconds`.
pub(crate) fn wait_for_play_to_end(project: Option<&Path>, seconds: f64) -> Result<()> {
    let started = Instant::now();
    let mut note = WaitNote::new();
    loop {
        let status = daemon_control_request(
            op::STUDIO_STATUS,
            daemon_project_root(project),
            json!({ "bridgeWaitSeconds": 1.0 }),
            false,
        )?;
        if !play_runs(&status) {
            return Ok(());
        }
        if started.elapsed().as_secs_f64() >= seconds {
            bail!(
                "Studio is still in Play after a wait of {seconds:.0} s, so this did not run. `rbx play -x` ends that Play if it is yours"
            );
        }
        note.tell(|| format!("Waiting up to {seconds:.0} s for the running Play to end"));
        thread::sleep(TURN_POLL);
    }
}

/// Whether a request changes the Edit place directly, which a running Play
/// refuses.
pub(crate) fn edits_studio_directly(operation: u16, parameters: &Value) -> bool {
    matches!(operation, op::SET_PROPERTY | op::REMOVE) && parameters["editor"] == true
}

/// Whether a request has work in a Studio that was just opened, `opens` being
/// its `OPENS_STUDIO`. One that ends or reads what already runs, or names a
/// Play client or server, does not: a fresh Studio has neither.
fn starts_from_edit(operation: u16, parameters: &Value, opens: bool) -> bool {
    let play_only = ["server", "client", "leave"]
        .iter()
        .any(|key| parameters[*key] == true)
        || ["player", "addPlayers"]
            .iter()
            .any(|key| !parameters[*key].is_null());
    !play_only
        && (matches!(
            operation,
            op::LIVE_START
                | op::MULTI_EDIT
                | op::WAIT
                | op::PLAY_START
                | op::SHOT
                | op::PACKAGE_DESYNC
                | op::PACKAGE_UPDATE
                | op::ASSET_INSERT
                | op::GENERATE_MODEL
                | op::PLACE_SNAPSHOT
        ) || operation == op::STUDIO_TOOL && parameters["place"].is_object()
            || opens
            || operation == op::DEVICE
                && !matches!(parameters["action"].as_str(), Some("status" | "off"))
            || operation == op::PLAY_STOP && parameters["restart"] == true
            || edits_studio_directly(operation, parameters))
}

/// What a request that has no connected Studio can count on.
pub(crate) enum Presence {
    /// One is still starting and may be the project's.
    Starting,
    /// One runs that is not connected, so the project's place may be open.
    Unconnected,
    /// None can have the project's place open.
    Absent,
}

/// The time to the next look. One that is starting takes seconds, and while a
/// look runs nobody notices that it has connected.
pub(crate) fn look_after(found: &Presence) -> Duration {
    match found {
        Presence::Starting => Duration::from_secs(1),
        _ => LOOK_EVERY,
    }
}

/// How long a request that asked to wait `wait_seconds` may be held by a Studio
/// that is still starting. One that asks for less than the default does its
/// work without Studio, so it goes on.
pub(crate) fn starting_wait(found: &Presence, wait_seconds: f64) -> Duration {
    match found {
        Presence::Starting if wait_seconds >= DEFAULT_WAIT_SECONDS => STUDIO_CONNECT_WAIT,
        _ => Duration::ZERO,
    }
}

/// What `rbx ro` answers it would open for the project; null where it names
/// no place or `--place` asks for another.
pub(crate) fn known_place(project: Option<&Path>) -> Value {
    let place = commands::reopen_parameters(None, project, true)
        .and_then(|parameters| commands::reopen_check(project, parameters))
        .unwrap_or_default();
    let project = project.unwrap_or(Path::new("."));
    let asked = StudioReopenTarget::deserialize(&place["target"])
        .ok()
        .zip(place_filter());
    match asked {
        Some((target, selector)) if !selects(&selector, &target, project) => Value::Null,
        _ => place,
    }
}

/// Whether a request opens the project's one known place where no Studio has
/// it open, `place` being what `known_place` answered.
pub(crate) fn opens_place(operation: u16, parameters: &Value, opens: bool, place: &Value) -> bool {
    starts_from_edit(operation, parameters, opens)
        && !place["target"].is_null()
        && place["alreadyOpen"] != true
}

/// The diagnosis of a place that no Studio has open, found by two looks in a
/// row that start no daemon; none where a Studio may have it or may still turn
/// out to.
pub(crate) fn closed(project: Option<&Path>, place: &Value) -> Result<Option<Value>> {
    let mut found = Value::Null;
    for look in 0..2 {
        if look > 0 {
            thread::sleep(SECOND_LOOK);
        }
        let (presence, seen) = find_studio(project, place)?;
        if !matches!(presence, Presence::Absent) || seen["undecided"] == true {
            return Ok(None);
        }
        found = seen;
    }
    Ok(Some(found))
}

/// How long no Studio must have the project's place before that holds. One
/// that only just connected and does not tell its place may still turn out to
/// be the project's own.
pub(crate) fn sure_after(diagnosis: &Value) -> Duration {
    match diagnosis["undecided"] == true {
        true => Duration::from_secs(2),
        false => LOOK_EVERY,
    }
}

/// How the running Studios stand to the project's place, `place` being what
/// `known_place` answered, with the diagnosis that says so.
pub(crate) fn find_studio(project: Option<&Path>, place: &Value) -> Result<(Presence, Value)> {
    let root = daemon_project_root(project).unwrap_or(Path::new("."));
    // Whoever asks waits for a connection itself.
    let now = json!({ "waitSeconds": 0 });
    let studios = try_scoped_daemon_control_request(op::STUDIOS, root, now)?;
    let clients = studios
        .and_then(|studios| studios["clients"].as_array().cloned())
        .unwrap_or_default();
    let target = StudioReopenTarget::deserialize(&place["target"]).ok();
    let selector = place_filter().unwrap_or_default();
    let found = diagnosis::diagnose(&clients, target.as_ref(), root, &selector);
    let presence = if diagnosis::is_starting(&found) {
        Presence::Starting
    } else if diagnosis::may_still_connect(&found, &clients) {
        Presence::Unconnected
    } else {
        Presence::Absent
    };
    Ok((presence, found))
}

/// Whether a request closes Studio without a word to it, so that the process
/// is enough where it has not connected.
pub(crate) fn ends_studio(operation: u16, parameters: &Value) -> bool {
    operation == op::STUDIO_CLOSE && parameters["localAction"] == "terminate"
}

/// The one Studio on the project's place that has not connected.
pub(crate) fn unconnected_studio(diagnosis: &Value) -> Result<Option<u32>> {
    let pids = Vec::<u32>::deserialize(&diagnosis["unconnectedHere"]).unwrap_or_default();
    if pids.len() > 1 {
        bail!(
            "Studios {} have the project's place open and have not connected. `rbx sx --terminate --pid PID` closes one of them",
            pids.iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    Ok(pids.first().copied())
}

/// Ends the windows that a test of the project's place left open when its Edit
/// window went; fails with `error` where there are none.
pub(crate) fn end_tests_left(project: Option<&Path>, error: anyhow::Error) -> Result<()> {
    let (_, found) = find_studio(project, &known_place(project))?;
    let tests = Vec::<u32>::deserialize(&found["testsLeft"])?;
    if tests.is_empty() {
        return Err(error);
    }
    for pid in &tests {
        crate::studio::automation::end_studio(*pid)?;
    }
    print_json_output(&json!({ "closed": true, "tests": tests }), false)
}

/// Opens the project's one known place in the background, as `ro` does, and
/// waits until it is connected. `false` for a request that does not open it
/// (`opens_place`).
pub(crate) fn open_known_place(
    operation: u16,
    parameters: &Value,
    opens: bool,
    project: Option<&Path>,
    check: &Value,
    wait_seconds: f64,
) -> Result<bool> {
    if !opens_place(operation, parameters, opens, check) {
        return Ok(false);
    }
    let root = daemon_project_root(project);
    let parameters = commands::reopen_parameters(None, project, false)?;
    let begun = Instant::now();
    let mut opened = daemon_control_request(op::STUDIO_OPEN, root, parameters, true)?;
    commands::wait_for_launched_studio(project, &mut opened, wait_seconds)?;
    eprintln!(
        "No Studio had {} open: opened it in the background in {:.0} s",
        commands::target_name(&check["target"]),
        begun.elapsed().as_secs_f64()
    );
    // These two send what the place lost themselves, and say so.
    if !matches!(operation, op::PUSH | op::LIVE_START) {
        commands::send_lost_work(project, &mut opened);
    }
    if let Some(note) = opened["note"].as_str() {
        eprintln!("{note}");
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    thread_local! {
        static ASKED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        static PLAYS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        static TARGET: RefCell<Value> = const { RefCell::new(Value::Null) };
    }

    fn answer(operation: u16, parameters: &Value) -> Value {
        let name = match operation {
            op::STUDIO_OPEN if parameters["check"] == true => "check",
            op::STUDIO_OPEN => "open",
            _ => "status",
        };
        ASKED.with_borrow_mut(|asked| asked.push(name.to_string()));
        match name {
            "check" => json!({ "ok": true, "target": TARGET.with_borrow(Value::clone) }),
            "open" => json!({ "ok": true }),
            _ => {
                let left = PLAYS.get();
                PLAYS.set(left.saturating_sub(1));
                json!({ "playState": if left > 0 { "running" } else { "stopped" } })
            }
        }
    }

    #[test]
    fn a_command_opens_the_one_known_place_and_nothing_else() {
        crate::daemon::TEST_DAEMON.set(Some(answer));
        let open = |operation, parameters: Value, opens, target: Value| {
            ASKED.take();
            TARGET.set(target);
            let place = known_place(None);
            let opened =
                open_known_place(operation, &parameters, opens, None, &place, 8.0).unwrap();
            assert_eq!(opened, ASKED.take().contains(&"open".to_string()));
            opened
        };
        let place = json!({ "file": "Game.rbxl" });
        for (operation, parameters, opens, opened) in [
            (op::LUAU, json!({}), true, true),
            // A look or a push beside work in the files.
            (op::LUAU, json!({ "edit": true }), false, false),
            (op::PULL, json!({}), false, false),
            (op::PUSH, json!({}), false, false),
            // A restart begins with a stop.
            (op::PLAY_STOP, json!({ "restart": true }), false, true),
            (op::PLAY_STOP, json!({}), false, false),
            (op::DEVICE, json!({ "action": "set" }), false, true),
            (op::DEVICE, json!({ "action": "off" }), false, false),
            (op::CONSOLE, json!({}), false, false),
            (op::STUDIO_CLOSE, json!({}), false, false),
            (op::LUAU, json!({ "server": true }), true, false),
            (op::SHOT, json!({ "player": "1" }), false, false),
        ] {
            let case = format!("{operation} {parameters} {opens}");
            assert_eq!(
                open(operation, parameters, opens, place.clone()),
                opened,
                "{case}"
            );
        }
        assert!(
            !open(op::LUAU, json!({}), true, Value::Null),
            "a project that names no place is refused"
        );
        crate::daemon::TEST_DAEMON.set(None);
    }

    #[test]
    fn only_work_that_needs_studio_waits_for_one_that_is_starting() {
        for (found, asked, waited) in [
            (
                Presence::Starting,
                DEFAULT_WAIT_SECONDS,
                STUDIO_CONNECT_WAIT,
            ),
            (Presence::Starting, 1.0, Duration::ZERO),
            (Presence::Unconnected, 60.0, Duration::ZERO),
        ] {
            assert_eq!(starting_wait(&found, asked), waited);
        }
        assert_eq!(look_after(&Presence::Starting), Duration::from_secs(1));
        assert_eq!(look_after(&Presence::Absent), LOOK_EVERY);
        for (unconnected, ended) in [("", Ok(None)), ("7", Ok(Some(7))), ("7 8", Err("7, 8"))] {
            let pids = unconnected
                .split_whitespace()
                .map(|pid| pid.parse::<u32>().unwrap())
                .collect::<Vec<_>>();
            let found = unconnected_studio(&json!({ "unconnectedHere": pids }));
            match ended {
                Ok(pid) => assert_eq!(found.unwrap(), pid),
                Err(named) => assert!(found.unwrap_err().to_string().contains(named)),
            }
        }
    }

    #[test]
    fn a_turn_begins_when_the_running_play_has_ended() {
        crate::daemon::TEST_DAEMON.set(Some(answer));
        PLAYS.set(2);
        wait_for_play_to_end(None, 60.0).unwrap();
        assert_eq!(ASKED.take().len(), 3);
        PLAYS.set(9);
        let error = wait_for_play_to_end(None, 0.0).unwrap_err().to_string();
        assert!(error.contains("still in Play"), "{error}");
        crate::daemon::TEST_DAEMON.set(None);
    }
}
