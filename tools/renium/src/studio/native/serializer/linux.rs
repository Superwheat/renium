//! The native operations on Linux. Studio is the Windows program there and runs
//! in Wine, so the Windows Renium does them: one for each Studio, in the Wine
//! and the sandbox of that Studio, for as long as both of them run. Every
//! operation here is passed on to it.
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::gamepad::{
    GamepadAction, GamepadInitialState, GamepadSessionReady, GamepadStateReport, NativeInput,
};
use super::probes::NativeOperation;
use super::types::{NativeCapture, NativeReadReceipt};
use super::wire::{self, GREETING, Parts, Problem};
use super::{
    NativeCaptureRoot, NativeInstances, NativeOperationUnavailable, PackageAction,
    PackageActionResult, PackageTarget, StudioActionOutcome,
};
use crate::editor::types::EditorNativeReplacement;
use crate::project::workflows::vinegar::wine_path;
use crate::studio::film::{Clock, Kind};
use crate::studio::headless::SESSION_VARIABLE;
use crate::studio::input::{Frame, Place};
use crate::studio::native::capture::CaptureUnavailable;
use crate::studio::native::field_batch::{NativeField, NativeFieldValue, NativePropertyPath};
use crate::studio::native::snapshot::{NativeSnapshot, temporary_output_path};
use crate::studio::sound::{self, AudioPacket, TapState};
use crate::system::LockRecover;
use crate::system::files::{came_at, unless_gone};

/// The Windows Renium, beside this one in the package.
const PROGRAM: &str = "renium.exe";
/// Where a copy of it stands for Wine, which does not see the package from
/// within a sandbox.
const FOLDER: &str = "drive_c/ProgramData/Renium";
/// Wine keeps the address of its system calls here for the programs it runs.
/// They lie in the `ntdll.so` of the process, at a place of its own.
const LIBRARY: &str = "/ntdll.so";
/// Wine leaves this in the environment of its second start.
const STARTED_AGAIN: &[u8] = b"WINELOADERNOEXEC";
const START_LIMIT: Duration = Duration::from_secs(30);
const RETRY_AFTER: Duration = Duration::from_secs(5);
const PIPE_BYTES: libc::c_int = 1 << 20;

type Answers = mpsc::Receiver<Parts>;
type Lines = HashMap<u32, mpsc::Sender<Parts>>;

struct Line {
    id: u32,
    answers: Answers,
}

struct Host {
    requests: Mutex<ChildStdin>,
    /// Who waits for an answer, and nothing once the helper has ended.
    lines: Arc<Mutex<Option<Lines>>>,
    next: AtomicU32,
    /// Lines on which nothing is kept, for the calls that keep nothing.
    free: Mutex<Vec<Line>>,
    folder: PathBuf,
}

/// One Studio, and why it has no helper and until when that stands if its
/// helper did not start.
type Studio = Mutex<Option<std::result::Result<Arc<Host>, (String, Instant)>>>;

/// A Studio by its process and when that started.
type Known = ((u32, String), Arc<Studio>);

static STUDIOS: Mutex<Vec<Known>> = Mutex::new(Vec::new());

fn ended() -> anyhow::Error {
    unavailable("The helper in Studio's Wine ended before it answered".into())
}

fn unavailable(reason: String) -> anyhow::Error {
    NativeOperationUnavailable(reason).into()
}

fn host(pid: u32) -> Result<Arc<Host>> {
    let started = crate::app::update::process_start_identity;
    let identity = started(pid).ok_or_else(|| unavailable("Studio has ended".into()))?;
    let key = (pid, identity);
    let studio = {
        let mut studios = STUDIOS.lock_recover();
        match studios.iter().find(|(known, _)| *known == key) {
            Some((_, studio)) => Arc::clone(studio),
            None => {
                studios.retain(|((pid, identity), _)| started(*pid).as_ref() == Some(identity));
                studios.push((key, Arc::default()));
                Arc::clone(&studios[studios.len() - 1].1)
            }
        }
    };
    let mut state = studio.lock_recover();
    match &*state {
        Some(Ok(host)) if host.lines.lock_recover().is_some() => return Ok(Arc::clone(host)),
        Some(Err((reason, until))) if Instant::now() < *until => {
            return Err(unavailable(reason.clone()));
        }
        _ => {}
    }
    let begun = Instant::now();
    let started = Host::start(pid).map_err(|error| format!("{error:#}"));
    let known =
        matches!((&*state, &started), (Some(Err((known, _))), Err(reason)) if known == reason);
    let runs = || fs::read_link(format!("/proc/{pid}/exe")).is_ok();
    if let Err(reason) = &started
        && !known
        && runs()
    {
        crate::app::output::log_global(
            2,
            format_args!(
                "[renium] warning: Renium reaches this Studio through its plugin alone, which is slower and leaves protected properties out: {reason}"
            ),
        );
    }
    // A start that takes long to fail is tried again after longer.
    let until = Instant::now() + RETRY_AFTER.max(begun.elapsed() * 20);
    let started = started.map(Arc::new).map_err(|reason| (reason, until));
    *state = Some(started.clone());
    started.map_err(|(reason, _)| unavailable(reason))
}

/// How a Studio was started: the program that is Wine, with its environment.
struct Wine {
    loader: PathBuf,
    environment: Vec<(OsString, OsString)>,
    prefix: PathBuf,
    started_again: bool,
}

impl Wine {
    fn of(pid: u32) -> Result<Self> {
        let process = PathBuf::from(format!("/proc/{pid}"));
        let loader = fs::read_link(process.join("exe")).context("Studio cannot be read")?;
        let loader = loader.as_os_str().as_bytes();
        let loader = loader.strip_suffix(b"-preloader").unwrap_or(loader);
        let name = loader.rsplit(|byte| *byte == b'/').next();
        anyhow::ensure!(
            name.is_some_and(|name| name.starts_with(b"wine")),
            "Studio runs without Wine"
        );
        let block = fs::read(process.join("environ")).context("Studio cannot be read")?;
        let mut entries = block.split(|byte| *byte == 0);
        let started_again = entries.any(|entry| entry.starts_with(STARTED_AGAIN));
        let environment = block
            .split(|byte| *byte == 0)
            .filter_map(|entry| {
                let at = entry.iter().position(|byte| *byte == b'=')?;
                let [name, value] = [&entry[..at], &entry[at + 1..]].map(OsStr::from_bytes);
                Some((name.to_owned(), value.to_owned()))
            })
            .map(|(name, value)| match name == SESSION_VARIABLE {
                true => (name, wine_path(&value)),
                false => (name, value),
            })
            // What Wine left there for this one process, and what is Renium's.
            .filter(|(name, _)| {
                let own = [STARTED_AGAIN, b"WINEPRELOADRESERVE", b"WINESERVERSOCKET"];
                let bytes = name.as_bytes();
                name == SESSION_VARIABLE || !bytes.starts_with(b"RENIUM_") && !own.contains(&bytes)
            })
            .collect::<Vec<_>>();
        let value = |wanted: &str| {
            let found = environment.iter().find(|(name, _)| name == wanted);
            found.map(|(_, value)| PathBuf::from(value))
        };
        let prefix = value("WINEPREFIX")
            .or_else(|| Some(value("HOME")?.join(".wine")))
            .context("Studio runs in no Wine prefix")?;
        Ok(Self {
            loader: OsStr::from_bytes(loader).into(),
            environment,
            prefix,
            started_again,
        })
    }

    /// Wine starts itself a second time and loads its library anew.
    fn once_started_again(pid: u32) -> Result<Self> {
        let started = Instant::now();
        loop {
            let wine = Self::of(pid)?;
            if wine.started_again || started.elapsed() > START_LIMIT {
                return Ok(wine);
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// The Windows Renium in the Wine of Studio, in the sandbox that runs it.
    fn command(&self, pid: u32) -> Result<Command> {
        let space = |process: &str, kind: &str| fs::read_link(format!("/proc/{process}/ns/{kind}"));
        let own = |kind| space(&pid.to_string(), kind).ok() == space("self", kind).ok();
        let mut command = if own("mnt") {
            Command::new(&self.loader)
        } else {
            let path = std::env::var_os("PATH").unwrap_or_default();
            let enter = crate::project::workflows::find_command_in(&path, "nsenter")
                .context("`nsenter`, a part of util-linux, is missing")?;
            let mut command = Command::new(enter);
            command.args(["--target", &pid.to_string(), "--mount"]);
            if !own("pid") {
                command.arg("--pid");
            }
            if !own("user") {
                command.args(["--user", "--preserve-credentials"]);
            }
            command.arg(&self.loader);
            command
        };
        let own = std::env::vars_os().filter(|(name, _)| {
            name.as_bytes().starts_with(b"RENIUM_") && name != "RENIUM_AGENT_CLI"
        });
        command
            .env_clear()
            .envs(self.environment.iter().cloned())
            .envs(own)
            .env("WINEDEBUG", "-all")
            .current_dir("/")
            .process_group(0);
        Ok(command)
    }
}

/// A command in the Wine of the Studio `pid`, which takes its Windows program
/// as the first argument.
pub(crate) fn wine_command(pid: u32) -> Result<Command> {
    Wine::once_started_again(pid)?.command(pid)
}

/// What to say when Wine's server for this Studio hangs. One that works greets
/// at once whoever connects to it.
pub(crate) fn wine_stands(pid: u32) -> Option<String> {
    const GREETING_LIMIT_MS: libc::c_int = 2_000;
    let prefix = Wine::of(pid).ok()?.prefix;
    let prefix = fs::metadata(format!("/proc/{pid}/root{}", prefix.display())).ok()?;
    let folder = format!("server-{:x}-{:x}", prefix.dev(), prefix.ino());
    let server = fs::read_dir("/proc").ok()?.flatten().find(|process| {
        fs::read_link(process.path().join("cwd")).is_ok_and(|current| current.ends_with(&folder))
    })?;
    let path = server.path().join("cwd/socket");
    // SAFETY: the address is a zeroed `sockaddr_un` with a path shorter than
    // its room, and the socket is open until `line` goes.
    let greets = unsafe {
        let mut address: libc::sockaddr_un = std::mem::zeroed();
        address.sun_family = libc::AF_UNIX as libc::sa_family_t;
        for (to, from) in address.sun_path.iter_mut().zip(path.as_os_str().as_bytes()) {
            *to = *from as libc::c_char;
        }
        let kind = libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC;
        let line = libc::socket(libc::AF_UNIX, kind, 0);
        if line < 0 {
            return None;
        }
        let line = OwnedFd::from_raw_fd(line);
        let size = size_of::<libc::sockaddr_un>() as libc::socklen_t;
        if libc::connect(line.as_raw_fd(), (&raw const address).cast(), size) == 0 {
            let mut greeting = libc::pollfd {
                fd: line.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            libc::poll(&raw mut greeting, 1, GREETING_LIMIT_MS) != 0
        } else {
            // So many wait for it already that nobody else fits.
            std::io::Error::last_os_error().kind() != std::io::ErrorKind::WouldBlock
        }
    };
    (!greets).then(|| {
        format!(
            "Wine's server (pid {}) hangs, and with it every Studio it runs. Close each without saving with `rbx sx --terminate`, then `rbx so` starts Wine anew",
            server.file_name().display()
        )
    })
}

/// The Windows Renium of this version: beside the program `own`, or in the
/// installation at `installed`, since Rokit and Aftman take the Linux program
/// alone out of the package.
fn packaged_program(own: &Path, installed: Option<&Path>) -> Result<PathBuf> {
    use crate::app::build::VERSION;
    use crate::project::workflows::agent_instruction_version;

    let beside = own.with_file_name(PROGRAM);
    if beside.is_file() {
        return Ok(beside);
    }
    let is_this_version = |root: &&Path| {
        fs::read_to_string(root.join("renium-agents.md"))
            .is_ok_and(|notes| agent_instruction_version(&notes) == Some(VERSION))
    };
    if let Some(program) = installed
        .filter(is_this_version)
        .map(|root| root.join(PROGRAM))
        .filter(|program| program.is_file())
    {
        return Ok(program);
    }
    let missing = beside.display();
    match crate::app::update::tool_manager() {
        Some((manager, _)) => bail!(
            "{missing} is missing, as {manager} installs the Linux program alone: also install Renium {VERSION} with the install.sh of its release"
        ),
        None => bail!("{missing} is missing; run `rbx upd apply`"),
    }
}

/// Puts the Windows Renium of this version where Wine starts it from.
fn place_program(folder: &Path) -> Result<()> {
    // Two windows of a test can ask for it at the same moment.
    static PLACING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = PLACING.lock();
    let own = packaged_program(
        &crate::system::files::resolved_current_executable()?,
        crate::app::update::installer_core_root().as_deref(),
    )?;
    place(&own, folder)
}

fn place(own: &Path, folder: &Path) -> Result<()> {
    let packaged =
        fs::metadata(own).with_context(|| format!("{} cannot be read", own.display()))?;
    let placed = folder.join(PROGRAM);
    let made = came_at(&packaged)?;
    let is_placed = || {
        fs::metadata(&placed).is_ok_and(|file| {
            file.len() == packaged.len() && file.modified().is_ok_and(|time| time == made)
        })
    };
    if is_placed() {
        return Ok(());
    }
    let copy = || -> std::io::Result<()> {
        fs::create_dir_all(folder)?;
        // Studios of one Wine share the folder.
        let turn = fs::File::open(folder)?;
        turn.lock()?;
        if is_placed() {
            return Ok(());
        }
        let part = folder.join(format!("{PROGRAM}.part"));
        // A package may be read-only, and a copy made with its permissions is too.
        unless_gone(fs::remove_file(&part))?;
        let mut copy = fs::File::create_new(&part)?;
        std::io::copy(&mut fs::File::open(own)?, &mut copy)?;
        copy.set_modified(made)?;
        fs::rename(&part, &placed)
    };
    copy().with_context(|| format!("{} cannot be written", placed.display()))
}

/// Where the process has the library that Wine's system calls go to. A Studio
/// that only starts loads it first of all.
fn library_range(pid: u32) -> Result<String> {
    let started = Instant::now();
    loop {
        let maps =
            fs::read_to_string(format!("/proc/{pid}/maps")).context("Studio cannot be read")?;
        let mut parts = maps
            .lines()
            .filter(|line| line.ends_with(LIBRARY))
            .filter_map(|line| line.split_whitespace().next()?.split_once('-'));
        if let Some((start, end)) = parts.next() {
            let end = parts.next_back().map_or(end, |(_, end)| end);
            return Ok(format!("{start}-{end}"));
        }
        anyhow::ensure!(
            started.elapsed() < START_LIMIT,
            "Wine has not loaded its library in Studio"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

impl Host {
    fn start(pid: u32) -> Result<Self> {
        let wine = Wine::once_started_again(pid)?;
        if let Some(stands) = wine_stands(pid) {
            anyhow::bail!("{stands}");
        }
        let range = library_range(pid)?;
        let inside = wine.prefix.strip_prefix("/").unwrap_or(&wine.prefix);
        let folder = PathBuf::from(format!("/proc/{pid}/root"))
            .join(inside)
            .join(FOLDER);
        place_program(&folder)?;
        let mut helper = wine
            .command(pid)?
            .arg(wine.prefix.join(FOLDER).join(PROGRAM))
            .args([wire::COMMAND, &range])
            .args(crate::app::profile::enabled().then_some(wire::LOGS))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("Wine did not start")?;
        let requests = helper
            .stdin
            .take()
            .context("The helper takes no requests")?;
        let answers = helper
            .stdout
            .take()
            .context("The helper gives no answers")?;
        for pipe in [requests.as_raw_fd(), answers.as_raw_fd()] {
            // SAFETY: the pipe is open, and one that stays small only is slower.
            unsafe { libc::fcntl(pipe, libc::F_SETPIPE_SZ, PIPE_BYTES) };
        }
        let group = helper.id();
        let (words, said) = mpsc::channel();
        thread::spawn({
            let errors = helper.stderr.take();
            move || words.send(last_words(pid, errors.into_iter().map(BufReader::new)))
        });
        let (sender, greeting) = mpsc::channel();
        let lines = Arc::new(Mutex::new(Some(HashMap::from([(GREETING, sender)]))));
        thread::spawn({
            let lines = Arc::clone(&lines);
            move || distribute(helper, answers, &lines)
        });
        let host = Self {
            requests: Mutex::new(requests),
            lines,
            next: AtomicU32::new(GREETING + 1),
            free: Mutex::default(),
            folder,
        };
        match greeting.recv_timeout(START_LIMIT) {
            Ok(parts) => match answered::<()>(parts) {
                Err(_) if crate::project::workflows::vinegar::served_elsewhere(pid) => {
                    anyhow::bail!(
                        "its Wine belongs to the sandbox of a Studio that was closed before. Close every Studio, then open the place with `rbx so`"
                    )
                }
                greeting => greeting.map(|_| host),
            },
            Err(mpsc::RecvTimeoutError::Timeout) => {
                end_group(group);
                anyhow::bail!("Wine did not start it within {} s", START_LIMIT.as_secs())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let said = said.recv_timeout(Duration::from_secs(2)).ok().flatten();
                anyhow::bail!("{}", said.unwrap_or_else(|| "Wine ended it at once".into()))
            }
        }
    }

    fn open(&self) -> Line {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (sender, answers) = mpsc::channel();
        if let Some(lines) = self.lines.lock_recover().as_mut() {
            lines.insert(id, sender);
        }
        Line { id, answers }
    }

    fn send(&self, line: u32, parts: &[&[u8]]) -> Result<()> {
        wire::send(&mut *self.requests.lock_recover(), line, parts).map_err(|_| ended())
    }

    fn ask<T: DeserializeOwned>(
        &self,
        line: &Line,
        name: &str,
        arguments: &impl Serialize,
        blobs: &[&[u8]],
    ) -> Result<(T, Parts)> {
        let arguments = wire::encode(arguments)?;
        let request = [&[name.as_bytes(), &arguments], blobs].concat();
        self.send(line.id, &request)?;
        answered(line.answers.recv().map_err(|_| ended())?)
    }
}

/// Ends the helper together with the program that brought it into the sandbox.
fn end_group(helper: u32) {
    // SAFETY: the helper was started as a process group of its own.
    unsafe { libc::kill(-helper.cast_signed(), libc::SIGKILL) };
}

/// Gives every answer to who waits for it, until the helper ends.
fn distribute(mut helper: Child, answers: ChildStdout, lines: &Mutex<Option<Lines>>) {
    let mut answers = BufReader::new(answers);
    while let Ok(Some((line, parts))) = wire::receive(&mut answers) {
        if let Some(waiting) = lines
            .lock_recover()
            .as_ref()
            .and_then(|lines| lines.get(&line))
        {
            let _ = waiting.send(parts);
        }
    }
    lines.lock_recover().take();
    end_group(helper.id());
    let _ = helper.wait();
}

/// Passes on what the helper logs, and tells what was said last beside it.
fn last_words(pid: u32, errors: impl Iterator<Item = impl BufRead>) -> Option<String> {
    let mut last = None;
    let note = |code: Option<u32>| EXIT_CODES.lock_recover().insert(pid, code);
    note(None);
    for line in errors.flat_map(BufRead::lines).map_while(Result::ok) {
        if let Some(code) = line.strip_prefix(wire::ENDED) {
            note(code.trim().parse().ok());
        } else if line.starts_with("[renium]") {
            crate::app::output::log_global(3, format_args!("{line}"));
        } else if !line.trim().is_empty() {
            last = Some(line);
        }
    }
    let mut codes = EXIT_CODES.lock_recover();
    codes.retain(|of, code| *of != pid || code.is_some());
    last
}

fn answered<T: DeserializeOwned>(mut parts: Parts) -> Result<(T, Parts)> {
    anyhow::ensure!(
        !parts.is_empty(),
        "The helper in Studio's Wine answered nothing"
    );
    let answer: std::result::Result<T, Problem> = wire::decode(&parts.remove(0))?;
    Ok((answer?, parts))
}

fn pass_on<T: DeserializeOwned>(
    pid: u32,
    name: &str,
    arguments: &impl Serialize,
    blobs: &[&[u8]],
) -> Result<(T, Parts)> {
    let _profile = crate::app::profile::span(&format!("{name} in Studio's Wine"));
    let host = host(pid)?;
    let free = host.free.lock_recover().pop();
    let line = free.unwrap_or_else(|| host.open());
    let answer = host.ask(&line, name, arguments, blobs);
    host.free.lock_recover().push(line);
    answer
}

macro_rules! passed_on {
    ($($name:ident($($argument:ident: $kind:ty),*) -> $answer:ty = $($windows:ident)::+;)*) => {$(
        pub(crate) fn $name(pid: u32, $($argument: $kind),*) -> Result<$answer> {
            pass_on(pid, stringify!($name), &($($argument,)*), &[]).map(|(answer, _)| answer)
        }
    )*};
}
wire::calls!(passed_on);

/// The codes that Studios in Wine ended with, none while the helper that will
/// tell it runs.
static EXIT_CODES: Mutex<BTreeMap<u32, Option<u32>>> = Mutex::new(BTreeMap::new());

pub(crate) fn exit_code(pid: u32) -> Option<u32> {
    EXIT_CODES.lock_recover().get(&pid).copied()?
}

/// Lets the helper of a Studio that has ended tell its code, which takes it a
/// few milliseconds.
pub(crate) fn await_exit_code(pid: u32) {
    let since = Instant::now();
    let is_awaited = || EXIT_CODES.lock_recover().get(&pid) == Some(&None);
    while is_awaited() && since.elapsed() < Duration::from_millis(300) {
        thread::sleep(Duration::from_millis(5));
    }
}

/// The Studios whose helper runs.
fn served() -> Vec<u32> {
    let studios = STUDIOS.lock_recover();
    let runs = |studio: &Studio| {
        let state = studio.try_lock();
        state.is_ok_and(
            |state| matches!(&*state, Some(Ok(host)) if host.lines.lock_recover().is_some()),
        )
    };
    let served = studios.iter().filter(|(_, studio)| runs(studio));
    served.map(|((pid, _), _)| *pid).collect()
}

/// What the helper of this Studio found out about it.
pub(super) fn known(pid: u32) -> Option<Value> {
    served().contains(&pid).then(|| evidence(pid).ok())?
}

/// What `hang_box::stands` tells of a Studio in Wine.
pub(crate) fn hang_box_stands(pid: u32, stop: bool) -> bool {
    served().contains(&pid) && hang_box(pid, stop).unwrap_or_default()
}

type Played = std::result::Result<GamepadStateReport, (usize, Problem)>;

pub(crate) fn execute_gamepad_actions(
    pid: u32,
    runtime: &str,
    actions: &[(usize, GamepadAction)],
) -> std::result::Result<GamepadStateReport, (usize, anyhow::Error)> {
    let first = actions.first().map_or(0, |(step, _)| *step);
    let played = play_gamepad(pid, runtime, actions).map_err(|error| (first, error))?;
    played.map_err(|(step, problem)| (step, problem.into()))
}

pub(crate) fn prune_gamepad_sessions(active: &[String]) {
    for pid in served() {
        let _ = prune_gamepads(pid, active);
    }
}

pub(crate) fn disconnect_gamepad_runtimes(runtimes: &[String]) {
    for pid in served() {
        let _ = disconnect_gamepads(pid, runtimes);
    }
}

pub(crate) fn release_native_inputs(runtime: &str) {
    for pid in served() {
        let _ = release_inputs(pid, runtime);
    }
}

/// Judges a Studio's files in the Wine of one that is open, sooner in one whose
/// helper runs.
pub(super) fn probe_file(studio: &Path, operation: NativeOperation) -> Result<Value> {
    probe_studio_file(open_studio()?, &seen_by_wine(studio), operation)
}

pub(super) fn file_build_number(studio: &Path) -> Result<u32> {
    studio_file_build(open_studio()?, &seen_by_wine(studio))
}

fn open_studio() -> Result<u32> {
    let others = || crate::project::workflows::vinegar::studios().into_iter();
    (served().first().copied())
        .or_else(|| others().map(|(pid, _)| pid).next())
        .context("Studio's files are judged in the Wine of an open Studio; open one first")
}

fn seen_by_wine(file: &Path) -> PathBuf {
    wine_path(file.as_os_str()).into()
}

pub(crate) fn studio_post(
    pid: u32,
    _title: &str,
    (url, content_type): (&str, &str),
    body: &[u8],
    declared: &Value,
) -> Result<Value> {
    let arguments = (url, content_type, declared);
    pass_on(pid, "studio_post", &arguments, &[body]).map(|(answer, _)| answer)
}

/// Studio writes the file for Wine first: a sandbox does not see every folder.
fn write_snapshot(
    pid: u32,
    title: &str,
    service: Option<&str>,
    output: &Path,
) -> Result<NativeSnapshot> {
    let folder = host(pid)?.folder.clone();
    let name = format!("snapshot-{}.rbxl", crate::app::timing::current_millis());
    let arguments = (title, service, &name);
    let written = folder.join(&name);
    let _removed = crate::system::files::OnDrop::new(|| {
        let _ = fs::remove_file(&written);
    });
    let (snapshot, _) = pass_on(pid, "write_snapshot", &arguments, &[])?;
    let part = temporary_output_path(output, pid)?;
    fs::copy(&written, &part)
        .and_then(|_| fs::rename(&part, output))
        .with_context(|| format!("Could not write {}", output.display()))?;
    Ok(snapshot)
}

pub(crate) fn write_live_place(pid: u32, title: &str, output: &Path) -> Result<NativeSnapshot> {
    write_snapshot(pid, title, None, output)
}

pub(crate) fn write_live_service(
    pid: u32,
    title: &str,
    service: &str,
    output: &Path,
) -> Result<NativeSnapshot> {
    write_snapshot(pid, title, Some(service), output)
}

/// A capture only reads, so whatever keeps one from arriving leaves the way
/// through the plugin.
fn captured<T: DeserializeOwned>(
    pid: u32,
    name: &str,
    arguments: &impl Serialize,
) -> Result<(T, Parts)> {
    pass_on(pid, name, arguments, &[]).map_err(|error| {
        if error.is::<CaptureUnavailable>() {
            return error;
        }
        CaptureUnavailable {
            attempts: 1,
            reason: format!("{error:#}"),
        }
        .into()
    })
}

pub(crate) fn capture_live_services(
    pid: u32,
    title: &str,
    services: &[String],
    timeout: Duration,
) -> Result<NativeCapture> {
    let (attempts, blobs) = captured(pid, "capture_live_services", &(title, services, timeout))?;
    let [bytes, identities] =
        <[Vec<u8>; 2]>::try_from(blobs).map_err(|_| anyhow::anyhow!("A capture came in part"))?;
    Ok(NativeCapture {
        attempts,
        bytes,
        identities,
    })
}

pub(crate) fn capture_live_instances(
    pid: u32,
    title: &str,
    roots: &[NativeCaptureRoot<'_>],
    timeout: Duration,
) -> Result<NativeInstances> {
    let roots = roots
        .iter()
        .map(|root| (root.segments, root.ordinals, root.expected_debug_id));
    let arguments = (title, roots.collect::<Vec<_>>(), timeout);
    let (identities, mut blobs) = captured(pid, "capture_live_instances", &arguments)?;
    Ok(NativeInstances {
        bytes: blobs.pop().context("A capture came in part")?,
        identities,
    })
}

pub(crate) fn read_service_payload(
    pid: u32,
    title: &str,
    bytes: &[u8],
    replacement: &EditorNativeReplacement,
    held: &Value,
    timeout: Duration,
    invoked: &mut bool,
) -> Result<NativeReadReceipt> {
    let batches = replacement.batches.iter().map(|batch| &batch.bytes);
    let batches = batches.collect::<Vec<_>>();
    let arguments = (title, &replacement.plan, batches, held, timeout);
    host(pid)?;
    // Until an answer says otherwise, Studio may be reading what it was given.
    *invoked = true;
    let ((started, receipt), mut blobs) = pass_on::<(
        bool,
        std::result::Result<NativeReadReceipt, Problem>,
    )>(pid, "read_service_payload", &arguments, &[bytes])?;
    *invoked = started;
    let mut receipt = receipt?;
    receipt.created = blobs.pop().unwrap_or_default();
    Ok(receipt)
}

/// A line of its own, whose thread keeps what later calls on it use.
struct Desk {
    host: Arc<Host>,
    id: u32,
    line: Mutex<Line>,
    next: AtomicU32,
}

impl Desk {
    fn open(pid: u32) -> Result<Arc<Self>> {
        let host = host(pid)?;
        let line = host.open();
        Ok(Arc::new(Self {
            host,
            id: line.id,
            line: Mutex::new(line),
            next: AtomicU32::new(0),
        }))
    }

    fn ask<T: DeserializeOwned>(
        &self,
        name: &str,
        arguments: &impl Serialize,
        blobs: &[&[u8]],
    ) -> Result<T> {
        let _profile = crate::app::profile::span(&format!("{name} in Studio's Wine"));
        let line = self.line.lock_recover();
        self.host
            .ask(&line, name, arguments, blobs)
            .map(|(answer, _)| answer)
    }

    /// Prepares something that stays with the helper, under the returned name.
    fn prepare<T: DeserializeOwned>(
        self: &Arc<Self>,
        name: &str,
        arguments: impl Serialize,
    ) -> Result<(Kept, T)> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let answer = self.ask(name, &(id, arguments), &[])?;
        let desk = Arc::clone(self);
        Ok((Kept { desk, id }, answer))
    }
}

impl Drop for Desk {
    fn drop(&mut self) {
        if let Some(lines) = self.host.lines.lock_recover().as_mut() {
            lines.remove(&self.id);
        }
        let _ = self.host.send(self.id, &[]);
    }
}

/// Something prepared that the helper keeps for as long as this lives.
struct Kept {
    desk: Arc<Desk>,
    id: u32,
}

impl Kept {
    fn ask<T: DeserializeOwned>(&self, name: &str, arguments: impl Serialize) -> Result<T> {
        self.desk.ask(name, &(self.id, arguments), &[])
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        if let Ok(id) = wire::encode(&self.id) {
            let _ = self.desk.host.send(self.desk.id, &[b"drop", &id]);
        }
    }
}

pub(crate) struct NativeProperty {
    pub(crate) class_name: String,
    pub(crate) instance_id: String,
    kept: Kept,
}

impl NativeProperty {
    fn new((kept, (class_name, instance_id)): (Kept, (String, String))) -> Self {
        Self {
            class_name,
            instance_id,
            kept,
        }
    }

    pub(crate) fn prepare_function(
        &mut self,
        _pid: u32,
        title: &str,
        name: &str,
        arguments: &[Value],
    ) -> Result<()> {
        self.kept.ask("property.function", (title, name, arguments))
    }

    pub(crate) fn call_function_answer(&mut self, timeout: Duration) -> Result<Value> {
        self.kept.ask("property.call", timeout)
    }

    pub(crate) fn ensure_writable(&self) -> Result<()> {
        self.kept.ask("property.writable", ())
    }

    pub(crate) fn remaining(&self) -> Result<Duration> {
        self.kept.ask("property.remaining", ())
    }

    pub(crate) fn read(&mut self) -> Result<String> {
        self.kept.ask("property.read", ())
    }

    pub(crate) fn write(&mut self, text: &str) -> Result<String> {
        self.kept.ask("property.write", text)
    }
}

pub(crate) fn prepare_property(
    pid: u32,
    title: &str,
    segments: &[String],
    ordinals: &[usize],
    property: &str,
    timeout: Duration,
) -> Result<NativeProperty> {
    let arguments = (title, segments, ordinals, property, timeout);
    Desk::open(pid)?
        .prepare("property", arguments)
        .map(NativeProperty::new)
}

pub(crate) struct NativeTerrain {
    fingerprint: Cell<String>,
    kept: Kept,
}

impl NativeTerrain {
    fn new((kept, fingerprint): (Kept, String)) -> Self {
        Self {
            fingerprint: Cell::new(fingerprint),
            kept,
        }
    }

    pub(crate) fn fingerprint(&self) -> String {
        let fingerprint = self.fingerprint.take();
        self.fingerprint.set(fingerprint.clone());
        fingerprint
    }

    pub(crate) fn expect(&mut self, encoded: &str) -> Result<()> {
        self.fingerprint = Cell::new(self.kept.ask("terrain.expect", encoded)?);
        Ok(())
    }

    pub(crate) fn lock_baseline(&mut self, token: &str) -> Result<()> {
        self.fingerprint = Cell::new(self.kept.ask("terrain.lock", token)?);
        Ok(())
    }

    fn send(
        &mut self,
        token: &str,
        smooth: Option<&[u8]>,
        physics: Option<&[u8]>,
        cleared: bool,
    ) -> Result<bool> {
        let arguments = (token, smooth.is_some(), physics.is_some(), cleared);
        let grids = [smooth, physics].into_iter().flatten().collect::<Vec<_>>();
        let (written, fingerprint) =
            self.kept
                .desk
                .ask("terrain.write", &(self.kept.id, arguments), &grids)?;
        self.fingerprint = Cell::new(fingerprint);
        Ok(written)
    }

    pub(crate) fn write(
        &mut self,
        token: &str,
        smooth: Option<&[u8]>,
        physics: Option<&[u8]>,
    ) -> Result<bool> {
        self.send(token, smooth, physics, false)
    }

    pub(crate) fn write_after_clear(
        &mut self,
        token: &str,
        smooth: Option<&[u8]>,
        physics: Option<&[u8]>,
    ) -> Result<bool> {
        self.send(token, smooth, physics, true)
    }
}

pub(crate) fn prepare_terrain(
    pid: u32,
    title: &str,
    path: &[String],
    ordinals: &[usize],
    timeout: Duration,
) -> Result<NativeTerrain> {
    let arguments = (title, path, ordinals, timeout);
    Desk::open(pid)?
        .prepare("terrain", arguments)
        .map(NativeTerrain::new)
}

pub(crate) struct NativePropertyBatch {
    kept: Kept,
}

impl NativePropertyBatch {
    pub(crate) fn new(
        pid: u32,
        title: &str,
        paths: &[NativePropertyPath<'_>],
        timeout: Duration,
    ) -> Result<Self> {
        let paths = paths.iter().map(|path| (path.segments, path.ordinals));
        let paths = paths.collect::<Vec<_>>();
        let (kept, ()) = Desk::open(pid)?.prepare("batch", (title, paths, timeout))?;
        Ok(Self { kept })
    }

    pub(crate) fn prepare_terrain(
        &mut self,
        index: usize,
        title: &str,
        timeout: Duration,
    ) -> Result<NativeTerrain> {
        let arguments = (self.kept.id, index, title, timeout);
        let prepared = self.kept.desk.prepare("batch.terrain", arguments);
        prepared.map(NativeTerrain::new)
    }

    pub(crate) fn register_history_token(
        &mut self,
        pid: u32,
        title: &str,
        token: &str,
        terrain: bool,
    ) -> Result<bool> {
        if super::history_token_registered(pid, token) {
            return Ok(true);
        }
        let hooked = self.kept.ask("batch.history", (title, token, terrain))?;
        if hooked {
            super::finish_register_history(pid, token, terrain, Ok(()))?;
        }
        Ok(hooked)
    }

    pub(crate) fn run_fields(
        &mut self,
        fields: &[NativeField<'_>],
        recording: Option<&str>,
        timeout: Duration,
    ) -> Result<Vec<Result<NativeFieldValue>>> {
        type Values = Vec<std::result::Result<NativeFieldValue, Problem>>;
        let values = self
            .kept
            .ask::<Values>("batch.fields", (fields, recording, timeout))?;
        Ok(values
            .into_iter()
            .map(|value| value.map_err(anyhow::Error::from))
            .collect())
    }
}

/// An observation in Studio, which ends with this, with the helper and with
/// this process.
pub(crate) struct AttributeGuard {
    kept: Option<Kept>,
}

impl AttributeGuard {
    #[cfg(test)]
    pub(crate) fn of_nothing() -> Self {
        Self { kept: None }
    }

    pub(crate) fn finish(&mut self) -> Result<()> {
        self.kept
            .take()
            .map_or(Ok(()), |kept| kept.ask("guard.finish", ()))
    }
}

impl Drop for AttributeGuard {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

fn observe_attributes(
    pid: u32,
    title: &str,
    services: &[String],
    relay_path: Option<&[String]>,
) -> Result<AttributeGuard> {
    let arguments = (title, services, relay_path);
    let (kept, ()) = Desk::open(pid)?.prepare("guard", arguments)?;
    Ok(AttributeGuard { kept: Some(kept) })
}

pub(crate) fn begin_attribute_guard(
    pid: u32,
    title: &str,
    services: &[String],
) -> Result<AttributeGuard> {
    observe_attributes(pid, title, services, None)
}

pub(crate) fn begin_attribute_relay(
    pid: u32,
    title: &str,
    services: &[String],
    relay_path: &[String],
) -> Result<AttributeGuard> {
    observe_attributes(pid, title, services, Some(relay_path))
}

pub(crate) struct PreparedPublishAs {
    pub(crate) window_title: String,
    kept: Kept,
}

impl PreparedPublishAs {
    pub(crate) fn publish(self) -> Result<String> {
        self.kept.ask("publish.run", ())
    }
}

pub(crate) fn prepare_publish_as(
    pid: u32,
    title: &str,
    universe_id: i64,
    place_id: i64,
    is_publish: bool,
) -> Result<PreparedPublishAs> {
    let arguments = (title, universe_id, place_id, is_publish);
    let (kept, window_title) = Desk::open(pid)?.prepare("publish", arguments)?;
    Ok(PreparedPublishAs { window_title, kept })
}

macro_rules! controls {
    ($($name:ident, $prepare:literal, $step:literal, $module:ident;)*) => {$(
        pub(crate) struct $name(Kept);

        impl $name {
            pub(crate) fn open(pid: u32) -> Result<Self> {
                let (kept, ()) = Desk::open(pid)?.prepare($prepare, ())?;
                Ok(Self(kept))
            }

            pub(crate) fn step(
                &self,
                action: crate::studio::$module::Action,
            ) -> Result<crate::studio::$module::Status> {
                self.0.ask($step, action)
            }
        }
    )*};
}
/// Studio plays on behind other windows while this lives.
pub(crate) struct Heard(#[allow(dead_code)] Kept);

pub(crate) fn hear(pid: u32) -> Result<Heard> {
    let (kept, ()) = Desk::open(pid)?.prepare("heard", ())?;
    Ok(Heard(kept))
}

pub(crate) fn hold_mouse(pid: u32, starts: bool) -> Result<crate::studio::game_mouse::Held> {
    let (kept, told) = Desk::open(pid)?.prepare("mouse", starts)?;
    let _by = Box::new(kept);
    Ok(crate::studio::game_mouse::Held { told, _by })
}

pub(crate) struct AudioTap {
    kept: Kept,
    state: TapState,
}

impl AudioTap {
    pub(crate) fn start(pid: u32) -> Result<Self> {
        let prepared = Desk::open(pid)?.prepare("tap", ());
        let (kept, state) = prepared.map_err(|error| {
            match error.to_string().contains("No active audio output device") {
                true => anyhow::anyhow!("the desktop has no sound server: start PipeWire or PulseAudio, then open Studio again"),
                false => error,
            }
        })?;
        Ok(Self { kept, state })
    }

    pub(crate) fn state(&self) -> TapState {
        self.state
    }

    /// The helper tells how long ago each packet was played: its clock is not
    /// the one here.
    pub(crate) fn drain(&mut self, out: &mut Vec<AudioPacket>) {
        let drained = self
            .kept
            .ask::<(TapState, Vec<AudioPacket>)>("tap.drain", ());
        let Ok((state, packets)) = drained else {
            self.state.active = false;
            return;
        };
        let now = sound::qpc_now();
        self.state = state;
        out.extend(packets.into_iter().map(|mut packet| {
            packet.qpc_ticks += now;
            packet
        }));
    }

    pub(crate) fn stop(&self) {
        let _ = self.kept.ask::<()>("tap.stop", ());
    }

    pub(crate) fn deactivate(&self) {
        self.stop();
    }
}

/// The helper has its own handle on the memory, which Studio opens by name.
pub(crate) struct FilmHook(#[allow(dead_code)] Kept);

impl FilmHook {
    pub(crate) fn start(pid: u32, memory: &str, fps: f64) -> Result<(Self, Clock)> {
        let film = Desk::open(pid)?.prepare("film", (memory, Kind::Film, fps))?;
        let (kept, (ticks, a_second)) = film;
        let clock = Clock {
            ticks,
            a_second,
            now: Instant::now(),
        };
        Ok((Self(kept), clock))
    }

    /// One picture with all its colors goes to `memory`, or none while the
    /// window keeps the one it shows.
    pub(crate) fn single(pid: u32, memory: &str, kind: Kind) -> Result<Self> {
        let (kept, ()) = Desk::open(pid)?.prepare("film", (memory, kind, 0.0))?;
        Ok(Self(kept))
    }
}

controls! {
    FpsControl, "fps", "fps.step", fps;
    AudioControl, "audio", "audio.step", audio;
}

/// The name of something asked, its arguments and how many blobs came along.
#[cfg(test)]
pub(crate) type Asked = (String, Value, usize);

/// Stands in for the helper of the Studio `pid`: one `cat` hands on what it
/// is asked, another one what `said` gives for that. The place it writes is
/// `place`. It ends where something is to go to the address "the end", and
/// tells what it was asked before, and how many lines were closed.
#[cfg(test)]
pub(crate) fn stand_in(
    pid: u32,
    folder: &Path,
    place: Vec<u8>,
    said: impl Fn(&str, &Value, &[Vec<u8>]) -> Value + Send + 'static,
) -> thread::JoinHandle<(Vec<Asked>, usize)> {
    use std::process::Stdio;
    let cat = || {
        let mut cat = Command::new("cat");
        let cat = cat.stdin(Stdio::piped()).stdout(Stdio::piped());
        cat.process_group(0).spawn().unwrap()
    };
    let (mut asked, mut helper) = (cat(), cat());
    let (mut says, answers) = (helper.stdin.take().unwrap(), helper.stdout.take().unwrap());
    let host = Host {
        requests: Mutex::new(asked.stdin.take().unwrap()),
        lines: Arc::new(Mutex::new(Some(Lines::new()))),
        next: AtomicU32::new(GREETING + 1),
        free: Mutex::default(),
        folder: folder.to_owned(),
    };
    let lines = Arc::clone(&host.lines);
    thread::spawn(move || distribute(helper, answers, &lines));
    let started = crate::app::update::process_start_identity(pid).unwrap();
    let studio = Mutex::new(Some(Ok(Arc::new(host))));
    STUDIOS
        .lock_recover()
        .push(((pid, started), Arc::new(studio)));
    let folder = folder.to_owned();
    thread::spawn(move || {
        let (mut all, mut closed) = (Vec::new(), 0);
        let mut heard = asked.stdout.take().unwrap();
        while let Some((line, parts)) = wire::receive(&mut heard).unwrap() {
            let [name, arguments, bytes @ ..] = &parts[..] else {
                closed += 1;
                continue;
            };
            let name = String::from_utf8(name.clone()).unwrap();
            let mut arguments = wire::decode::<Value>(arguments).unwrap();
            if arguments[0] == "the end" {
                break;
            }
            if name == "write_snapshot" {
                fs::write(folder.join(arguments[2].as_str().unwrap()), &place).unwrap();
                arguments[2] = "snapshot.rbxl".into();
            }
            if name != "drop" {
                let said = Ok::<_, Problem>(said(&name, &arguments, bytes));
                wire::send(&mut says, line, &[&wire::encode(&said).unwrap()]).unwrap();
            }
            all.push((name, arguments, bytes.len()));
        }
        asked.kill().unwrap();
        asked.wait().unwrap();
        (all, closed)
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::time::UNIX_EPOCH;

    use serde_json::json;

    use super::*;

    /// A shell stands in for Wine's server and another one for Studio.
    #[test]
    fn a_wine_server_that_greets_nobody_is_told_from_a_studio_that_hangs() {
        use std::os::unix::net::UnixListener;
        use std::process::{Child, Stdio};
        let root = crate::tests::support::temp_dir("wine-stands");
        let prefix = root.join("prefix");
        fs::create_dir(&prefix).unwrap();
        let of = fs::metadata(&prefix).unwrap();
        let folder = root.join(format!("server-{:x}-{:x}", of.dev(), of.ino()));
        fs::create_dir(&folder).unwrap();
        let shell = crate::tests::support::program_dir("wine-stands").join("wine64-preloader");
        // Copied by a process of its own: a program another test starts meanwhile would hold the
        // file open for writing, and the system runs none that is.
        let copied = Command::new("cp").arg("/bin/sh").arg(&shell).status();
        assert!(copied.unwrap().success());
        let wait = |folder: &Path| -> Child {
            let mut waits = Command::new(&shell);
            waits.args(["-c", "read line"]).current_dir(folder);
            let waits = waits.env_clear().env("WINEPREFIX", &prefix);
            let waits = waits.stdin(Stdio::piped()).spawn().unwrap();
            // The system fills this in a moment after the start.
            while fs::read(format!("/proc/{}/environ", waits.id()))
                .unwrap()
                .is_empty()
            {
                thread::yield_now();
            }
            waits
        };
        let mut studio = wait(&root);
        assert_eq!(wine_stands(studio.id()), None, "no server runs");
        let line = UnixListener::bind(folder.join("socket")).unwrap();
        let mut server = wait(&folder);
        let told = wine_stands(studio.id()).expect("the server greets nobody");
        for part in [
            &format!("pid {}", server.id()),
            "hangs",
            "rbx sx --terminate",
        ] {
            assert!(told.contains(part), "{told}");
        }
        let greets = thread::spawn(move || {
            // The first caller is the one that went without a greeting.
            for _ in 0..2 {
                let (mut caller, _) = line.accept().unwrap();
                let _ = std::io::Write::write_all(&mut caller, &[0]);
            }
        });
        assert_eq!(wine_stands(studio.id()), None, "one that greets works");
        greets.join().unwrap();
        for process in [&mut studio, &mut server] {
            process.kill().unwrap();
            process.wait().unwrap();
        }
    }

    fn said(name: &str, arguments: &Value, bytes: &[Vec<u8>]) -> Value {
        let problem =
            |text: &str| json!({ "Err": { "kind": "Other", "text": text, "context": [] } });
        let tap = json!({ "active": true, "dropped": 0, "skipped_unknown": 0, "read_faults": 0 });
        match name {
            "property" => json!(["Part", "0_7"]),
            "property.remaining" => json!({ "secs": 2, "nanos": 0 }),
            "property.read" => json!("4, 1, 2"),
            "property.write" => arguments[1].clone(),
            "property.call" => json!([7]),
            "terrain" | "batch.terrain" => json!("as it was"),
            "terrain.expect" => json!("as it is to be"),
            "terrain.lock" => json!("held"),
            "terrain.write" => json!([true, String::from_utf8_lossy(&bytes.concat())]),
            "batch.history" | "hang_box" | "mouse" => json!(true),
            "batch.fields" => json!([
                { "Ok": { "text": "4, 1, 2", "set": true } },
                problem("Part has no Sise"),
            ]),
            "publish" => json!("Place - Roblox Studio"),
            "publish.run" => json!("published"),
            "fps.step" => json!({
                "mode": "cap", "unlocked": false, "focused": true, "hookInstalled": true, "cap": 60,
            }),
            "audio.step" => json!({
                "mode": "mute", "focused": false, "sessions": 2, "mutedSessions": 2, "pendingRestores": 0,
            }),
            "film" if arguments[1][1] == "Film" => json!([9, 1e7]),
            "studio_post" => json!(String::from_utf8_lossy(&bytes[0])),
            "probe_studio_file" => json!({ "found": 1 }),
            "studio_file_build" => json!(748),
            "write_snapshot" => json!({
                "instance_count": 3, "output_size": 7, "trace_ms": 0.0, "discover_ms": 0.0,
                "helper_ms": 0.0, "invoke_ms": 0.0, "validate_ms": 0.0, "context_ms": 0.0,
                "collect_ms": 0.0, "serialize_ms": 0.0, "write_ms": 0.0, "elapsed_ms": 0.0,
            }),
            "play_gamepad" if arguments[1][0][0] == 5 => {
                let mut failed = problem("no gamepad");
                failed["Err"] = json!([5, failed["Err"]]);
                failed
            }
            "play_gamepad" => json!({
                "Ok": { "slot": "Gamepad1", "held_buttons": ["ButtonA"], "sticks": {}, "triggers": {} },
            }),
            "evidence" => json!({ "build": 748 }),
            "platform_package_action" => json!({
                "action": "desync", "changed": true, "path": "Workspace.Part", "status": "done", "version": 3,
            }),
            "platform_studio_drawn" => {
                json!([{ "widget": "Toolbox", "size": [300.0, 200.0], "objects": [] }])
            }
            "tap" => tap,
            "tap.drain" => json!([tap, [{
                "qpc_ticks": -5, "stream_id": 1, "sample_rate": 48000, "frames": 1, "channels": 2,
                "format": "F32", "silent": false, "payload": [1, 2],
            }]]),
            _ => Value::Null,
        }
    }

    #[test]
    fn what_the_helper_is_asked_and_what_it_answers_arrive() {
        if !crate::tests::support::runs_in_its_own_process(
            "studio::native::serializer::linux::tests::what_the_helper_is_asked_and_what_it_answers_arrive",
        ) {
            return;
        }
        let (pid, second) = (std::process::id(), Duration::from_secs(1));
        let root = crate::tests::support::temp_dir("helper");
        let asked = stand_in(pid, &root, b"a place".to_vec(), said);
        what_was_prepared_is_used_and_let_go(pid, second);
        what_watches_studio_is_started_and_let_go(pid);
        what_keeps_nothing_is_passed_on(pid, second, &root);

        let mut tap = AudioTap::start(pid).unwrap();
        let (before, mut packets) = (sound::qpc_now(), Vec::new());
        tap.drain(&mut packets);
        let played = packets[0].qpc_ticks;
        assert!((before - 5..=sound::qpc_now() - 5).contains(&played));
        tap.deactivate();
        assert!(tap.state().active);

        // The helper ends while it is asked for something.
        let error = studio_post(pid, "Place", ("the end", ""), b"", &json!({})).unwrap_err();
        assert_eq!(error.to_string(), ended().to_string());
        tap.drain(&mut packets);
        assert!(!tap.state().active, "nobody listens any more");
        assert_eq!((packets.len(), known(pid)), (1, None));
        let (all, closed) = asked.join().unwrap();
        assert_eq!(closed, 12, "each line with something prepared but the last");
        let wanted = wire::ASKED.iter().map(|(name, arguments, bytes)| {
            let arguments = serde_json::from_str(arguments).unwrap();
            (name.to_string(), arguments, *bytes)
        });
        for (asked, wanted) in all.iter().zip(wanted) {
            assert_eq!(*asked, wanted);
        }
        assert_eq!(all.len(), wire::ASKED.len());
    }

    fn what_was_prepared_is_used_and_let_go(pid: u32, second: Duration) {
        let path = ["Workspace", "Part"].map(String::from);
        let mut property = prepare_property(pid, "Place", &path, &[1, 2], "Size", second).unwrap();
        assert_eq!(property.class_name, "Part");
        assert_eq!(property.instance_id, "0_7");
        property.ensure_writable().unwrap();
        assert_eq!(property.remaining().unwrap(), 2 * second);
        assert_eq!(property.read().unwrap(), "4, 1, 2");
        assert_eq!(property.write("1, 1, 1").unwrap(), "1, 1, 1");
        let function = property.prepare_function(pid, "Place", "GetMass", &[json!(1)]);
        function.unwrap();
        assert_eq!(property.call_function_answer(second).unwrap(), json!([7]));
        drop(property);

        let mut terrain = prepare_terrain(pid, "Place", &path, &[1, 2], second).unwrap();
        assert_eq!(terrain.fingerprint(), "as it was");
        terrain.expect("voxels").unwrap();
        assert_eq!(terrain.fingerprint(), "as it is to be");
        terrain.lock_baseline("token").unwrap();
        assert_eq!(terrain.fingerprint(), "held");
        assert!(terrain.write("token", Some(b"smooth"), None).unwrap());
        assert_eq!(terrain.fingerprint(), "smooth");
        let both = terrain.write_after_clear("token", Some(b"smooth"), Some(b"+physics"));
        assert!(both.unwrap());
        assert_eq!(terrain.fingerprint(), "smooth+physics");
        drop(terrain);

        let paths = [NativePropertyPath {
            segments: &path,
            ordinals: &[1, 2],
        }];
        let mut batch = NativePropertyBatch::new(pid, "Place", &paths, second).unwrap();
        let terrain = batch.prepare_terrain(0, "Place", second).unwrap();
        assert_eq!(terrain.fingerprint(), "as it was");
        drop(terrain);
        for _ in 0..2 {
            let registered = batch.register_history_token(pid, "Place", "token", true);
            assert!(registered.unwrap(), "asked once, known then");
        }
        let field = NativeField {
            target: 0,
            class: "Part",
            property: "Size",
            text: Some("1, 1, 1"),
        };
        let misspelled = NativeField {
            property: "Sise",
            text: None,
            ..field
        };
        let values = batch.run_fields(&[field, misspelled], Some("token"), second);
        let values = values.unwrap();
        assert!(values[0].as_ref().unwrap().set);
        let error = values[1].as_ref().unwrap_err();
        assert_eq!(error.to_string(), "Part has no Sise");
    }

    fn what_watches_studio_is_started_and_let_go(pid: u32) {
        let path = ["Workspace", "Part"].map(String::from);
        let mut guard = begin_attribute_guard(pid, "Place", &path[..1]).unwrap();
        guard.finish().unwrap();
        drop(guard);
        drop(begin_attribute_relay(pid, "Place", &path[..1], &path).unwrap());

        let prepared = prepare_publish_as(pid, "Place", 11, 12, true).unwrap();
        assert_eq!(prepared.window_title, "Place - Roblox Studio");
        assert_eq!(prepared.publish().unwrap(), "published");

        let fps = FpsControl::open(pid).unwrap();
        let held = fps.step(crate::studio::fps::Action::Cap(60)).unwrap();
        assert_eq!((held.cap, held.hook_installed), (60, true));
        drop(fps);
        let audio = AudioControl::open(pid).unwrap();
        let muted = audio.step(crate::studio::audio::Action::Mute).unwrap();
        assert_eq!((muted.sessions, muted.muted_sessions), (2, 2));
        drop(audio);
        drop(hear(pid).unwrap());
        assert!(hold_mouse(pid, true).unwrap().told);

        let (film, clock) = FilmHook::start(pid, "memory", 60.0).unwrap();
        assert_eq!((clock.ticks, clock.a_second), (9, 1e7));
        drop(film);
        drop(FilmHook::single(pid, "memory", Kind::Whole).unwrap());
    }

    fn what_keeps_nothing_is_passed_on(pid: u32, second: Duration, root: &Path) {
        let to = ("address", "text/plain");
        let posted = studio_post(pid, "Place", to, b"a body", &json!({ "declared": 1 }));
        assert_eq!(posted.unwrap(), json!("a body"));

        let files = root.join("saved");
        let [place, service] = ["place.rbxl", "lighting.rbxl"].map(|name| files.join(name));
        write_live_place(pid, "Place", &place).unwrap();
        let written = write_live_service(pid, "Place", "Lighting", &service).unwrap();
        assert_eq!(written.instance_count, 3);
        for file in [&place, &service] {
            assert_eq!(fs::read(file).unwrap(), b"a place");
        }
        let left = [root, &files].map(|folder| fs::read_dir(folder).unwrap().count());
        assert_eq!(left, [1, 2], "the files written for Wine are gone");

        let studio = Path::new("/studio/RobloxStudioBeta.exe");
        let judged = super::probe_file(studio, NativeOperation::Snapshot).unwrap();
        assert_eq!(judged, json!({ "found": 1 }));
        assert_eq!(file_build_number(studio).unwrap(), 748);

        let button = GamepadAction::Button {
            name: "ButtonA",
            key_code: 1000,
            pressed: true,
        };
        let report = execute_gamepad_actions(pid, "client", &[(4, button)]).ok();
        assert_eq!(report.unwrap().slot, "Gamepad1");
        let (step, error) =
            execute_gamepad_actions(pid, "client", &[(5, GamepadAction::Wait { ms: 5 })])
                .err()
                .unwrap();
        assert_eq!((step, error.to_string().as_str()), (5, "no gamepad"));
        let client = ["client".to_string()];
        prune_gamepad_sessions(&client);
        disconnect_gamepad_runtimes(&client);
        release_native_inputs("client");
        assert!(hang_box_stands(pid, true));
        assert_eq!(known(pid), Some(json!({ "build": 748 })));

        let target = PackageTarget {
            path_segments: vec!["Workspace".into(), "Part".into()],
            path_ordinals: vec![1, 2],
            expected_version: 3,
        };
        let desynced =
            super::super::run_package_action(pid, "Place", &target, PackageAction::Desync, second);
        assert!(desynced.unwrap().changed);
        let drawn = |widgets: &[String]| super::super::studio_drawn(pid, widgets).unwrap();
        assert!(drawn(&[]).is_empty(), "without asking");
        assert_eq!(drawn(&["Toolbox".into()])[0].widget, "Toolbox");
    }

    #[test]
    fn what_the_helper_says_last_and_how_its_studio_ended_are_kept() {
        let (ended, left) = (4_000_000_011, 4_000_000_012);
        let hear = |pid: u32, said: &str| {
            let said = BufReader::new(std::io::Cursor::new(said.to_owned()));
            last_words(pid, std::iter::once(said))
        };
        let said = format!("wine: a fault\n{}3221225477\n\n", wire::ENDED);
        assert_eq!(hear(ended, &said).as_deref(), Some("wine: a fault"));
        assert_eq!(exit_code(ended), Some(0xC000_0005));
        assert_eq!(hear(left, "[renium] it listens\n"), None);
        assert_eq!(exit_code(left), None);
        assert!(!EXIT_CODES.lock_recover().contains_key(&left));
    }

    #[test]
    fn a_capture_that_does_not_arrive_leaves_the_way_through_the_plugin() {
        // This process is no Studio in Wine, so no helper can read it.
        let error = captured::<Value>(std::process::id(), "capture", &())
            .err()
            .unwrap();
        let unavailable = error.downcast_ref::<CaptureUnavailable>().unwrap();
        assert_eq!(unavailable.attempts, 1);
        assert!(!unavailable.reason.is_empty());
    }

    #[test]
    fn a_lone_linux_program_takes_the_windows_one_of_an_installation_of_its_version() {
        let root = crate::tests::support::temp_dir("packaged-program");
        let (alone, installed) = (root.join("tools"), root.join("installed"));
        for folder in [&alone, &installed] {
            fs::create_dir_all(folder).unwrap();
        }
        fs::write(installed.join(PROGRAM), "").unwrap();
        let own = alone.join("renium");
        let notes = |version: &str| {
            let text = format!("<!-- renium-version: {version} -->\n");
            fs::write(installed.join("renium-agents.md"), text).unwrap();
        };
        notes("0.0.1");
        let refused = packaged_program(&own, Some(&installed)).unwrap_err();
        assert!(refused.to_string().contains("renium.exe is missing"));
        notes(crate::app::build::VERSION);
        let found = packaged_program(&own, Some(&installed)).unwrap();
        assert_eq!(found, installed.join(PROGRAM));
        fs::write(alone.join(PROGRAM), "").unwrap();
        let found = packaged_program(&own, Some(&installed)).unwrap();
        assert_eq!(found, alone.join(PROGRAM));
    }

    #[test]
    fn a_read_only_program_of_the_nix_store_is_put_into_the_prefix() {
        let root = crate::tests::support::temp_dir("nix-store");
        let prefix = root.join("prefix");
        fs::create_dir_all(&prefix).unwrap();
        let packaged = |version: &str| {
            let own = root.join(version);
            fs::write(&own, version).unwrap();
            let file = fs::File::options().append(true).open(&own).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(1))
                .unwrap();
            fs::set_permissions(&own, fs::Permissions::from_mode(0o444)).unwrap();
            own
        };
        let placed = prefix.join(PROGRAM);
        // What 0.8.1 left behind there.
        let left = prefix.join(format!("{PROGRAM}.part"));
        fs::copy(packaged("0.8.1"), &left).unwrap();

        let own = packaged("0.8.2");
        // A copy made at once could have the same date by itself.
        thread::sleep(Duration::from_millis(20));
        place(&own, &prefix).unwrap();
        assert_eq!(fs::read(&placed).unwrap(), b"0.8.2");
        assert!(!left.exists());
        let first = fs::metadata(&placed).unwrap();
        assert_ne!(first.mode() & 0o200, 0, "it can be written");
        place(&root.join("0.8.2"), &prefix).unwrap();
        let again = fs::metadata(&placed).unwrap();
        assert_eq!(again.ino(), first.ino(), "it stays while it is the same");

        thread::sleep(Duration::from_millis(20));
        place(&packaged("0.8.3"), &prefix).unwrap();
        assert_eq!(fs::read(&placed).unwrap(), b"0.8.3");
    }
}
