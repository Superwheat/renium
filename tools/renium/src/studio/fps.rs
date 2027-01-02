use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::Args;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::app::{output, update};
use crate::automation::{commands::daemon_result, op};
use crate::studio::audio::{background_command, start_in_background};
use crate::studio::headless::is_older;
use crate::studio::renium::Kind;
use crate::system::LockRecover;
use crate::system::files::atomic_write_file;

pub(crate) mod global;

const LIFT_LOCK: &str = "lift.lock";
pub(crate) const NEVER_HELD: &str = "Studio without a window always runs at its full rate";

#[cfg(windows)]
#[path = "fps_windows.rs"]
pub(crate) mod platform;
#[cfg(not(windows))]
#[path = "fps_unix.rs"]
mod platform;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Action {
    #[default]
    Status,
    Unlock,
    Default,
    /// No more frames a second than this.
    Cap(u32),
}

const CAPS: std::ops::RangeInclusive<u32> = 5..=500;

impl Action {
    /// Whether Renium has to hold it, in every window however it is covered.
    pub(crate) fn holds(self) -> bool {
        matches!(self, Self::Unlock | Self::Cap(_))
    }

    /// As the helpers in Studio know it, beside `most`.
    #[cfg(not(target_os = "linux"))]
    pub(crate) fn code(self) -> u32 {
        match self {
            Self::Status => 0,
            Self::Default => 1,
            Self::Unlock | Self::Cap(_) => 2,
        }
    }

    /// The frames a second that it allows, 0 for all.
    pub(crate) fn most(self) -> u32 {
        match self {
            Self::Cap(most) => most,
            _ => 0,
        }
    }
}

fn parse_action(text: &str) -> std::result::Result<Action, String> {
    match text {
        "status" => Ok(Action::Status),
        "unlock" => Ok(Action::Unlock),
        "default" => Ok(Action::Default),
        _ => (text.parse().ok().filter(|most| CAPS.contains(most)))
            .map(Action::Cap)
            .ok_or_else(|| {
                "use status, unlock, default, or the frames a second to hold it at, 5 to 500: `rbx fps 30 -p 1`".into()
            }),
    }
}

#[derive(Args)]
pub(crate) struct FpsArgs {
    #[arg(
        default_value = "status",
        value_parser = parse_action,
        help = "status, unlock, default, or a number: no more frames a second than that, as on a slower display or device"
    )]
    pub(crate) action: Action,
    #[arg(
        long,
        conflicts_with_all = ["pid", "player", "server"],
        help = "Remember the mode for all current and future Studio windows"
    )]
    global: bool,
    #[arg(
        long,
        conflicts_with_all = ["player", "server"],
        help = "Target an exact local Studio process"
    )]
    pid: Option<u32>,
    #[arg(
        short,
        long,
        conflicts_with_all = ["pid", "server"],
        help = "Target a test client instead of the Edit window"
    )]
    player: Option<String>,
    #[arg(
        long,
        conflicts_with_all = ["pid", "player"],
        help = "Target the local test server instead of the Edit window"
    )]
    server: bool,
}

#[derive(Args)]
pub(crate) struct WorkerArgs {
    #[arg(long)]
    pid: u32,
    #[arg(long)]
    identity: String,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Status {
    pub(super) mode: String,
    pub(super) unlocked: bool,
    pub(super) focused: bool,
    pub(super) hook_installed: bool,
    /// The frames a second that it is held at.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub(super) cap: u32,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub(super) throttle_count: i32,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub(super) render_checks: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub(super) unthrottled_frames: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) error: Option<String>,
}

fn is_zero_i32(value: &i32) -> bool {
    *value == 0
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

#[derive(Deserialize, Serialize)]
struct Request {
    id: String,
    action: Action,
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
struct Reply {
    request: String,
    status: Status,
}

pub(crate) trait FpsBackend {
    fn is_running(&self) -> bool;
    fn step(&mut self, action: Action) -> Result<Status>;
}

pub(crate) fn run(args: FpsArgs, project: Option<&std::path::Path>) -> Result<()> {
    anyhow::ensure!(
        !args.global || args.action.most() == 0,
        "--global takes status, unlock and default; a number holds one window: `rbx fps 30 -p 1`"
    );
    let value = if args.global {
        global::command(args.action)?
    } else if let Some(pid) = args.pid {
        command(pid, args.action)?
    } else {
        daemon_result(
            op::STUDIO_FPS,
            project,
            json!({
                "action": args.action,
                "player": args.player,
                "server": args.server,
            }),
            false,
            None,
        )?
    };
    output::print_json_output(&value, false)
}

fn state_root() -> Result<PathBuf> {
    Ok(update::lifecycle_state_dir()?.join("studio-fps"))
}

pub(super) fn state_dir_in(root: &Path, pid: u32, identity: &str) -> PathBuf {
    let key = crate::system::files::sha256_hex(identity.as_bytes());
    root.join(format!("{pid}-{key}"))
}

fn state_dir(pid: u32, identity: &str) -> Result<PathBuf> {
    Ok(state_dir_in(&state_root()?, pid, identity))
}

fn open_lock(path: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?)
}

/// Clears the folders of ended Studios that nothing was written to for `kept`.
pub(super) fn prune_stale_state_dirs_in(
    root: &Path,
    kept: Duration,
    current_identity: impl Fn(u32) -> Option<String>,
) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name == "global" {
            continue;
        }
        let Some((pid_str, hash)) = name.split_once('-') else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        let still_matches = current_identity(pid)
            .is_some_and(|ident| crate::system::files::sha256_hex(ident.as_bytes()) == hash);
        if still_matches || !is_older(&path, kept) {
            continue;
        }
        let unlocked = |file: &str| {
            let p = path.join(file);
            !p.exists()
                || OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&p)
                    .is_ok_and(|f| f.try_lock().is_ok())
        };
        if unlocked("worker.lock") && unlocked("command.lock") {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

pub(super) fn prune_stale_state_dirs() {
    if let Ok(root) = state_root() {
        prune_stale_state_dirs_in(&root, Duration::ZERO, identity);
    }
}

pub(crate) fn helpers_disabled() -> bool {
    std::env::var_os("RENIUM_NO_FPS_HELPERS").is_some()
}

fn validate_studio(pid: u32) -> Result<String> {
    #[cfg(windows)]
    let studio = crate::studio::is_studio(&crate::studio::input::process_executable_path(pid)?);
    #[cfg(not(windows))]
    let studio = crate::studio::diagnosis::studio_process_ids().contains(&pid);
    anyhow::ensure!(studio, "PID {pid} is not Roblox Studio");
    anyhow::ensure!(Kind::of(pid) != Kind::Headless, NEVER_HELD);
    identity(pid).context("Studio exited before FPS control started")
}

fn unlocked_in(dir: &Path) -> bool {
    let working = OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.join("worker.lock"))
        .is_ok_and(|lock| lock.try_lock().is_err());
    working
        && fs::read(dir.join("status.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Reply>(&bytes).ok())
            .is_some_and(|reply| reply.status.unlocked)
}

/// Keeps one Studio process at its focused frame rate for as long as it lives.
/// It is a shared lock on a file the FPS worker watches: several measurements
/// can hold it at once, one that dies lets go of it, and the mode `rbx fps`
/// set stays as it is.
pub(crate) struct Lift(#[allow(dead_code)] File);

static LEFT_ON: Mutex<BTreeMap<String, mpsc::Sender<()>>> = Mutex::new(BTreeMap::new());

pub(crate) fn lift(pid: u32) -> Result<Lift> {
    let dir = state_dir(pid, &validate_studio(pid)?)?;
    fs::create_dir_all(&dir)?;
    let lock = open_lock(&dir.join(LIFT_LOCK))?;
    lock.lock_shared()?;
    if !unlocked_in(&dir) {
        command(pid, Action::Status)?;
    }
    Ok(Lift(lock))
}

/// Keeps a `Lift`, or what else makes Studio draw every frame, for a
/// measurement that outlives its request: until `put_back` with the same name
/// or for this many seconds.
pub(crate) fn leave_on(kept: impl Send + 'static, name: String, seconds: f64) {
    let (end, ended) = mpsc::channel();
    LEFT_ON.lock_recover().insert(name, end);
    std::thread::spawn(move || {
        let _ = ended.recv_timeout(Duration::from_secs_f64(seconds));
        drop(kept);
    });
}

pub(crate) fn put_back(name: &str) {
    LEFT_ON.lock_recover().remove(name);
}

/// The same for all in a runtime that ends.
pub(crate) fn put_back_in(runtime: &str) {
    let is_in = |name: &str| name.split(' ').nth(1) == Some(runtime);
    LEFT_ON.lock_recover().retain(|name, _| !is_in(name));
}

fn lifted(dir: &Path) -> Result<bool> {
    let lock = open_lock(&dir.join(LIFT_LOCK))?;
    if lock.try_lock().is_err() {
        return Ok(true);
    }
    // A process that starts just now would keep it beyond the end of this file.
    lock.unlock()?;
    Ok(false)
}

pub(crate) fn command(pid: u32, action: Action) -> Result<Value> {
    if helpers_disabled() {
        bail!("Studio FPS helpers are disabled by RENIUM_NO_FPS_HELPERS");
    }
    if Kind::of(pid) == Kind::Headless {
        anyhow::ensure!(
            action.most() == 0,
            "{NEVER_HELD}, so it cannot be held at {}",
            action.most()
        );
        return Ok(json!({ "unlocked": true, "note": NEVER_HELD, "pid": pid }));
    }
    let identity = validate_studio(pid)?;
    prune_stale_state_dirs();
    let dir = state_dir(pid, &identity)?;
    fs::create_dir_all(&dir)?;
    let command_lock = open_lock(&dir.join("command.lock"))?;
    let lock_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match command_lock.try_lock() {
            Ok(()) => break,
            Err(_) if Instant::now() < lock_deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(error) => {
                return Err(error).context(
                    "Another FPS command is in progress for this Studio; retry when it finishes",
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
    let lock = open_lock(&dir.join("worker.lock"))?;
    let mut started = false;
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Ok(bytes) = fs::read(dir.join("status.json"))
            && let Ok(reply) = serde_json::from_slice::<Reply>(&bytes)
            && reply.request == id
        {
            if let Some(error) = reply.status.error {
                bail!("Studio FPS: {error}");
            }
            let mut value = serde_json::to_value(reply.status)?;
            value["pid"] = json!(pid);
            return Ok(value);
        }
        // Also after a worker that was about to end when the request came.
        if !started && lock.try_lock().is_ok() {
            lock.unlock()?;
            start_worker(pid, &identity, action)?;
            started = true;
        }
        if Instant::now() >= deadline {
            bail!(
                "Studio FPS did not acknowledge the command; run `rbx fps status` before retrying"
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Holds a player of a test at a frame rate for as long as the test runs: in an
/// ordinary Play it is in the process of the user's own Studio, which goes on.
pub(crate) fn cap_in_test(
    bridge: &crate::studio::bridge::BridgeServer,
    runtime_id: String,
    pid: u32,
    action: Action,
) -> Result<Value> {
    let before = command(pid, Action::Status)?;
    let result = command(pid, action)?;
    if before["mode"] != "cap" {
        bridge.when_gone(runtime_id, move || {
            let before = match before["mode"] == "unlock" {
                true => Action::Unlock,
                false => Action::Default,
            };
            if command(pid, Action::Status).is_ok_and(|now| now["mode"] == "cap") {
                let _ = command(pid, before);
            }
        });
    }
    Ok(result)
}

/// A mode that stays needs a process that outlives this one. For the rest this
/// one has its helper in Studio's Wine already, which gives Studio its own
/// frame rate back however this one ends.
fn start_worker(pid: u32, identity: &str, action: Action) -> Result<()> {
    if cfg!(target_os = "linux") && !action.holds() {
        let args = WorkerArgs {
            pid,
            identity: identity.to_string(),
        };
        std::thread::spawn(move || work(&args, true));
        return Ok(());
    }
    let mut worker = background_command()?;
    worker.args(["fps-worker", "--pid", &pid.to_string()]);
    worker.args(["--identity", identity]);
    start_in_background(&mut worker).context("Could not start Studio FPS control")
}

struct WorkerState {
    /// Ends with this process, so it leaves a mode that stays to another.
    passing: bool,
    last_request: String,
    mode: Action,
    /// What the status file says, without its counters.
    told: Option<Reply>,
}

impl WorkerState {
    fn new(passing: bool) -> Self {
        Self {
            passing,
            last_request: String::new(),
            mode: Action::Default,
            told: None,
        }
    }

    fn step_once(
        &mut self,
        dir: &Path,
        backend: &mut dyn FpsBackend,
        still_same_process: bool,
    ) -> Result<bool> {
        if !backend.is_running() || !still_same_process {
            if self.mode.holds() {
                let _ = backend.step(Action::Default);
            }
            return Ok(true);
        }
        let request: Request = serde_json::from_slice(&fs::read(dir.join("request.json"))?)?;
        let mut action = self.mode;
        if request.id != self.last_request {
            if self.passing && request.action.holds() {
                return Ok(true);
            }
            self.last_request = request.id;
            action = request.action;
            if action != Action::Status {
                self.mode = action;
            }
        }
        if lifted(dir)? && !action.holds() {
            action = match self.mode {
                Action::Cap(_) => self.mode,
                _ => Action::Unlock,
            };
        }
        let mut status = match backend.step(action) {
            Ok(status) => status,
            Err(error) => {
                if action.holds() {
                    self.mode = Action::Default;
                }
                Status {
                    error: Some(format!("{error:#}")),
                    ..Status::default()
                }
            }
        };
        status.mode = match self.mode {
            Action::Unlock => "unlock",
            Action::Cap(_) => "cap",
            _ => "default",
        }
        .to_string();
        if status.unlocked {
            status.cap = self.mode.most();
        }
        let idle = !self.mode.holds() && !status.unlocked;
        let mut reply = Reply {
            request: self.last_request.clone(),
            status,
        };
        // Whoever wants the counters asks for them.
        let bytes = serde_json::to_vec(&reply)?;
        reply.status.throttle_count = 0;
        reply.status.render_checks = 0;
        reply.status.unthrottled_frames = 0;
        if self.told.as_ref() != Some(&reply) {
            atomic_write_file(&dir.join("status.json"), &bytes)?;
            self.told = Some(reply);
        }
        if idle {
            let command_lock = open_lock(&dir.join("command.lock"))?;
            if command_lock.try_lock().is_ok() {
                let latest: Request = serde_json::from_slice(&fs::read(dir.join("request.json"))?)?;
                if latest.id == self.last_request && !lifted(dir)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

pub(crate) fn run_worker(args: WorkerArgs) -> Result<()> {
    work(&args, false)
}

fn work(args: &WorkerArgs, passing: bool) -> Result<()> {
    anyhow::ensure!(
        validate_studio(args.pid)? == args.identity,
        "Studio process identity changed before FPS control started"
    );
    let dir = state_dir(args.pid, &args.identity)?;
    let lock = open_lock(&dir.join("worker.lock"))?;
    if lock.try_lock().is_err() {
        return Ok(());
    }
    let mut backend = match platform::Backend::new(args.pid) {
        Ok(backend) => backend,
        Err(error) => {
            let request: Request = serde_json::from_slice(&fs::read(dir.join("request.json"))?)?;
            let reply = Reply {
                request: request.id,
                status: Status {
                    mode: "default".into(),
                    error: Some(format!("{error:#}")),
                    ..Status::default()
                },
            };
            atomic_write_file(&dir.join("status.json"), &serde_json::to_vec(&reply)?)?;
            return Ok(());
        }
    };
    let mut state = WorkerState::new(passing);
    loop {
        let same = identity(args.pid).as_deref() == Some(args.identity.as_str());
        if state.step_once(&dir, &mut backend, same)? {
            drop(backend);
            drop(lock);
            prune_stale_state_dirs();
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

pub(crate) fn identity(pid: u32) -> Option<String> {
    update::process_start_identity(pid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_runner_holds_is_put_back_when_its_test_ends() {
        let (puts_back, back) = mpsc::channel::<&str>();
        struct Kept(&'static str, mpsc::Sender<&'static str>);
        impl Drop for Kept {
            fn drop(&mut self) {
                let _ = self.1.send(self.0);
            }
        }
        for name in ["runner ends pace", "runner stays ends", "recording ends"] {
            leave_on(Kept(name, puts_back.clone()), name.into(), 60.0);
        }
        put_back_in("ends");
        let next = || back.recv_timeout(Duration::from_secs(20)).unwrap();
        let mut ended = [next(), next()];
        ended.sort_unstable();
        assert_eq!(ended, ["recording ends", "runner ends pace"]);
        assert!(back.try_recv().is_err(), "another test goes on");
        put_back("runner stays ends");
        assert_eq!(next(), "runner stays ends");
    }

    #[test]
    fn a_status_leaves_out_what_is_zero() {
        let none =
            json!({ "mode": "", "unlocked": false, "focused": false, "hookInstalled": false });
        assert_eq!(json!(Status::default()), none);
        let status = Status {
            cap: 60,
            throttle_count: -1,
            render_checks: 2,
            unthrottled_frames: 3,
            ..Status::default()
        };
        let mut all = none;
        for (name, value) in [
            ("cap", 60),
            ("throttleCount", -1),
            ("renderChecks", 2),
            ("unthrottledFrames", 3),
        ] {
            all[name] = json!(value);
        }
        assert_eq!(json!(status), all);
    }

    #[test]
    fn a_number_is_a_cap() {
        assert_eq!(parse_action("unlock"), Ok(Action::Unlock));
        assert_eq!(parse_action("144"), Ok(Action::Cap(144)));
        for text in ["0", "4", "501", "fast", "-30"] {
            assert!(parse_action(text).unwrap_err().contains("5 to 500"));
        }
        for action in [Action::Default, Action::Cap(30)] {
            let sent = serde_json::to_vec(&action).unwrap();
            assert_eq!(serde_json::from_slice::<Action>(&sent).unwrap(), action);
        }
    }

    struct FakeBackend {
        running: bool,
        unlocked: bool,
        hook_installed: bool,
        fail_next: Option<String>,
        calls: Vec<Action>,
    }

    impl FakeBackend {
        fn new() -> Self {
            Self {
                running: true,
                unlocked: false,
                hook_installed: false,
                fail_next: None,
                calls: Vec::new(),
            }
        }
    }

    impl FpsBackend for FakeBackend {
        fn is_running(&self) -> bool {
            self.running
        }

        fn step(&mut self, action: Action) -> Result<Status> {
            self.calls.push(action);
            if let Some(error) = self.fail_next.take() {
                bail!("{error}");
            }
            match action {
                Action::Unlock | Action::Cap(_) => {
                    self.unlocked = true;
                    self.hook_installed = true;
                }
                Action::Default => {
                    self.unlocked = false;
                    self.hook_installed = false;
                }
                Action::Status => {}
            }
            Ok(Status {
                unlocked: self.unlocked,
                hook_installed: self.hook_installed,
                render_checks: self.calls.len() as u64,
                throttle_count: i32::try_from(self.calls.len()).unwrap(),
                unthrottled_frames: self.calls.len() as u64,
                ..Status::default()
            })
        }
    }

    fn write_req(dir: &Path, id: &str, action: Action) {
        atomic_write_file(
            &dir.join("request.json"),
            &serde_json::to_vec(&Request {
                id: id.into(),
                action,
            })
            .unwrap(),
        )
        .unwrap();
    }

    fn read_reply(dir: &Path) -> Reply {
        serde_json::from_slice(&fs::read(dir.join("status.json")).unwrap()).unwrap()
    }

    #[test]
    fn worker_state_machine_handles_unlock_status_default_error_and_idle_exit() {
        let dir = crate::tests::support::temp_dir("fps-worker-sm");
        let mut backend = FakeBackend::new();
        let mut worker = WorkerState::new(false);

        write_req(&dir, "r1", Action::Status);
        assert!(worker.step_once(&dir, &mut backend, true).unwrap());
        let r1 = read_reply(&dir);
        assert_eq!(r1.request, "r1");
        assert_eq!(r1.status.mode, "default");
        assert!(!r1.status.unlocked);
        assert_eq!(backend.calls, vec![Action::Status]);

        let mut worker = WorkerState::new(false);
        write_req(&dir, "r2", Action::Unlock);
        assert!(!worker.step_once(&dir, &mut backend, true).unwrap());
        let r2 = read_reply(&dir);
        assert_eq!(r2.status.mode, "unlock");
        assert!(r2.status.unlocked);

        write_req(&dir, "r3", Action::Status);
        assert!(!worker.step_once(&dir, &mut backend, true).unwrap());
        let r3 = read_reply(&dir);
        assert_eq!(r3.request, "r3");
        assert_eq!(r3.status.mode, "unlock");
        assert!(r3.status.unlocked);

        write_req(&dir, "r4", Action::Default);
        assert!(worker.step_once(&dir, &mut backend, true).unwrap());
        let r4 = read_reply(&dir);
        assert_eq!(r4.request, "r4");
        assert_eq!(r4.status.mode, "default");
        assert!(!r4.status.unlocked);
        assert!(!r4.status.hook_installed);

        let mut expired = FakeBackend::new();
        expired.hook_installed = true;
        expired.unlocked = false;
        let mut worker = WorkerState::new(false);
        write_req(&dir, "r5", Action::Status);
        assert!(worker.step_once(&dir, &mut expired, true).unwrap());
        assert_eq!(expired.calls, vec![Action::Status]);
        let r5 = read_reply(&dir);
        assert!(r5.status.hook_installed && !r5.status.unlocked);

        let mut failing = FakeBackend::new();
        failing.fail_next = Some("probe refused".into());
        let mut worker = WorkerState::new(false);
        write_req(&dir, "r6", Action::Unlock);
        assert!(worker.step_once(&dir, &mut failing, true).unwrap());
        let r6 = read_reply(&dir);
        assert_eq!(r6.status.mode, "default");
        assert!(
            r6.status
                .error
                .as_deref()
                .unwrap()
                .contains("probe refused")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_window_counts_as_unlocked_only_while_its_worker_lives() {
        let dir = crate::tests::support::temp_dir("fps-unlocked");
        let says = |unlocked| {
            let status = Status {
                unlocked,
                ..Status::default()
            };
            let reply = Reply {
                request: "r1".into(),
                status,
            };
            atomic_write_file(
                &dir.join("status.json"),
                &serde_json::to_vec(&reply).unwrap(),
            )
            .unwrap();
        };
        assert!(!unlocked_in(&dir), "nobody asked yet");
        says(true);
        let worker = open_lock(&dir.join("worker.lock")).unwrap();
        assert!(!unlocked_in(&dir), "what an ended worker left behind");
        worker.try_lock().unwrap();
        assert!(unlocked_in(&dir));
        says(false);
        assert!(!unlocked_in(&dir));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_other_program_is_taken_for_studio() {
        let own = std::process::id();
        let args = WorkerArgs {
            pid: own,
            identity: identity(own).unwrap(),
        };
        let told = run_worker(args).unwrap_err().to_string();
        assert!(told.ends_with("is not Roblox Studio"), "{told}");
        assert!(global::is_permanent_apply_error(&told));
    }

    #[test]
    fn a_counter_that_went_on_is_no_news() {
        let dir = crate::tests::support::temp_dir("fps-worker-news");
        let mut backend = FakeBackend::new();
        let mut worker = WorkerState::new(false);
        write_req(&dir, "r1", Action::Unlock);
        assert!(!worker.step_once(&dir, &mut backend, true).unwrap());
        fs::remove_file(dir.join("status.json")).unwrap();
        assert!(!worker.step_once(&dir, &mut backend, true).unwrap());
        assert!(!dir.join("status.json").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_measured_window_is_unlocked_while_anyone_measures_and_keeps_the_chosen_mode() {
        let dir = crate::tests::support::temp_dir("fps-worker-lift");
        let mut backend = FakeBackend::new();
        let mut worker = WorkerState::new(false);
        let hold = || {
            let lock = open_lock(&dir.join(LIFT_LOCK)).unwrap();
            lock.lock_shared().unwrap();
            lock
        };
        let mut step = |request: Option<(&str, Action)>| {
            if let Some((id, action)) = request {
                write_req(&dir, id, action);
            }
            let ended = worker.step_once(&dir, &mut backend, true).unwrap();
            let status = read_reply(&dir).status;
            (status.unlocked, status.mode, ended)
        };
        let says = |unlocked, mode: &str, ended| (unlocked, mode.to_string(), ended);
        let (first, second) = (hold(), hold());
        let asked = Some(("r7", Action::Status));
        assert_eq!(step(asked), says(true, "default", false));
        drop(first);
        assert_eq!(step(None), says(true, "default", false));
        let asked = Some(("r8", Action::Default));
        assert_eq!(step(asked), says(true, "default", false));
        let asked = Some(("r9", Action::Unlock));
        assert_eq!(step(asked), says(true, "unlock", false));
        drop(second);
        assert_eq!(step(None), says(true, "unlock", false));
        let third = hold();
        let asked = Some(("r10", Action::Default));
        assert_eq!(step(asked), says(true, "default", false));
        drop(third);
        // On Unix a child that another test starts holds the lock until it runs.
        let ended = (0..200).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            step(None) == says(false, "default", true)
        });
        assert!(ended);

        write_req(&dir, "r11", Action::Unlock);
        let mut passing = WorkerState::new(true);
        assert!(passing.step_once(&dir, &mut backend, true).unwrap());
        assert!(!backend.unlocked);

        write_req(&dir, "r12", Action::Cap(30));
        let mut worker = WorkerState::new(false);
        let mut capped = || {
            assert!(!worker.step_once(&dir, &mut backend, true).unwrap());
            let status = read_reply(&dir).status;
            assert_eq!((&status.mode[..], status.cap), ("cap", 30));
            *backend.calls.last().unwrap()
        };
        assert_eq!(capped(), Action::Cap(30));
        let fourth = hold();
        assert_eq!(capped(), Action::Cap(30), "what is measured stays at it");
        write_req(&dir, "r13", Action::Status);
        assert_eq!(capped(), Action::Cap(30));
        drop(fourth);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_stale_state_dirs_removes_exited_and_keeps_live_and_global() {
        let root = crate::tests::support::temp_dir("fps-prune");
        let live_dir = state_dir_in(&root, 100, "live-ident");
        let dead_dir = state_dir_in(&root, 200, "dead-ident");
        let reused_pid_dir = state_dir_in(&root, 100, "old-ident");
        let global_dir = root.join("global");
        for d in [&live_dir, &dead_dir, &reused_pid_dir, &global_dir] {
            fs::create_dir_all(d).unwrap();
        }
        let running = |pid| (pid == 100).then(|| "live-ident".to_string());
        prune_stale_state_dirs_in(&root, Duration::from_secs(60), running);
        assert!(dead_dir.exists());
        prune_stale_state_dirs_in(&root, Duration::ZERO, running);
        assert!(live_dir.exists());
        assert!(global_dir.exists());
        assert!(!dead_dir.exists());
        assert!(!reused_pid_dir.exists());
        let _ = fs::remove_dir_all(&root);
    }
}
