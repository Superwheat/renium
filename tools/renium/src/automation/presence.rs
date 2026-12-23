//! A Studio that is there when a command needs it: one that is starting is
//! waited for, the project's one known place is opened, and a command that
//! asks for its turn waits until the Play someone else runs has ended.
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use serde_json::{Value, json};

use super::{commands, op};
use crate::daemon::{daemon_control_request, daemon_project_root};
use crate::studio::diagnosis;

/// What `-w` waits for a connection when it is not given.
pub(crate) const DEFAULT_WAIT_SECONDS: f64 = 8.0;
/// How long a Studio that is starting may take to connect.
pub(crate) const STUDIO_CONNECT_WAIT: Duration = Duration::from_secs(120);
const TURN_POLL: Duration = Duration::from_millis(500);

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
    loop {
        let status = daemon_control_request(
            op::STUDIO_STATUS,
            daemon_project_root(project),
            json!({ "bridgeWaitSeconds": 1.0 }),
            false,
        )?;
        if !play_runs(&status) {
            if started.elapsed() >= TURN_POLL {
                eprintln!(
                    "Waited {:.0} s for the running Play to end",
                    started.elapsed().as_secs_f64()
                );
            }
            return Ok(());
        }
        if started.elapsed().as_secs_f64() >= seconds {
            bail!(
                "Studio is still in Play after a wait of {seconds:.0} s, so this did not run. `rbx play -x` ends that Play if it is yours"
            );
        }
        thread::sleep(TURN_POLL);
    }
}

/// Whether a request changes the Edit place directly, which a running Play
/// refuses.
pub(crate) fn edits_studio_directly(operation: u16, parameters: &Value) -> bool {
    matches!(operation, op::SET_PROPERTY | op::REMOVE) && parameters["editor"] == true
}

/// Whether a request has work in a Studio that was just opened. One that
/// ends or reads what already runs, or names a Play client or server, does
/// not: a fresh Studio has neither.
fn starts_from_edit(operation: u16, parameters: &Value) -> bool {
    let play_only = ["server", "client", "leave"]
        .iter()
        .any(|key| parameters[*key] == true)
        || ["player", "addPlayers"]
            .iter()
            .any(|key| !parameters[*key].is_null());
    !play_only
        && (matches!(
            operation,
            op::PULL
                | op::PUSH
                | op::LIVE_START
                | op::MULTI_EDIT
                | op::LUAU
                | op::WAIT
                | op::PLAY_START
                | op::SHOT
                | op::DEVICE
                | op::PACKAGE_DESYNC
                | op::PACKAGE_UPDATE
                | op::ASSET_INSERT
                | op::GENERATE_MODEL
                | op::PLACE_SNAPSHOT
        ) || operation == op::PLAY_STOP && parameters["restart"] == true
            || edits_studio_directly(operation, parameters))
}

/// What a request that has no connected Studio can count on.
pub(crate) enum Presence {
    /// One is still starting and may be the project's.
    Starting,
    /// One runs that is not connected, so the project's place may be open.
    Unconnected,
    /// None can have the project's place open; whether it was opened now.
    Absent { opened: bool },
}

pub(crate) fn find_studio(
    operation: u16,
    parameters: &Value,
    project: Option<&Path>,
    wait_seconds: f64,
) -> Result<Presence> {
    let root = daemon_project_root(project);
    let clients = daemon_control_request(op::STUDIOS, root, json!({}), false)?["clients"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let found = diagnosis::diagnose(&clients, root);
    Ok(if diagnosis::is_starting(&found) {
        Presence::Starting
    } else if diagnosis::may_still_connect(&found, &clients) {
        Presence::Unconnected
    } else {
        Presence::Absent {
            opened: open_known_place(operation, parameters, project, wait_seconds)?,
        }
    })
}

/// Opens the project's one known place in the background, as `ro` does, and
/// waits until it is connected. `false` when the request has no use for a
/// fresh Studio, edits files alone, or the project names no place.
fn open_known_place(
    operation: u16,
    parameters: &Value,
    project: Option<&Path>,
    wait_seconds: f64,
) -> Result<bool> {
    if crate::app::context::edits_files() || !starts_from_edit(operation, parameters) {
        return Ok(false);
    }
    let Ok(check) = commands::reopen_parameters(None, project, true)
        .and_then(|parameters| commands::reopen_check(project, parameters))
    else {
        return Ok(false);
    };
    if check["target"].is_null() || check["alreadyOpen"] == true {
        return Ok(false);
    }
    let mut opened = daemon_control_request(
        op::STUDIO_OPEN,
        daemon_project_root(project),
        commands::reopen_parameters(None, project, false)?,
        true,
    )?;
    commands::wait_for_launched_studio(project, &mut opened, wait_seconds)?;
    eprintln!(
        "No Studio had {} open: opened it in the background in {:.0} s",
        commands::target_name(&check["target"]),
        opened["connectSeconds"].as_f64().unwrap_or_default()
    );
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
        let open = |operation, parameters: Value, target: Value| {
            ASKED.take();
            TARGET.set(target);
            let opened = open_known_place(operation, &parameters, None, 8.0).unwrap();
            (opened, ASKED.take().join(","))
        };
        let place = json!({ "file": "Game.rbxl" });
        let opened = (true, "check,open".to_string());
        let left_alone = (false, String::new());
        assert_eq!(open(op::LUAU, json!({}), place.clone()), opened);
        assert_eq!(
            open(op::PLAY_STOP, json!({ "restart": true }), place.clone()),
            opened,
            "a restart begins with a stop"
        );
        assert_eq!(
            open(op::LUAU, json!({}), Value::Null),
            (false, "check".to_string()),
            "a project that names no place is refused as before"
        );
        for (operation, parameters) in [
            (op::PLAY_STOP, json!({})),
            (op::CONSOLE, json!({})),
            (op::STUDIO_CLOSE, json!({})),
            (op::LUAU, json!({ "server": true })),
            (op::SHOT, json!({ "player": "1" })),
        ] {
            assert_eq!(open(operation, parameters, place.clone()), left_alone);
        }
        crate::app::context::set_edits_files(true);
        for operation in [op::PUSH, op::PULL, op::LUAU] {
            assert_eq!(open(operation, json!({}), place.clone()), left_alone);
        }
        crate::app::context::set_edits_files(false);
        crate::daemon::TEST_DAEMON.set(None);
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
