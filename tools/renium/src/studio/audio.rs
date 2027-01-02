use std::fs::{self, OpenOptions};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::app::{output, update};
use crate::automation::{commands::daemon_result, op};
use crate::studio::fps;
use crate::studio::renium::Kind;
use crate::system::files::atomic_write_file;

pub(crate) mod global;

#[cfg(windows)]
#[path = "audio_windows.rs"]
pub(crate) mod platform;
#[cfg(target_os = "macos")]
#[path = "audio_macos.rs"]
mod platform;
#[cfg(target_os = "linux")]
#[path = "audio_linux.rs"]
mod platform;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Action {
    #[default]
    Status,
    Off,
    Mute,
    Unmute,
    Auto,
}

#[derive(Args)]
pub(crate) struct AudioArgs {
    #[arg(value_enum, default_value = "status")]
    pub(crate) action: Action,
    #[arg(long, conflicts_with_all = ["pid", "player"], help = "Remember the mode for all current and future Studio windows")]
    global: bool,
    #[arg(long, help = "Target an exact local Studio process")]
    pid: Option<u32>,
    #[arg(
        short,
        long,
        conflicts_with = "pid",
        help = "Target a test client instead of the Edit window"
    )]
    player: Option<String>,
}

#[derive(Args)]
pub(crate) struct WorkerArgs {
    #[arg(long)]
    pid: u32,
    #[arg(long)]
    identity: String,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Status {
    pub(super) mode: String,
    pub(super) focused: bool,
    pub(super) sessions: usize,
    pub(super) muted_sessions: usize,
    pub(super) pending_restores: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(super) output_buffers: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(super) suppressed_buffers: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) error: Option<String>,
}

impl Status {
    /// Whether Studio plays no sound yet. That is no error: the mode holds from
    /// the first sound on.
    fn waits_for_sound(&mut self, action: Action) -> bool {
        let silent = self.output_buffers == 0;
        let missing = self.error.as_ref().is_some_and(|error| {
            error.contains("Windows audio client is not initialized")
                || action == Action::Status
                    && error.contains("No supported Studio output stream was found")
        });
        if silent && missing {
            self.error = None;
            return true;
        }
        silent && self.sessions == 0
    }
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Deserialize, Serialize)]
struct Request {
    id: String,
    action: Action,
}

#[derive(Deserialize, Serialize)]
struct Reply {
    request: String,
    status: Status,
}

pub(crate) fn run(args: AudioArgs, project: Option<&std::path::Path>) -> Result<()> {
    let value = if args.global {
        global::command(args.action)?
    } else if let Some(pid) = args.pid {
        command(pid, args.action)?
    } else {
        daemon_result(
            op::STUDIO_AUDIO,
            project,
            json!({ "action": args.action, "player": args.player }),
            false,
            None,
        )?
    };
    output::print_json_output(&value, false)
}

/// How long the history of an ended Studio stays.
const KEPT: Duration = Duration::from_secs(24 * 60 * 60);

fn state_root() -> Result<PathBuf> {
    Ok(update::lifecycle_state_dir()?.join("studio-audio"))
}

fn state_dir(pid: u32, identity: &str) -> Result<PathBuf> {
    Ok(fps::state_dir_in(&state_root()?, pid, identity))
}

/// Every process spawned after this inherits none of our standard handles,
/// so a worker or command left running cannot hold the caller's pipes open
/// after we exit.
#[cfg(windows)]
pub(crate) fn keep_standard_handles_private() {
    use windows_sys::Win32::Foundation::{
        HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
    };
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };

    for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: GetStdHandle returns a handle owned by this process or an invalid value.
        let handle = unsafe { GetStdHandle(id) };
        if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
            // SAFETY: clearing the inherit flag on our own standard handle is always valid.
            unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
        }
    }
}

pub(crate) fn helpers_disabled() -> bool {
    std::env::var_os("RENIUM_NO_AUDIO_HELPERS").is_some()
}

pub(super) fn background_command() -> Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .current_dir(update::lifecycle_state_dir()?)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(command)
}

/// Outside Windows an ended child stays in the process list until its parent
/// waits for it, and the global worker lives for weeks. On Windows it would
/// keep open what its starter writes to, and end with the chat of an agent.
pub(super) fn start_in_background(command: &mut Command) -> Result<()> {
    #[cfg(unix)]
    {
        let mut child = command.spawn()?;
        std::thread::spawn(move || child.wait());
    }
    #[cfg(windows)]
    crate::project::workflows::windows_launch::spawn_detached_on_visible_desktop(
        std::path::Path::new(command.get_program()),
        &command.get_args().collect::<Vec<_>>(),
        command.get_current_dir(),
        &[],
    )?;
    Ok(())
}

fn validate_studio(pid: u32) -> Result<String> {
    #[cfg(not(target_os = "linux"))]
    let studio = crate::studio::is_studio(&crate::studio::input::process_executable_path(pid)?);
    #[cfg(target_os = "linux")]
    let studio = crate::studio::diagnosis::studio_process_ids().contains(&pid);
    anyhow::ensure!(studio, "PID {pid} is not Roblox Studio");
    identity(pid).context("Studio exited before audio control started")
}

pub(crate) fn command(pid: u32, action: Action) -> Result<Value> {
    if Kind::of(pid) == Kind::Headless {
        let note = "Studio without a window is never heard here; films of it have the sound";
        return Ok(json!({ "muted": true, "note": note, "pid": pid }));
    }
    let identity = validate_studio(pid)?;
    let dir = state_dir(pid, &identity)?;
    fs::create_dir_all(&dir)?;
    let command_lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("command.lock"))?;
    // The previous command's lock is released as its process exits; a
    // command issued right behind it waits a moment instead of failing.
    let lock_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        match command_lock.try_lock() {
            Ok(()) => break,
            Err(_) if std::time::Instant::now() < lock_deadline => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(error) => {
                return Err(error).context(
                    "Another audio command is in progress for this Studio; retry when it finishes",
                );
            }
        }
    }
    let id = format!(
        "{}-{}",
        std::process::id(),
        crate::app::timing::current_millis()
    );
    atomic_write_file(
        &dir.join("request.json"),
        &serde_json::to_vec(&Request {
            id: id.clone(),
            action,
        })?,
    )?;
    if helpers_disabled() {
        bail!("Studio audio helpers are disabled by RENIUM_NO_AUDIO_HELPERS");
    }
    let mut worker = background_command()?;
    worker.args([
        "audio-worker",
        "--pid",
        &pid.to_string(),
        "--identity",
        &identity,
    ]);
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("worker.lock"))?;
    if lock.try_lock().is_ok() {
        lock.unlock()?;
        start_in_background(&mut worker).context("Could not start Studio audio control")?;
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Ok(bytes) = fs::read(dir.join("status.json"))
            && let Ok(reply) = serde_json::from_slice::<Reply>(&bytes)
            && reply.request == id
        {
            return report(pid, reply.status, action);
        }
        if Instant::now() >= deadline {
            bail!(
                "Studio audio did not acknowledge the command; run `rbx audio status` before retrying"
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn report(pid: u32, mut status: Status, action: Action) -> Result<Value> {
    let waits = status.waits_for_sound(action);
    if let Some(error) = status.error {
        bail!("Studio audio: {error}");
    }
    let mut value = serde_json::to_value(status)?;
    value["pid"] = json!(pid);
    if waits {
        value["note"] =
            json!("Waiting for a Studio audio stream. Run `rbx audio status` once sound plays.");
    }
    Ok(value)
}

/// Nobody waits for it once its Studio has ended or its sound is let through,
/// so it then clears what ended Studios left.
pub(crate) fn run_worker(args: WorkerArgs) -> Result<()> {
    control(args)?;
    fps::prune_stale_state_dirs_in(&state_root()?, KEPT, identity);
    Ok(())
}

fn control(args: WorkerArgs) -> Result<()> {
    anyhow::ensure!(
        validate_studio(args.pid)? == args.identity,
        "Studio process identity changed before audio control started"
    );
    let dir = state_dir(args.pid, &args.identity)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("worker.lock"))?;
    if lock.try_lock().is_err() {
        return Ok(());
    }
    let mut backend = match platform::Backend::new(args.pid, &dir) {
        Ok(backend) => backend,
        Err(error) => {
            let request: Request = serde_json::from_slice(&fs::read(dir.join("request.json"))?)?;
            let reply = Reply {
                request: request.id,
                status: Status {
                    error: Some(format!("{error:#}")),
                    ..Status::default()
                },
            };
            atomic_write_file(&dir.join("status.json"), &serde_json::to_vec(&reply)?)?;
            return Ok(());
        }
    };
    let mut last_request = String::new();
    let mut mode = Action::Off;
    let mut last_bytes = Vec::new();
    let mut last_event = String::new();
    loop {
        #[cfg(windows)]
        let exited = !backend.is_running();
        #[cfg(not(windows))]
        let exited = false;
        if exited || identity(args.pid).as_deref() != Some(args.identity.as_str()) {
            backend.step(Action::Off)?;
            return Ok(());
        }
        let request: Request = serde_json::from_slice(&fs::read(dir.join("request.json"))?)?;
        let action = if request.id != last_request {
            last_request = request.id;
            if request.action != Action::Status {
                mode = request.action;
            }
            mode
        } else {
            mode
        };
        let mut status = match backend.step(action) {
            Ok(status) => status,
            Err(error) => Status {
                error: Some(format!("{error:#}")),
                ..Status::default()
            },
        };
        if mode == Action::Unmute {
            mode = Action::Off;
        }
        status.mode = match mode {
            Action::Auto => "auto",
            Action::Mute => "mute",
            _ => "off",
        }
        .to_string();
        let idle = mode == Action::Off && status.pending_restores == 0;
        let settled = status.error.is_none() && status.pending_restores == 0;
        let event = format!(
            "{} focused={} sessions={} muted={}{}",
            status.mode,
            status.focused,
            status.sessions,
            status.muted_sessions,
            status
                .error
                .as_ref()
                .map(|error| format!(" error={error}"))
                .unwrap_or_default()
        );
        if event != last_event {
            record(&dir, &event);
            last_event = event;
        }
        let bytes = serde_json::to_vec(&Reply {
            request: last_request.clone(),
            status,
        })?;
        if bytes != last_bytes {
            atomic_write_file(&dir.join("status.json"), &bytes)?;
            last_bytes = bytes;
        }
        if idle {
            let command_lock = OpenOptions::new()
                .read(true)
                .write(true)
                .open(dir.join("command.lock"))?;
            if command_lock.try_lock().is_ok() {
                let latest: Request = serde_json::from_slice(&fs::read(dir.join("request.json"))?)?;
                if latest.id == last_request {
                    drop(backend);
                    lock.unlock()?;
                    return Ok(());
                }
            }
        }
        backend.wait(settled, || {
            fs::read(dir.join("request.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Request>(&bytes).ok())
                .is_some_and(|request| request.id != last_request)
        });
    }
}

/// Adds a dated line to the history of one Studio's audio control, which
/// says afterwards when its sound was let through and why.
fn record(dir: &std::path::Path, event: &str) {
    use std::io::Write;
    let path = dir.join("history.log");
    if fs::metadata(&path).is_ok_and(|file| file.len() > 256 * 1024) {
        let _ = fs::rename(&path, dir.join("history.1.log"));
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let now = crate::app::report::utc_stamp(std::time::SystemTime::now());
        let _ = writeln!(file, "{now} {event}");
    }
}

fn identity(pid: u32) -> Option<String> {
    #[cfg(not(target_os = "macos"))]
    {
        update::process_start_identity(pid)
    }
    #[cfg(target_os = "macos")]
    {
        crate::studio::performance::audio_process_identity(pid)
    }
}

#[test]
fn the_history_of_the_sound_of_a_studio_stays_short() {
    let dir = crate::tests::support::temp_dir("audio-history");
    fs::create_dir_all(&dir).unwrap();
    let read = |name: &str| fs::read_to_string(dir.join(name)).unwrap_or_default();
    record(&dir, "mute focused=false");
    record(&dir, "off focused=true");
    let lines = read("history.log");
    let lines = lines.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].starts_with("20") && lines[0].ends_with(" mute focused=false"));
    fs::write(dir.join("history.log"), "x".repeat(256 * 1024 + 1)).unwrap();
    record(&dir, "auto");
    assert_eq!(read("history.log").lines().count(), 1);
    assert!(read("history.1.log").starts_with("xx"));
    fs::remove_dir_all(dir).unwrap();
}
