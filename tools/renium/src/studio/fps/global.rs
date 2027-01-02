use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Action, Reply, Status, open_lock};
use crate::app::timing::current_millis;
use crate::daemon::is_process_alive;
use crate::system::files::atomic_write_file;

const RETRY_INTERVAL: Duration = Duration::from_secs(3);
const SLOW_RETRY_INTERVAL: Duration = Duration::from_secs(60);
const QUICK_ATTEMPTS: u32 = 2;
const CLOSING: Duration = Duration::from_secs(2);

#[derive(Clone, Default, Deserialize, Serialize)]
struct Setting {
    revision: String,
    mode: Action,
}

impl Setting {
    fn enabled(&self) -> bool {
        self.mode == Action::Unlock
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Process {
    pid: u32,
    identity: String,
    revision: String,
    #[serde(flatten)]
    status: Status,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    revision: String,
    mode: Action,
    updated: u128,
    processes: Vec<Process>,
}

#[derive(Clone)]
struct AttemptState {
    revision: String,
    failures: u32,
    last_attempt: Instant,
    permanent: bool,
}

fn directory() -> Result<PathBuf> {
    Ok(super::state_root()?.join("global"))
}

fn setting_from_value(value: Value) -> Result<Setting> {
    let mode: Action = serde_json::from_value(value)?;
    anyhow::ensure!(
        matches!(mode, Action::Default | Action::Unlock),
        "studioFpsMode must be default or unlock"
    );
    Ok(Setting {
        revision: serde_json::to_string(&mode)?,
        mode,
    })
}

fn read_setting() -> Result<Setting> {
    setting_from_value(crate::project::config::user_studio_fps_mode()?)
}

fn start_worker(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    let lock = open_lock(&dir.join("worker.lock"))?;
    if lock.try_lock().is_ok() {
        lock.unlock()?;
        super::start_in_background(super::background_command()?.arg("fps-global-worker"))
            .context("Could not start global Studio FPS control")?;
    }
    Ok(())
}

fn should_resume(setting: &Setting, previous: Option<&Snapshot>) -> bool {
    if setting.enabled() {
        return true;
    }
    previous.is_some_and(|snapshot| {
        snapshot.mode == Action::Unlock
            || snapshot
                .processes
                .iter()
                .any(|process| process.status.unlocked || process.status.hook_installed)
    })
}

pub(crate) fn resume() -> Result<()> {
    if super::helpers_disabled() {
        return Ok(());
    }
    let dir = directory()?;
    let setting = read_setting()?;
    let previous = fs::read(dir.join("status.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Snapshot>(&bytes).ok());
    if should_resume(&setting, previous.as_ref()) {
        start_worker(&dir)?;
    }
    Ok(())
}

pub(crate) fn command(action: Action) -> Result<Value> {
    if super::helpers_disabled() {
        bail!("Studio FPS helpers are disabled by RENIUM_NO_FPS_HELPERS");
    }
    let dir = directory()?;
    fs::create_dir_all(&dir)?;
    #[cfg(windows)]
    if !worker_running(&dir) {
        crate::project::workflows::windows_launch::turn_to_explorer();
    }
    let lock = open_lock(&dir.join("command.lock"))?;
    lock.try_lock()
        .context("Another global FPS command is in progress; retry when it finishes")?;
    if action != Action::Status {
        crate::project::config::set_user_studio_fps_mode(json!(action))?;
    }
    let setting = read_setting()?;
    let started = current_millis();
    start_worker(&dir)?;
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        if let Ok(bytes) = fs::read(dir.join("status.json"))
            && let Ok(snapshot) = serde_json::from_slice::<Snapshot>(&bytes)
            && snapshot.revision == setting.revision
            && snapshot.updated >= started
        {
            let errors: Vec<_> = snapshot
                .processes
                .iter()
                .filter_map(|process| {
                    process
                        .status
                        .error
                        .as_ref()
                        .map(|error| format!("PID {}: {error}", process.pid))
                })
                .collect();
            if action != Action::Status && !errors.is_empty() {
                bail!(
                    "Global Studio FPS mode was saved, but some windows could not apply it: {}. Check `rbx fps status --global`",
                    errors.join("; ")
                );
            }
            return Ok(json!({
                "scope": "global",
                "mode": snapshot.mode,
                "ok": errors.is_empty(),
                "processes": snapshot.processes,
            }));
        }
        if Instant::now() >= deadline {
            bail!(
                "Global Studio FPS did not acknowledge the setting; check `rbx fps status --global`"
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn worker_running(dir: &Path) -> bool {
    open_lock(&dir.join("worker.lock")).is_ok_and(|lock| lock.try_lock().is_err())
}

fn refresh_in(root: &Path, process: &mut Process) -> bool {
    let dir = super::state_dir_in(root, process.pid, &process.identity);
    if let Ok(bytes) = fs::read(dir.join("status.json"))
        && let Ok(reply) = serde_json::from_slice::<Reply>(&bytes)
    {
        process.status = reply.status;
    }
    worker_running(&dir) || (process.status.mode == "default" && !process.status.unlocked)
}

fn refresh(process: &mut Process) -> bool {
    let Ok(root) = super::state_root() else {
        return false;
    };
    refresh_in(&root, process)
}

fn needs_apply(process: &Process, setting: &Setting, running: bool) -> bool {
    process.revision != setting.revision || !running
}

pub(super) fn is_permanent_apply_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("renderschedulerstate")
        || lower.contains("expected 1 studio")
        || lower.contains("native fpsunlock unavailable")
        || lower.contains("vtable")
        || lower.contains("is not roblox studio")
        || lower.contains("disabled by renium_no_fps_helpers")
}

fn should_skip_retry(state: Option<&AttemptState>, revision: &str, now: Instant) -> bool {
    let Some(state) = state else {
        return false;
    };
    if state.revision != revision {
        return false;
    }
    let interval = if state.failures < QUICK_ATTEMPTS {
        RETRY_INTERVAL
    } else {
        SLOW_RETRY_INTERVAL
    };
    state.permanent || now.saturating_duration_since(state.last_attempt) < interval
}

fn step_global_tick<R, A>(
    setting: &Setting,
    live: &BTreeMap<u32, String>,
    processes: &mut BTreeMap<u32, Process>,
    attempted: &mut HashMap<u32, AttemptState>,
    now: Instant,
    mut refresh_fn: R,
    apply_fn: A,
) where
    R: FnMut(&mut Process) -> bool,
    A: Fn(u32, Action) -> Result<Status> + Sync,
{
    processes.retain(|pid, process| live.get(pid) == Some(&process.identity));
    attempted.retain(|pid, _| processes.contains_key(pid));
    if setting.enabled() {
        for (pid, identity) in live {
            processes.entry(*pid).or_insert_with(|| Process {
                pid: *pid,
                identity: identity.clone(),
                revision: String::new(),
                status: Status::default(),
            });
        }
    }
    let mut to_apply: Vec<u32> = Vec::new();
    for (&pid, process) in processes.iter_mut() {
        let running = process.revision == setting.revision && refresh_fn(process);
        if !needs_apply(process, setting, running) {
            continue;
        }
        if should_skip_retry(attempted.get(&pid), &setting.revision, now) {
            continue;
        }
        to_apply.push(pid);
    }
    let results: Vec<(u32, Result<Status>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = to_apply
            .into_iter()
            .map(|pid| {
                let mode = setting.mode;
                let apply_ref = &apply_fn;
                scope.spawn(move || (pid, apply_ref(pid, mode)))
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|handle| handle.join().ok())
            .collect()
    });
    for (pid, outcome) in results {
        let Some(process) = processes.get_mut(&pid) else {
            continue;
        };
        match outcome {
            Ok(status) => {
                process.status = status;
                process.revision.clone_from(&setting.revision);
                attempted.remove(&pid);
            }
            Err(error) => {
                let text = format!("{error:#}");
                let permanent = is_permanent_apply_error(&text);
                let prev = attempted
                    .get(&pid)
                    .filter(|state| state.revision == setting.revision);
                let failures = prev.map_or(1, |state| state.failures.saturating_add(1));
                attempted.insert(
                    pid,
                    AttemptState {
                        revision: setting.revision.clone(),
                        failures,
                        last_attempt: now,
                        permanent,
                    },
                );
                process.status.error = Some(text);
            }
        }
    }
}

/// One step of the worker. A Studio that is just closing refuses a setting and
/// needs none, so one that refused it is given a moment to be gone.
fn step<A>(
    setting: &Setting,
    live: &BTreeMap<u32, String>,
    processes: &mut BTreeMap<u32, Process>,
    attempted: &mut HashMap<u32, AttemptState>,
    apply: A,
) where
    A: Fn(u32, Action) -> Result<Status> + Sync,
{
    let now = Instant::now();
    step_global_tick(
        setting,
        live,
        processes,
        attempted,
        now,
        refresh,
        |pid, mode| {
            let applied = apply(pid, mode);
            let asked = Instant::now();
            while applied.is_err() && is_process_alive(pid) && asked.elapsed() < CLOSING {
                std::thread::sleep(Duration::from_millis(20));
            }
            applied
        },
    );
    processes.retain(|pid, process| process.status.error.is_none() || is_process_alive(*pid));
}

pub(crate) fn run_worker() -> Result<()> {
    let dir = directory()?;
    fs::create_dir_all(&dir)?;
    let lock = open_lock(&dir.join("worker.lock"))?;
    if lock.try_lock().is_err() {
        return Ok(());
    }
    let previous = fs::read(dir.join("status.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Snapshot>(&bytes).ok())
        .unwrap_or_default();
    let mut processes: BTreeMap<u32, Process> = previous
        .processes
        .into_iter()
        .map(|process| (process.pid, process))
        .collect();
    let mut attempted: HashMap<u32, AttemptState> = HashMap::new();
    loop {
        let setting = read_setting()?;
        let live: BTreeMap<_, _> = crate::studio::diagnosis::studio_process_ids()
            .into_iter()
            .filter_map(|pid| {
                super::validate_studio(pid)
                    .ok()
                    .map(|identity| (pid, identity))
            })
            .collect();
        step(
            &setting,
            &live,
            &mut processes,
            &mut attempted,
            |pid, mode| {
                let value = super::command(pid, mode)?;
                Ok(serde_json::from_value(value)?)
            },
        );
        let idle = !setting.enabled()
            && processes.values().all(|process| {
                process.status.error.is_none()
                    && process.status.mode == "default"
                    && !process.status.unlocked
                    && !process.status.hook_installed
            });
        let snapshot = Snapshot {
            revision: setting.revision,
            mode: setting.mode,
            updated: current_millis(),
            processes: processes.values().cloned().collect(),
        };
        atomic_write_file(&dir.join("status.json"), &serde_json::to_vec(&snapshot)?)?;
        if idle {
            let command_lock = open_lock(&dir.join("command.lock"))?;
            if command_lock.try_lock().is_ok() && read_setting()?.revision == snapshot.revision {
                super::prune_stale_state_dirs();
                return Ok(());
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn a_studio_that_is_closing_is_no_error() {
        let [mut closing, mut open] = [(); 2].map(|()| crate::tests::support::sleeper());
        let live = [&closing, &open].map(|studio| (studio.id(), "ident".to_string()));
        let mut processes = BTreeMap::new();
        let unlock = Setting {
            revision: "\"unlock\"".into(),
            mode: Action::Unlock,
        };
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(200));
                closing.kill().unwrap();
                closing.wait().unwrap();
            });
            let refused = |_, _| bail!("Access is denied");
            step(
                &unlock,
                &BTreeMap::from(live),
                &mut processes,
                &mut HashMap::new(),
                refused,
            );
        });
        let told = processes.values().map(|studio| &studio.status.error);
        assert_eq!(told.collect::<Vec<_>>(), [&Some("Access is denied".into())]);
        assert!(processes.contains_key(&open.id()));

        // One that takes it is not waited for.
        let began = Instant::now();
        let taken = |_, _| Ok(Status::default());
        let live = BTreeMap::from([(open.id(), "ident".to_string())]);
        step(&unlock, &live, &mut processes, &mut HashMap::new(), taken);
        assert!(began.elapsed() < CLOSING / 2, "{:?}", began.elapsed());
        assert_eq!(processes[&open.id()].status.error, None);
        open.kill().unwrap();
        open.wait().unwrap();
    }

    #[test]
    fn only_a_studio_that_refuses_and_runs_is_waited_for() {
        let unlock = Setting {
            revision: "\"unlock\"".into(),
            mode: Action::Unlock,
        };
        for refuses in [false, true] {
            let mut studio = crate::tests::support::sleeper();
            let live = BTreeMap::from([(studio.id(), "ident".to_string())]);
            let studio = std::sync::Mutex::new(&mut studio);
            let end = || {
                let mut studio = studio.lock().unwrap();
                studio.kill().unwrap();
                studio.wait().unwrap();
            };
            let began = Instant::now();
            step(
                &unlock,
                &live,
                &mut BTreeMap::new(),
                &mut HashMap::new(),
                |_, _| {
                    anyhow::ensure!(!refuses, {
                        end();
                        "It has closed"
                    });
                    Ok(Status::default())
                },
            );
            assert!(began.elapsed() < CLOSING, "refuses: {refuses}");
            if !refuses {
                end();
            }
        }
    }

    #[test]
    fn the_worker_ends_once_no_studio_is_left_to_hold() {
        if !crate::tests::support::runs_for_a_new_user(concat!(
            "studio::fps::global::tests::",
            "the_worker_ends_once_no_studio_is_left_to_hold"
        )) {
            return;
        }
        let dir = directory().unwrap();
        fs::create_dir_all(&dir).unwrap();
        let mut closed = crate::tests::support::sleeper();
        closed.kill().unwrap();
        closed.wait().unwrap();
        let held = Process {
            pid: closed.id(),
            identity: "ident".into(),
            revision: "\"unlock\"".into(),
            status: Status {
                mode: "unlock".into(),
                unlocked: true,
                ..Status::default()
            },
        };
        let before = Snapshot {
            processes: vec![held],
            ..Snapshot::default()
        };
        let status = dir.join("status.json");
        fs::write(&status, serde_json::to_vec(&before).unwrap()).unwrap();
        let (ended, end) = std::sync::mpsc::channel();
        std::thread::spawn(move || ended.send(run_worker()));
        end.recv_timeout(Duration::from_secs(20)).unwrap().unwrap();
        let after: Snapshot = serde_json::from_slice(&fs::read(status).unwrap()).unwrap();
        assert!(after.processes.is_empty());
    }

    #[test]
    fn a_window_is_unlocked_again_once_nothing_holds_it_so() {
        let root = crate::tests::support::temp_dir("fps-global-again");
        let [unlock, default] = [Action::Unlock, Action::Default].map(|mode| Setting {
            revision: serde_json::to_string(&mode).unwrap(),
            mode,
        });
        let (mut processes, mut attempted) = (BTreeMap::new(), HashMap::new());
        let began = Instant::now();
        // The windows that were asked at a second, each of which refuses it or not.
        let mut step = |setting: &Setting, live: &[(u32, &str)], second, refuses: bool| {
            let asked = std::sync::Mutex::new(Vec::new());
            let live = live.iter().map(|(pid, name)| (*pid, name.to_string()));
            step_global_tick(
                setting,
                &live.collect(),
                &mut processes,
                &mut attempted,
                began + Duration::from_secs(second),
                |process| refresh_in(&root, process),
                |pid, mode| {
                    asked.lock().unwrap().push(pid);
                    anyhow::ensure!(!refuses, "Access is denied");
                    Ok(Status {
                        mode: if mode == Action::Unlock {
                            "unlock"
                        } else {
                            "default"
                        }
                        .into(),
                        unlocked: mode == Action::Unlock,
                        ..Status::default()
                    })
                },
            );
            asked.into_inner().unwrap()
        };
        let one = [(7, "one")];
        assert_eq!(step(&unlock, &one, 0, false), [7]);
        let helper = super::super::state_dir_in(&root, 7, "one");
        fs::create_dir_all(&helper).unwrap();
        assert_eq!(step(&unlock, &one, 1, false), [7], "its helper has ended");
        let helper = open_lock(&helper.join("worker.lock")).unwrap();
        helper.lock().unwrap();
        assert!(step(&unlock, &one, 2, false).is_empty());

        // The next Studio can have the number of one that closed.
        assert_eq!(step(&unlock, &[(7, "two")], 3, true), [7]);
        let three = [(7, "three")];
        assert_eq!(step(&unlock, &three, 4, false), [7], "another one refused");
        assert_eq!(step(&unlock, &three, 5, true), [7]);
        assert!(step(&unlock, &three, 7, false).is_empty(), "too soon");
        assert_eq!(step(&unlock, &three, 8, false), [7]);
        assert_eq!(step(&unlock, &three, 9, true), [7]);
        assert_eq!(
            step(&unlock, &three, 12, false),
            [7],
            "the first refusal since"
        );

        let more = [(7, "three"), (8, "new")];
        assert_eq!(step(&default, &more, 13, false), [7], "Studio's own rate");
    }

    #[test]
    fn global_fps_modes_adopt_new_processes_and_respect_local_overrides_via_refresh() {
        let root = crate::tests::support::temp_dir("fps-global-refresh");
        let unlock = Setting {
            revision: "\"unlock\"".into(),
            mode: Action::Unlock,
        };
        let default_setting = Setting {
            revision: "\"default\"".into(),
            mode: Action::Default,
        };
        let mut processes = BTreeMap::new();
        let mut attempted = HashMap::new();
        let live = BTreeMap::from([(101_u32, "ident-101".to_string())]);
        let apply_count = AtomicUsize::new(0);

        let now = Instant::now();
        step_global_tick(
            &unlock,
            &live,
            &mut processes,
            &mut attempted,
            now,
            |p| refresh_in(&root, p),
            |pid, action| {
                apply_count.fetch_add(1, Ordering::Relaxed);
                assert_eq!(pid, 101);
                assert_eq!(action, Action::Unlock);
                Ok(Status {
                    mode: "unlock".into(),
                    unlocked: true,
                    hook_installed: true,
                    ..Status::default()
                })
            },
        );
        assert_eq!(apply_count.load(Ordering::Relaxed), 1);
        assert!(processes[&101].status.unlocked);

        let pdir = super::super::state_dir_in(&root, 101, "ident-101");
        fs::create_dir_all(&pdir).unwrap();
        atomic_write_file(
            &pdir.join("status.json"),
            &serde_json::to_vec(&Reply {
                request: "local-def".into(),
                status: Status {
                    mode: "default".into(),
                    unlocked: false,
                    hook_installed: false,
                    ..Status::default()
                },
            })
            .unwrap(),
        )
        .unwrap();

        step_global_tick(
            &unlock,
            &live,
            &mut processes,
            &mut attempted,
            now + Duration::from_secs(5),
            |p| refresh_in(&root, p),
            |_, _| panic!("local default override must not be overwritten by global unlock"),
        );
        assert_eq!(processes[&101].status.mode, "default");
        assert!(!processes[&101].status.unlocked);

        let live2 = BTreeMap::from([
            (101_u32, "ident-101".to_string()),
            (202_u32, "ident-202".to_string()),
        ]);
        step_global_tick(
            &unlock,
            &live2,
            &mut processes,
            &mut attempted,
            now + Duration::from_secs(6),
            |p| refresh_in(&root, p),
            |pid, action| {
                apply_count.fetch_add(1, Ordering::Relaxed);
                assert_eq!(pid, 202);
                assert_eq!(action, Action::Unlock);
                Ok(Status {
                    mode: "unlock".into(),
                    unlocked: true,
                    hook_installed: true,
                    ..Status::default()
                })
            },
        );
        assert_eq!(apply_count.load(Ordering::Relaxed), 2);
        assert!(processes[&202].status.unlocked);

        step_global_tick(
            &default_setting,
            &live2,
            &mut processes,
            &mut attempted,
            now + Duration::from_secs(7),
            |p| refresh_in(&root, p),
            |_, action| {
                apply_count.fetch_add(1, Ordering::Relaxed);
                assert_eq!(action, Action::Default);
                Ok(Status {
                    mode: "default".into(),
                    unlocked: false,
                    hook_installed: false,
                    ..Status::default()
                })
            },
        );
        assert_eq!(apply_count.load(Ordering::Relaxed), 4);
        assert!(!processes[&202].status.unlocked);

        let _ = fs::remove_dir_all(&root);
    }
}
