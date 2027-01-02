//! The server and client processes of Studio multi-client tests, recognised by
//! their `-task StartServer|StartClient` command line, and the ones whose Edit
//! window is gone.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::app::output::log_global;
use crate::daemon::is_process_alive;
use crate::studio::bridge::{BRIDGE_ROLE_EDIT, BRIDGE_ROLE_PLAY_CLIENT, BRIDGE_ROLE_PLAY_SERVER};
#[cfg(windows)]
pub(crate) use crate::studio::performance::process_command_line;
use crate::system::LockRecover;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StudioProcess {
    pub(crate) pid: u32,
    pub(crate) parent: u32,
    pub(crate) studio: bool,
    pub(crate) test_role: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Orphan {
    pub(crate) pid: u32,
    pub(crate) role: String,
    pub(crate) client: Option<Value>,
}

impl Orphan {
    pub(crate) fn runtime_id(&self) -> Option<&str> {
        self.client.as_ref()?.get("runtimeId")?.as_str()
    }

    pub(crate) fn summary(&self) -> Value {
        let mut summary = Map::new();
        summary.insert("pid".into(), json!(self.pid));
        summary.insert("role".into(), json!(self.role));
        if let Some(client) = &self.client {
            for key in ["playerName", "placeName", "placeId"] {
                if let Some(value) = client
                    .get(key)
                    .filter(|value| !value.is_null() && value.as_str() != Some(""))
                {
                    summary.insert(key.into(), value.clone());
                }
            }
        }
        summary.insert("connected".into(), json!(self.client.is_some()));
        Value::Object(summary)
    }
}

pub(crate) fn test_role_from_command_line(command_line: &str) -> Option<&'static str> {
    let mut tokens = command_line
        .split_whitespace()
        .map(|token| token.trim_matches('"'));
    while let Some(token) = tokens.next() {
        if token.eq_ignore_ascii_case("-task") || token.eq_ignore_ascii_case("--task") {
            return match tokens.next() {
                Some(task) if task.eq_ignore_ascii_case("StartServer") => {
                    Some(BRIDGE_ROLE_PLAY_SERVER)
                }
                Some(task) if task.eq_ignore_ascii_case("StartClient") => {
                    Some(BRIDGE_ROLE_PLAY_CLIENT)
                }
                _ => None,
            };
        }
    }
    None
}

/// Whether a server of a test learned that a script started it: Studio leaves
/// this out where it took the test for ended before its server ran, and then
/// the script never hears of the server.
pub(crate) fn knows_its_test(command_line: &str) -> bool {
    let mut tokens = command_line.split_whitespace();
    tokens.any(|token| {
        let token = token.trim_matches('"');
        token.eq_ignore_ascii_case("-studiotestservicemode")
    })
}

#[cfg(windows)]
pub(crate) fn studio_process_table() -> Vec<StudioProcess> {
    let Ok(entries) = crate::system::processes::running() else {
        return Vec::new();
    };
    entries
        .into_iter()
        .map(|entry| {
            let test_role = if entry.is_studio() {
                process_command_line(entry.pid)
                    .as_deref()
                    .and_then(test_role_from_command_line)
            } else {
                None
            };
            StudioProcess {
                pid: entry.pid,
                parent: entry.parent,
                studio: entry.is_studio(),
                test_role,
            }
        })
        .collect()
}

#[cfg(target_os = "macos")]
pub(crate) fn studio_process_table() -> Vec<StudioProcess> {
    crate::studio::diagnosis::running_processes()
        .into_iter()
        .filter_map(|(pid, studio)| {
            Some(StudioProcess {
                pid,
                parent: crate::daemon::process_info(pid)?.pbi_ppid,
                studio,
                test_role: studio
                    .then(|| process_command_line(pid))
                    .flatten()
                    .as_deref()
                    .and_then(test_role_from_command_line),
            })
        })
        .collect()
}

#[cfg(target_os = "macos")]
pub(crate) fn process_command_line(pid: u32) -> Option<String> {
    let arguments = crate::studio::input::process_arguments(pid as i32).ok()?;
    Some(arguments.join(" ".as_ref()).to_string_lossy().into_owned())
}

#[cfg(target_os = "linux")]
pub(crate) fn studio_process_table() -> Vec<StudioProcess> {
    use crate::project::workflows::vinegar::{session, start_ticks, studios};

    let mut studios = studios();
    studios.sort_by_key(|(pid, _)| start_ticks(*pid));
    let studios = studios
        .into_iter()
        .map(|(pid, line)| (pid, line, session(pid)));
    with_launching_windows(&studios.collect::<Vec<_>>())
}

/// Studio processes by pid, command line and session, in the order in which
/// they started. Wine detaches each of them from the one that started it, but
/// a test names that one's session: a player the one of the server, the server
/// the one of its Edit window. A test that finds none is left out while the
/// session of a Studio older than it is unknown: nothing may close it for a
/// window that may be open.
#[cfg(any(target_os = "linux", test))]
fn with_launching_windows(studios: &[(u32, String, Option<String>)]) -> Vec<StudioProcess> {
    let starter = |line: &str| {
        let (_, session) = line.split_once("\"-parentSessionGuid\" \"")?;
        let session = session.split('"').next()?;
        studios
            .iter()
            .find(|(.., own)| own.as_deref() == Some(session))
    };
    let first_unknown = studios.iter().position(|(.., session)| session.is_none());
    studios
        .iter()
        .enumerate()
        .filter_map(|(started, (pid, line, _))| {
            let test_role = test_role_from_command_line(line);
            let window = match starter(line) {
                Some((_, server, _)) if test_role_from_command_line(server).is_some() => {
                    starter(server)
                }
                window => window,
            };
            if test_role.is_some()
                && window.is_none()
                && first_unknown.is_some_and(|unknown| unknown < started)
            {
                return None;
            }
            Some(StudioProcess {
                pid: *pid,
                parent: window.map_or(0, |(window, ..)| *window),
                studio: true,
                test_role,
            })
        })
        .collect()
}

/// Studio test processes started from `root`, a Studio Edit window.
pub(crate) fn test_descendants(processes: &[StudioProcess], root: u32) -> Vec<u32> {
    studio_descendants(processes, root)
        .into_iter()
        .filter(|process| process.test_role.is_some())
        .map(|process| process.pid)
        .collect()
}

/// The Edit windows among the Studio processes: the server and clients of a
/// test show the same place but never count as having it open.
pub(crate) fn edit_window_pids(processes: &[StudioProcess]) -> Vec<u32> {
    processes
        .iter()
        .filter(|process| process.studio && process.test_role.is_none())
        .map(|process| process.pid)
        .collect()
}

/// The command line of every Studio, the windows of tests among them.
#[cfg(not(target_os = "linux"))]
pub(crate) fn studio_command_lines() -> Vec<(u32, String)> {
    crate::studio::diagnosis::studio_process_ids()
        .into_iter()
        .filter_map(|pid| Some((pid, process_command_line(pid)?)))
        .collect()
}

/// The command line of every Studio, the windows of tests among them.
#[cfg(target_os = "linux")]
pub(crate) use crate::project::workflows::vinegar::studios as studio_command_lines;

/// The Studio processes that came from `root`, a Studio Edit window. Another
/// Edit window has tests of its own.
pub(crate) fn studio_descendants(processes: &[StudioProcess], root: u32) -> Vec<&StudioProcess> {
    let mut children = HashMap::<u32, Vec<&StudioProcess>>::new();
    for process in processes {
        if process.pid != process.parent {
            children.entry(process.parent).or_default().push(process);
        }
    }
    let mut result = Vec::new();
    let mut pending = vec![root];
    let mut seen = HashSet::new();
    while let Some(pid) = pending.pop() {
        if !seen.insert(pid) {
            continue;
        }
        for child in children.get(&pid).into_iter().flatten() {
            if child.studio {
                result.push(*child);
            }
            if !child.studio || child.test_role.is_some() {
                pending.push(child.pid);
            }
        }
    }
    result
}

// Walks up through live processes; a test process belongs to whichever Studio
// that is not itself a test process it reaches first. Reaching a missing parent
// means the Edit window that launched it has exited; macOS hands such children
// to launchd, which leads to the same answer.
pub(super) fn launching_edit(processes: &[StudioProcess], process: &StudioProcess) -> Option<u32> {
    let mut current = process;
    for _ in 0..32 {
        let ancestor = (processes.iter()).find(|other| other.pid == current.parent)?;
        if ancestor.studio && ancestor.test_role.is_none() {
            return Some(ancestor.pid);
        }
        if ancestor.pid == ancestor.parent {
            return None;
        }
        current = ancestor;
    }
    Some(current.pid)
}

/// `pid`, the Edit window that started it and all windows of tests that this
/// one started, each once.
pub(super) fn with_its_windows(processes: &[StudioProcess], pid: u32) -> Vec<u32> {
    let own = processes.iter().find(|process| process.pid == pid);
    let edit = own.and_then(|own| launching_edit(processes, own));
    let edit = edit.unwrap_or(pid);
    let windows = studio_descendants(processes, edit).into_iter();
    let mut pids = BTreeSet::from_iter(windows.map(|process| process.pid));
    pids.extend([pid, edit]);
    Vec::from_iter(pids)
}

/// Ends a window of a test Renium started once the Edit window it belongs to
/// is gone: nothing else would.
pub(crate) fn end_with_its_edit(pid: u32) {
    static WATCHED: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());
    if !WATCHED.lock_recover().insert(pid) {
        return;
    }
    std::thread::spawn(move || {
        while is_process_alive(pid) {
            let table = studio_process_table();
            if let Some(window) = table.iter().find(|process| process.pid == pid) {
                match launching_edit(&table, window) {
                    // An ordinary Play runs in its Edit window.
                    _ if window.test_role.is_none() => break,
                    Some(edit) => {
                        while is_process_alive(edit) && is_process_alive(pid) {
                            std::thread::sleep(Duration::from_secs(1));
                        }
                        continue;
                    }
                    None => {
                        log_global(
                            4,
                            format_args!(
                                "[renium] closing test window {pid}, whose Edit window is gone"
                            ),
                        );
                        let _ = crate::studio::input::terminate_studio_process(pid);
                        break;
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        WATCHED.lock_recover().remove(&pid);
    });
}

fn string_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

/// Test processes whose launching Edit window has exited and whose launching
/// Edit runtime is not connected. Edit windows are never included.
pub(crate) fn orphan_test_processes(processes: &[StudioProcess], clients: &[Value]) -> Vec<Orphan> {
    let edits = clients
        .iter()
        .filter(|client| client["role"] == BRIDGE_ROLE_EDIT);
    let edit_runtimes = edits
        .clone()
        .filter_map(|client| string_field(client, "runtimeId"))
        .collect::<HashSet<_>>();
    let edit_pids = edits
        .filter_map(|client| client.get("pid").and_then(Value::as_u64))
        .collect::<HashSet<_>>();
    let mut orphans = Vec::new();
    for process in processes {
        let Some(test_role) = process.test_role.filter(|_| process.studio) else {
            continue;
        };
        if edit_pids.contains(&u64::from(process.pid))
            || launching_edit(processes, process).is_some()
        {
            continue;
        }
        let bridged = clients
            .iter()
            .filter(|client| {
                client.get("pid").and_then(Value::as_u64) == Some(u64::from(process.pid))
                    && matches!(
                        client["role"].as_str(),
                        Some(BRIDGE_ROLE_PLAY_SERVER | BRIDGE_ROLE_PLAY_CLIENT)
                    )
            })
            .collect::<Vec<_>>();
        if bridged.iter().any(|client| {
            string_field(client, "launchEditRuntimeId").is_some_and(|id| edit_runtimes.contains(id))
        }) {
            continue;
        }
        let client = bridged.first().map(|client| (*client).clone());
        orphans.push(Orphan {
            pid: process.pid,
            role: client
                .as_ref()
                .and_then(|client| string_field(client, "role"))
                .unwrap_or(test_role)
                .to_string(),
            client,
        });
    }
    orphans.sort_by_key(|orphan| orphan.pid);
    orphans
}

/// Whether a test runtime belongs to the same place as an Edit runtime: the
/// same published place, or for local files the same file name.
pub(crate) fn same_place(client: &Value, edit: &Value) -> bool {
    let id = |value: &Value, key: &str| value.get(key).and_then(Value::as_i64).filter(|id| *id > 0);
    match id(edit, "placeId") {
        Some(place) => {
            id(client, "placeId") == Some(place)
                && match (id(client, "gameId"), id(edit, "gameId")) {
                    (Some(client_game), Some(edit_game)) => client_game == edit_game,
                    _ => true,
                }
        }
        None => {
            id(client, "placeId").is_none()
                && string_field(client, "placeName").is_some_and(|name| {
                    string_field(edit, "placeName")
                        .is_some_and(|edit_name| edit_name.eq_ignore_ascii_case(name))
                })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn every_process_is_listed_with_its_parent_and_only_studios_count() {
        let mut started = crate::tests::support::sleeper();
        let own = std::process::id();
        let table = studio_process_table();
        let found = |pid| table.iter().find(|process| process.pid == pid).unwrap();
        assert!(!found(own).studio);
        assert_eq!(found(started.id()).parent, own);
        let studios = crate::studio::diagnosis::studio_process_ids();
        assert!(!studios.contains(&own) && !studios.contains(&started.id()));
        started.kill().unwrap();
        started.wait().unwrap();
    }

    fn process(pid: u32, parent: u32, test_role: Option<&'static str>) -> StudioProcess {
        StudioProcess {
            pid,
            parent,
            studio: true,
            test_role,
        }
    }

    fn other(pid: u32, parent: u32) -> StudioProcess {
        StudioProcess {
            pid,
            parent,
            studio: false,
            test_role: None,
        }
    }

    fn client(role: &str, runtime: &str, pid: u32, launch_edit: &str) -> Value {
        json!({
            "role": role,
            "runtimeId": runtime,
            "pid": pid,
            "launchEditRuntimeId": launch_edit,
            "placeId": 7,
            "gameId": 3,
            "placeName": "DTE",
            "playerName": if role == BRIDGE_ROLE_PLAY_CLIENT { "Player1" } else { "" },
        })
    }

    #[test]
    fn the_windows_of_a_play_are_told_once_from_each_of_them() {
        let processes = [
            other(4, 1),
            process(30, 4, None),
            process(31, 30, Some(BRIDGE_ROLE_PLAY_SERVER)),
            process(32, 31, Some(BRIDGE_ROLE_PLAY_CLIENT)),
            process(40, 4, None),
        ];
        for pid in [30, 31, 32] {
            assert_eq!(with_its_windows(&processes, pid), [30, 31, 32]);
        }
        assert_eq!(with_its_windows(&processes, 40), [40]);
        assert_eq!(with_its_windows(&[], 50), [50]);
    }

    #[test]
    fn orphans_are_test_processes_of_an_exited_edit_window() {
        let mut processes = [
            other(0, 0),
            other(4, 0),
            // A restarted Edit window: the old one (pid 10) has exited.
            process(30, 4, None),
            process(11, 10, Some(BRIDGE_ROLE_PLAY_SERVER)),
            process(12, 11, Some(BRIDGE_ROLE_PLAY_CLIENT)),
            // A live window's own test, and a test whose window lost only its plugin.
            process(20, 4, None),
            process(21, 20, Some(BRIDGE_ROLE_PLAY_SERVER)),
            process(22, 21, Some(BRIDGE_ROLE_PLAY_CLIENT)),
            // A kicked client whose server and window are both gone, without a bridge.
            process(40, 39, Some(BRIDGE_ROLE_PLAY_CLIENT)),
            // On Windows another process has the number of its ended parent.
            process(41, 0, Some(BRIDGE_ROLE_PLAY_CLIENT)),
        ];
        let clients = [
            client(BRIDGE_ROLE_EDIT, "edit-new", 30, ""),
            client(BRIDGE_ROLE_PLAY_SERVER, "server-old", 11, "edit-old"),
            client(BRIDGE_ROLE_PLAY_CLIENT, "client-old", 12, "edit-old"),
            client(BRIDGE_ROLE_PLAY_SERVER, "server-live", 21, "edit-reloaded"),
            client(BRIDGE_ROLE_PLAY_CLIENT, "client-live", 22, "edit-reloaded"),
        ];
        let orphans = orphan_test_processes(&processes, &clients);
        assert_eq!(
            orphans.iter().map(|orphan| orphan.pid).collect::<Vec<_>>(),
            [11, 12, 40, 41]
        );
        assert_eq!(orphans[0].runtime_id(), Some("server-old"));
        assert_eq!(orphans[1].role, BRIDGE_ROLE_PLAY_CLIENT);
        assert_eq!(
            orphans[2].summary(),
            json!({"pid": 40, "role": "play-client", "connected": false})
        );
        assert_eq!(
            orphans[1].summary(),
            json!({"pid": 12, "role": "play-client", "playerName": "Player1", "placeName": "DTE", "placeId": 7, "connected": true})
        );
        let edit_of = |pid| {
            let mut windows = processes.iter();
            launching_edit(
                &processes,
                windows.find(|window| window.pid == pid).unwrap(),
            )
        };
        assert_eq!([12, 22, 40, 41].map(edit_of), [None, Some(20), None, None]);
        processes.reverse();
        let listed = orphan_test_processes(&processes, &clients);
        let listed = listed.iter().map(|orphan| orphan.pid);
        assert_eq!(listed.collect::<Vec<_>>(), [11, 12, 40, 41]);
    }

    #[test]
    fn a_test_in_wine_belongs_to_the_window_whose_session_it_names() {
        let studio = |pid: u32, task: &str, from: &str| {
            let line =
                format!(r#""S.exe" "-task" "{task}" "-parentSessionGuid" "{from}" "-x" "1""#);
            (pid, line, Some(format!("session-{pid}")))
        };
        let [a, b] = [10, 20].map(|pid| studio(pid, "EditFile", ""));
        let server = studio(11, "StartServer", "session-10");
        let player = studio(12, "StartClient", "session-11");
        let quiet = (20, b.1.clone(), None);
        for (studios, tests_of_10, orphans) in [
            (vec![&a, &server, &player], &[11, 12][..], &[][..]),
            (vec![&b, &a, &server, &player], &[11, 12], &[]),
            (vec![&b, &server, &player], &[], &[11, 12]),
            (vec![&a, &b, &player], &[], &[12]),
            (vec![&quiet, &a, &server], &[11], &[]),
            (vec![&quiet, &server, &player], &[], &[]),
            (vec![&server, &player, &quiet], &[], &[11, 12]),
        ] {
            let studios = studios.into_iter().cloned().collect::<Vec<_>>();
            let table = with_launching_windows(&studios);
            let mut tests = test_descendants(&table, 10);
            tests.sort_unstable();
            assert_eq!(tests, tests_of_10, "{studios:?}");
            let orphaned = orphan_test_processes(&table, &[]);
            let orphaned = orphaned.iter().map(|orphan| orphan.pid);
            assert_eq!(orphaned.collect::<Vec<_>>(), orphans, "{studios:?}");
        }
    }

    #[test]
    fn descendants_list_only_test_processes_of_that_window() {
        let processes = [
            other(4, 0),
            process(10, 4, None),
            process(11, 10, Some(BRIDGE_ROLE_PLAY_SERVER)),
            process(12, 11, Some(BRIDGE_ROLE_PLAY_CLIENT)),
            other(13, 10),
            process(14, 13, Some(BRIDGE_ROLE_PLAY_CLIENT)),
            process(15, 10, None),
            process(20, 4, None),
            process(21, 20, Some(BRIDGE_ROLE_PLAY_SERVER)),
        ];
        let mut found = test_descendants(&processes, 10);
        found.sort_unstable();
        assert_eq!(found, [11, 12, 14]);
        assert_eq!(studio_descendants(&processes, 10).len(), 4);
        assert_eq!(test_descendants(&processes, 20), [21]);
    }

    #[test]
    fn the_test_of_a_window_that_another_window_opened_is_its_own() {
        let processes = [
            process(10, 4, None),
            process(11, 10, Some(BRIDGE_ROLE_PLAY_SERVER)),
            other(13, 10),
            other(19, 13),
            process(20, 19, None),
            process(21, 20, Some(BRIDGE_ROLE_PLAY_SERVER)),
            process(22, 21, Some(BRIDGE_ROLE_PLAY_CLIENT)),
        ];
        assert_eq!(test_descendants(&processes, 10), [11]);
        assert_eq!(test_descendants(&processes, 20), [21, 22]);
    }

    #[test]
    fn command_lines_name_the_test_role() {
        assert_eq!(
            test_role_from_command_line(
                r#""C:\Roblox\Versions\v\RobloxStudioBeta.exe" -task StartServer -studiotestservicemode -placeId 1"#
            ),
            Some(BRIDGE_ROLE_PLAY_SERVER)
        );
        assert_eq!(
            test_role_from_command_line(
                "RobloxStudioBeta.exe -task startclient -studiotestservicemode"
            ),
            Some(BRIDGE_ROLE_PLAY_CLIENT)
        );
        assert!(knows_its_test(
            "RobloxStudioBeta.exe -task StartServer -studiotestservicemode -port 1"
        ));
        assert!(!knows_its_test(
            "RobloxStudioBeta.exe -task StartServer -port 1"
        ));
        for edit in [
            r#""C:\Roblox\RobloxStudioBeta.exe" -task EditFile -localPlaceFile "E:\a b\x.rbxl""#,
            "RobloxStudioBeta.exe",
            "RobloxStudioBeta.exe -task",
            r#"RobloxStudioBeta.exe -localPlaceFile "E:\StartServer.rbxl""#,
        ] {
            assert_eq!(test_role_from_command_line(edit), None, "{edit}");
        }
    }

    #[test]
    fn same_place_matches_published_ids_or_local_file_names() {
        let edit = json!({"placeId": 7, "gameId": 3, "placeName": "DTE"});
        assert!(same_place(&json!({"placeId": 7, "gameId": 3}), &edit));
        assert!(same_place(&json!({"placeId": 7}), &edit));
        assert!(!same_place(&json!({"placeId": 7, "gameId": 4}), &edit));
        assert!(!same_place(
            &json!({"placeId": 8, "placeName": "DTE"}),
            &edit
        ));
        let local = json!({"placeId": 0, "placeName": "scratch.rbxl"});
        assert!(same_place(
            &json!({"placeId": 0, "placeName": "Scratch.rbxl"}),
            &local
        ));
        assert!(!same_place(
            &json!({"placeId": 0, "placeName": "Place1"}),
            &local
        ));
        assert!(!same_place(
            &json!({"placeId": 7, "placeName": "scratch.rbxl"}),
            &local
        ));
        assert!(!same_place(&json!({}), &local));
    }

    #[test]
    fn a_connected_edit_runtime_or_edit_process_keeps_its_tests() {
        let processes = [
            process(11, 10, Some(BRIDGE_ROLE_PLAY_SERVER)),
            process(12, 11, Some(BRIDGE_ROLE_PLAY_CLIENT)),
            process(50, 1, Some(BRIDGE_ROLE_PLAY_SERVER)),
        ];
        let clients = [
            client(BRIDGE_ROLE_EDIT, "edit-old", 99, ""),
            client(BRIDGE_ROLE_PLAY_SERVER, "server-old", 11, "edit-old"),
            client(BRIDGE_ROLE_PLAY_CLIENT, "client-old", 12, "edit-old"),
            client(BRIDGE_ROLE_EDIT, "edit-in-50", 50, ""),
        ];
        assert!(orphan_test_processes(&processes, &clients).is_empty());
        let unknown_parent = [process(60, 60, Some(BRIDGE_ROLE_PLAY_SERVER))];
        assert_eq!(orphan_test_processes(&unknown_parent, &[]).len(), 1);
        let edit_without_role = [process(70, 1, None), other(1, 0)];
        assert!(orphan_test_processes(&edit_without_role, &[]).is_empty());
    }

    #[test]
    fn a_test_showing_the_place_is_no_window_with_it_open() {
        let table = [
            other(1, 0),
            process(500, 1, None),
            process(501, 500, Some(BRIDGE_ROLE_PLAY_SERVER)),
            process(502, 501, Some(BRIDGE_ROLE_PLAY_CLIENT)),
        ];
        assert_eq!(edit_window_pids(&table), [500]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_process_shows_its_parent_and_command_line() {
        let own = std::process::id();
        // It waits for a line that never comes.
        let mut child = std::process::Command::new("/bin/bash")
            .args(["-c", "read line", "-task", "StartServer"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let (table, line) = (studio_process_table(), process_command_line(child.id()));
        let _ = child.kill();
        let _ = child.wait();
        assert!(table.contains(&other(child.id(), own)));
        assert_eq!(line.unwrap(), "/bin/bash -c read line -task StartServer");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_copy_that_is_about_to_start_another_program_is_no_studio() {
        use crate::studio::diagnosis::runs_a_program_of_its_own;
        // SAFETY: the copy only sleeps and leaves without running any cleanup.
        let copy = unsafe { libc::fork() };
        if copy == 0 {
            unsafe {
                libc::sleep(9);
                libc::_exit(0);
            }
        }
        let own = [std::process::id(), copy as u32].map(runs_a_program_of_its_own);
        // SAFETY: the copy above has not been waited for, so its id is still its own.
        unsafe {
            libc::kill(copy, libc::SIGKILL);
            libc::waitpid(copy, std::ptr::null_mut(), 0);
        }
        assert_eq!(own, [true, false]);
    }
}
