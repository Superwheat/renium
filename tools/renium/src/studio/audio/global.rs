use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Action, Reply, Status};
use crate::app::timing::current_millis;
use crate::studio::renium::Kind;
use crate::system::files::atomic_write_file;

#[derive(Default, Deserialize, Serialize)]
struct Setting {
    revision: String,
    mode: Action,
}

impl Setting {
    fn enabled(&self) -> bool {
        matches!(self.mode, Action::Auto | Action::Mute)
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

const ASKED: &str = "asked";
const OLDER_COMMANDS_WAIT_MILLIS: u128 = 5_000;

fn directory() -> Result<PathBuf> {
    Ok(super::state_root()?.join("global"))
}

fn setting_from_value(value: Value) -> Result<Setting> {
    let mode: Action = serde_json::from_value(value)?;
    anyhow::ensure!(
        matches!(mode, Action::Off | Action::Mute | Action::Auto),
        "studioAudioMode must be off, mute, or auto"
    );
    Ok(Setting {
        revision: serde_json::to_string(&mode)?,
        mode,
    })
}

fn read_setting() -> Result<Setting> {
    setting_from_value(crate::project::config::user_studio_audio_mode()?)
}

fn open_lock(path: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?)
}

fn start_worker(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    let lock = open_lock(&dir.join("worker.lock"))?;
    if lock.try_lock().is_ok() {
        lock.unlock()?;
        super::start_in_background(super::background_command()?.arg("audio-global-worker"))
            .context("Could not start global Studio audio control")?;
    }
    Ok(())
}

pub(crate) fn resume() -> Result<()> {
    if super::helpers_disabled() {
        return Ok(());
    }
    let dir = directory()?;
    if read_setting()?.enabled() {
        start_worker(&dir)?;
    }
    Ok(())
}

fn status_report(mut snapshot: Snapshot, action: Action) -> Result<Value> {
    let mut waiting = snapshot.processes.is_empty();
    for process in &mut snapshot.processes {
        waiting |= process.status.waits_for_sound(action);
    }
    let errors: Vec<_> = snapshot
        .processes
        .iter()
        .filter_map(|p| {
            p.status
                .error
                .as_ref()
                .map(|e| format!("PID {}: {e}", p.pid))
        })
        .collect();
    if action != Action::Status && !errors.is_empty() {
        bail!(
            "Global Studio audio mode was saved, but some windows could not apply it: {}. Check `rbx audio status --global`",
            errors.join("; ")
        );
    }
    let mut value = json!({"scope":"global","mode":snapshot.mode,"ok":errors.is_empty(),"processes":snapshot.processes});
    if waiting && errors.is_empty() {
        value["note"] = json!(
            "Waiting for a Studio audio stream. Run `rbx audio status --global` once sound plays."
        );
    }
    Ok(value)
}

#[test]
fn no_stream_is_idle_but_other_failures_remain_visible() {
    let snapshot = |error: &str| Snapshot {
        processes: vec![Process {
            pid: 42,
            identity: String::new(),
            revision: String::new(),
            status: Status {
                error: Some(error.into()),
                ..Default::default()
            },
        }],
        ..Default::default()
    };
    let idle = status_report(
        snapshot("Windows audio client is not initialized"),
        Action::Status,
    )
    .unwrap();
    assert_eq!(idle["ok"], true);
    assert!(idle["note"].is_string());
    assert_eq!(
        status_report(snapshot("access denied"), Action::Status).unwrap()["ok"],
        false
    );
    let one = |error: &str, action| {
        let status = snapshot(error).processes.remove(0).status;
        super::report(42, status, action)
    };
    let none = "Windows audio client is not initialized";
    for action in [Action::Status, Action::Mute, Action::Auto] {
        assert!(one(none, action).unwrap()["note"].is_string());
    }
    assert!(one("No supported Studio output stream was found", Action::Mute).is_err());
    assert!(one("access denied", Action::Status).is_err());
}

pub(crate) fn command(action: Action) -> Result<Value> {
    let dir = directory()?;
    fs::create_dir_all(&dir)?;
    #[cfg(windows)]
    if !worker_running(&dir) {
        crate::project::workflows::windows_launch::turn_to_explorer();
    }
    let lock = open_lock(&dir.join("command.lock"))?;
    lock.try_lock()
        .context("Another global audio command is in progress; retry when it finishes")?;
    if action != Action::Status {
        crate::project::config::set_user_studio_audio_mode(json!(if action == Action::Unmute {
            Action::Off
        } else {
            action
        }))?;
    }
    let setting = read_setting()?;
    let started = current_millis();
    fs::write(dir.join(ASKED), started.to_string())?;
    start_worker(&dir)?;
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        if let Ok(bytes) = fs::read(dir.join("status.json"))
            && let Ok(snapshot) = serde_json::from_slice::<Snapshot>(&bytes)
            && snapshot.revision == setting.revision
            && snapshot.updated >= started
        {
            return status_report(snapshot, action);
        }
        if Instant::now() >= deadline {
            bail!(
                "Global Studio audio did not acknowledge the setting; check `rbx audio status --global`"
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn worker_running(dir: &Path) -> bool {
    open_lock(&dir.join("worker.lock")).is_ok_and(|lock| lock.try_lock().is_err())
}

fn refresh(process: &mut Process) -> bool {
    let Ok(dir) = super::state_dir(process.pid, &process.identity) else {
        return false;
    };
    if let Ok(bytes) = fs::read(dir.join("status.json"))
        && let Ok(reply) = serde_json::from_slice::<Reply>(&bytes)
    {
        process.status = reply.status;
    }
    worker_running(&dir) || (process.status.mode == "off" && process.status.pending_restores == 0)
}

fn needs_apply(process: &Process, setting: &Setting, running: bool) -> bool {
    process.revision != setting.revision || !running
}

fn state_without_counters(snapshot: &Snapshot) -> Result<Vec<u8>> {
    let mut value = serde_json::to_value(snapshot)?;
    for process in value["processes"].as_array_mut().into_iter().flatten() {
        if let Some(process) = process.as_object_mut() {
            process.remove("outputBuffers");
            process.remove("suppressedBuffers");
        }
    }
    Ok(serde_json::to_vec(&value)?)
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
    let mut attempted = HashMap::new();
    let mut written = (Vec::new(), 0);
    loop {
        let setting = read_setting()?;
        let live: BTreeMap<_, _> = crate::studio::diagnosis::studio_process_ids()
            .into_iter()
            // One without a window is never heard.
            .filter(|pid| Kind::of(*pid) != Kind::Headless)
            .filter_map(|pid| {
                super::validate_studio(pid)
                    .ok()
                    .map(|identity| (pid, identity))
            })
            .collect();
        processes.retain(|pid, process| live.get(pid) == Some(&process.identity));
        attempted.retain(|pid, _| processes.contains_key(pid));
        if setting.enabled() {
            for (pid, identity) in live {
                processes.entry(pid).or_insert_with(|| Process {
                    pid,
                    identity,
                    revision: String::new(),
                    status: Status::default(),
                });
            }
        }
        let asked = fs::read_to_string(dir.join(ASKED))
            .ok()
            .and_then(|text| text.parse::<u128>().ok())
            .unwrap_or(0);
        std::thread::scope(|scope| {
            for process in processes.values_mut() {
                let running = process.revision == setting.revision && refresh(process);
                if !needs_apply(process, &setting, running) {
                    if asked >= written.1 && process.status.mode != "off" {
                        scope.spawn(move || {
                            if let Ok(value) = super::command(process.pid, Action::Status)
                                && let Ok(status) = serde_json::from_value(value)
                            {
                                process.status = status;
                            }
                        });
                    }
                    continue;
                }
                if attempted.get(&process.pid).is_some_and(
                    |(revision, time): &(String, Instant)| {
                        revision == &setting.revision && time.elapsed() < Duration::from_secs(3)
                    },
                ) {
                    continue;
                }
                attempted.insert(process.pid, (setting.revision.clone(), Instant::now()));
                let setting = &setting;
                scope.spawn(move || match super::command(process.pid, setting.mode) {
                    Ok(value) => match serde_json::from_value(value) {
                        Ok(status) => {
                            process.status = status;
                            process.revision.clone_from(&setting.revision);
                        }
                        Err(error) => process.status.error = Some(error.to_string()),
                    },
                    Err(error) => process.status.error = Some(format!("{error:#}")),
                });
            }
        });
        let idle = !setting.enabled()
            && processes.values().all(|process| {
                process.status.error.is_none()
                    && process.status.mode == "off"
                    && process.status.pending_restores == 0
            });
        let mut snapshot = Snapshot {
            revision: setting.revision,
            mode: setting.mode,
            updated: 0,
            processes: processes.values().cloned().collect(),
        };
        let state = state_without_counters(&snapshot)?;
        let now = current_millis();
        if state != written.0 || asked >= written.1 || now >= written.1 + OLDER_COMMANDS_WAIT_MILLIS
        {
            snapshot.updated = now;
            atomic_write_file(&dir.join("status.json"), &serde_json::to_vec(&snapshot)?)?;
            written = (state, snapshot.updated);
        }
        if idle {
            let command_lock = open_lock(&dir.join("command.lock"))?;
            if command_lock.try_lock().is_ok() && read_setting()?.revision == snapshot.revision {
                return Ok(());
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_that_goes_on_is_no_news_and_a_muted_session_is() {
        let state = |output_buffers, muted_sessions| {
            let status = Status {
                output_buffers,
                muted_sessions,
                ..Status::default()
            };
            let processes = vec![Process {
                pid: 1,
                identity: "first".into(),
                revision: "enabled".into(),
                status,
            }];
            state_without_counters(&Snapshot {
                processes,
                ..Snapshot::default()
            })
            .unwrap()
        };
        assert_eq!(state(10, 0), state(900, 0));
        assert_ne!(state(10, 0), state(10, 1));
    }

    #[test]
    fn global_modes_adopt_new_processes_and_preserve_local_overrides_until_changed() {
        let mut process = Process {
            pid: 1,
            identity: "first".into(),
            revision: String::new(),
            status: Status::default(),
        };
        let mut setting = Setting {
            revision: "enabled".into(),
            mode: Action::Auto,
        };
        assert!(needs_apply(&process, &setting, false));
        process.revision.clone_from(&setting.revision);
        assert!(!needs_apply(&process, &setting, true));
        process.status.mode = "off".into();
        assert!(!needs_apply(&process, &setting, true));
        assert!(needs_apply(&process, &setting, false));
        setting.revision = "disabled".into();
        setting.mode = Action::Off;
        assert!(needs_apply(&process, &setting, true));
        assert!(!setting.enabled());
        setting.mode = Action::Mute;
        assert!(setting.enabled());
    }
}
