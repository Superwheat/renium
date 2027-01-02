//! Roblox Studio on Linux: Vinegar runs it in Wine, as a command of its own or
//! as the Flatpak.

use std::collections::{BTreeMap, HashSet};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{Context, Result, bail};

use crate::app::mcp::register::toml_header;
use crate::automation::presence::WaitNote;
use crate::studio::headless;
use crate::studio::native::patches;
use crate::system::LockRecover;

const FLATPAK_APP: &str = "org.vinegarhq.Vinegar";
const STUDIO_START_LIMIT: Duration = Duration::from_secs(120);
const REMAINS_LIMIT: Duration = Duration::from_secs(5);
const WINE_END_LIMIT: Duration = Duration::from_secs(3);
const SET_UP: &str = "Waiting for Vinegar, which is still setting up another Studio";

/// The program that starts Studio: `vinegar`, or `flatpak` where that has it.
pub(super) fn launcher(path: &OsStr) -> Result<PathBuf> {
    if let Some(vinegar) = super::find_command_in(path, "vinegar") {
        return Ok(vinegar);
    }
    let has_app = |flatpak: &PathBuf| {
        let info = Command::new(flatpak)
            .args(["info", FLATPAK_APP])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        info.is_ok_and(|status| status.success())
    };
    super::find_command_in(path, "flatpak")
        .filter(has_app)
        .context(format!(
            "Roblox Studio runs on Linux through Vinegar, which is not installed. Install it with `flatpak install flathub {FLATPAK_APP}`, then retry"
        ))
}

/// Starts Studio through Vinegar and tells the pid of Studio itself.
pub(super) fn spawn(launcher: &Path, arguments: &[&OsStr]) -> Result<u32> {
    crate::studio::input::preflight_capture_access()?;
    let kind = usize::from(is_flatpak(launcher));
    let [data, cache] = [DATA, CACHE].map(|place| homes(place).map(|homes| homes[kind].clone()));
    let (data, cache) = data.zip(cache).context("HOME is not set")?;
    // Vinegar's very first run would only show a welcome page, and Studio
    // loads no plugin that comes after it started.
    if !data.exists() {
        fs::create_dir_all(data.join("appdata/Roblox"))
            .with_context(|| format!("Failed to create {}", data.display()))?;
        crate::app::setup::finish_update()?;
        if is_flatpak(launcher) {
            offer_to_the_browser()?;
        }
    }
    set_studio_flags();
    start(launcher, arguments, &cache.join("logs"))
}

/// Sets the flags that Renium gives Studio. When no window is open yet, Vinegar
/// writes the file beside Studio anew, from the flags in its own configuration.
pub(crate) fn set_studio_flags() {
    if patches::leaves_studio_flags() {
        return;
    }
    let homes = [DATA, CONFIG].map(|place| homes(place).into_iter().flatten());
    let [vinegars, configs] = homes;
    for (vinegar, config) in vinegars.zip(configs).filter(|(folder, _)| folder.is_dir()) {
        let shared = vinegar.join("appdata/Roblox").join(patches::FLAG_FILE);
        let versions = fs::read_dir(vinegar.join("versions"));
        for version in versions.into_iter().flatten().flatten() {
            patches::place_studio_flags(&shared, &version.path().join(patches::FLAG_FILE), false);
        }
        let file = config.join("config.toml");
        // It may be a link to where the user keeps such files.
        let file = fs::canonicalize(&file).unwrap_or(file);
        let text = match fs::read_to_string(&file) {
            Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
            Err(_) => continue,
            Ok(text) => text,
        };
        if let Some(text) = with_studio_flags(&text) {
            let _ = crate::system::files::atomic_write_file(&file, text.as_bytes());
        }
    }
}

/// Vinegar's configuration with those of the flags it does not set.
fn with_studio_flags(text: &str) -> Option<String> {
    let mut wanted: toml::Table = toml::from_str(text).ok()?;
    let mut flags = &mut wanted;
    for table in ["studio", "fflags"] {
        let table = flags.entry(table).or_insert(toml::Table::new().into());
        flags = table.as_table_mut()?;
    }
    let mut missing = Vec::new();
    for (name, value) in patches::STUDIO_FLAGS {
        if !flags.contains_key(name) {
            flags.insert(name.into(), value.into());
            missing.push(format!("{name} = \"{value}\""));
        }
    }
    if missing.is_empty() {
        return None;
    }
    let mut lines = text.lines().map(str::to_owned).collect::<Vec<_>>();
    let header = lines
        .iter()
        .position(|line| toml_header(line).is_some_and(|path| path == ["studio", "fflags"]));
    let header = header.unwrap_or_else(|| {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push("[studio.fflags]".into());
        lines.len() - 1
    });
    lines.splice(header + 1..header + 1, missing);
    let text = lines.join("\n") + "\n";
    (toml::from_str::<toml::Table>(&text).ok()? == wanted).then_some(text)
}

/// A desktop session older than its first Flatpak does not look where those
/// put their programs, and the browser finds no way back to Studio's sign-in.
fn offer_to_the_browser() -> Result<()> {
    let name = format!("{FLATPAK_APP}.desktop");
    let [vinegar, _] = homes(DATA).context("HOME is not set")?;
    let own = vinegar.with_file_name("");
    let programs = own.join("applications");
    let exported = [own.join("flatpak"), "/var/lib/flatpak".into()]
        .map(|flatpak| flatpak.join("exports/share/applications").join(&name));
    let Some(exported) = exported.iter().find(|file| file.exists()) else {
        return Ok(());
    };
    fs::create_dir_all(&programs)?;
    if programs.join(&name).symlink_metadata().is_err() {
        std::os::unix::fs::symlink(exported, programs.join(name))?;
    }
    let _ = Command::new("update-desktop-database")
        .arg(programs)
        .status();
    Ok(())
}

fn start(launcher: &Path, arguments: &[&OsStr], logs: &Path) -> Result<u32> {
    // A link may lead out of the folders the Flatpak sees, and saving would
    // replace it.
    let arguments = arguments
        .iter()
        .map(|argument| match Path::new(argument) {
            file if file.is_absolute() => fs::canonicalize(file).map(PathBuf::into_os_string),
            _ => Ok(argument.to_os_string()),
        })
        .collect::<std::io::Result<Vec<_>>>()?;
    // Vinegar drops what it is asked while it sets a Studio up.
    let mut note = WaitNote::new();
    let _turn = loop {
        if let Some(turn) = super::take_turn(&super::launch_dir()?, "vinegar.lock")? {
            break turn;
        }
        note.tell(|| SET_UP.to_owned());
        thread::sleep(Duration::from_millis(50));
    };
    run(launcher, &arguments, logs, Instant::now(), &mut note)
}

fn run(
    launcher: &Path,
    arguments: &[OsString],
    logs: &Path,
    started: Instant,
    note: &mut WaitNote,
) -> Result<u32> {
    if is_flatpak(launcher) {
        end_remains();
    }
    let logged = log_end(logs);
    let running = studios()
        .into_iter()
        .map(|(pid, _)| pid)
        .collect::<Vec<_>>();
    if let Some(stands) =
        (running.first()).and_then(|pid| crate::studio::native::serializer::wine_stands(*pid))
    {
        bail!("{stands}");
    }
    let line = std::iter::once("RobloxStudioBeta.exe".into())
        .chain(arguments.iter().map(|argument| argument.to_string_lossy()))
        .collect::<Vec<_>>();
    let line = studio_command_line(&line.join("\0"));
    let place = line.and_then(|line| super::launched_place(&line));
    let file = arguments
        .iter()
        .map(Path::new)
        .find(|argument| argument.is_absolute());
    // The Vinegar of the first Studio also starts the later ones, whose places
    // lie in other folders.
    let home = env::var_os("HOME").map(PathBuf::from);
    let outside = file
        .and_then(Path::parent)
        .filter(|folder| !home.is_some_and(|home| folder.starts_with(home)));
    let mut command = Command::new(launcher);
    if is_flatpak(launcher) {
        command.args(["run", "--filesystem=home"]);
        if let Some(folder) = outside {
            let mut access = OsString::from("--filesystem=");
            access.push(folder);
            command.arg(access);
        }
        command.arg(FLATPAK_APP);
    }
    let earlier = vinegars();
    // Studio keeps the choice of the process that starts it.
    crate::use_huge_pages(true);
    let mut vinegar = command
        // Its window appears as if asked for before all the user did since.
        .env("DESKTOP_STARTUP_ID", "renium_TIME1")
        .env_remove("XDG_ACTIVATION_TOKEN")
        .arg("run")
        .args(arguments.iter().map(|argument| wine_path(argument)))
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("Failed to launch {}", launcher.display()))?;
    let group = vinegar.id() as i32;
    let (sender, ended) = mpsc::channel();
    thread::spawn(move || sender.send(vinegar.wait()));
    let mut passed_on = false;
    let pid = loop {
        if let Some((pid, _)) = studios().into_iter().find(|(pid, line)| {
            !running.contains(pid)
                && super::launched_place(line) == place
                && headless::of(*pid).is_none()
        }) {
            break pid;
        }
        let status = ended.try_recv().ok().and_then(Result::ok);
        passed_on |= status.is_some_and(|status| status.success());
        if let Some(status) = status.filter(|status| !status.success()) {
            if have_ended(&earlier) {
                return run(launcher, arguments, logs, started, note);
            }
            if let Some(open) = earlier.first().filter(|_| running.is_empty()) {
                bail!(
                    "The Vinegar that is already open (pid {open}) starts no Studio. Close its window or run `kill {open}`, then retry"
                );
            }
            bail!(
                "Vinegar ended with {status} before Studio started. Run `{}` in a terminal to see why",
                command_line(launcher)
            );
        }
        if started.elapsed() > STUDIO_START_LIMIT {
            bail!(
                "Vinegar has not started Studio within {} s. Its first run downloads Wine and Studio: wait until its window has gone, then retry",
                STUDIO_START_LIMIT.as_secs()
            );
        }
        let added = logged_since(logs, logged.as_ref());
        if passed_on && added.contains("ignoring run request") {
            note.tell(|| SET_UP.to_owned());
            thread::sleep(Duration::from_millis(500));
            return run(launcher, arguments, logs, started, note);
        }
        if let Some(error) = error_in(&added) {
            // While its window shows the error it starts no Studio any more.
            for pid in vinegars().into_iter().map(|pid| pid as i32) {
                // SAFETY: the signal goes to the Vinegar started above.
                unsafe {
                    if libc::getpgid(pid) == group {
                        libc::kill(pid, libc::SIGTERM);
                    }
                }
            }
            bail!("Vinegar could not start Studio: {error}");
        }
        thread::sleep(Duration::from_millis(50));
    };
    if let Some(file) = file
        && let Err(error) = fs::metadata(format!("/proc/{pid}/root{}", file.display()))
        && error.kind() == ErrorKind::NotFound
    {
        crate::studio::input::terminate_studio_process(pid)?;
        if running.is_empty() && have_ended(&earlier) {
            return run(launcher, arguments, logs, started, note);
        }
        bail!(
            "The Vinegar that already runs cannot read {}. Run `flatpak override --user \"--filesystem={}\" {FLATPAK_APP}`, close the Studios it has open, then retry",
            file.display(),
            outside.map_or("home".into(), |folder| folder.to_string_lossy())
        );
    }
    Ok(pid)
}

/// Ends what a Studio that was closed by force leaves in its sandbox. The next
/// Studio, in a sandbox of its own, would run on the Wine of that one, which
/// reaches no program outside of its sandbox and soon ends.
fn end_remains() {
    let started = Instant::now();
    while started.elapsed() < REMAINS_LIMIT && studios().is_empty() {
        let (left, ending) = remains(sandboxed());
        if left.is_empty() && !ending {
            return;
        }
        // Wine's server writes the registry before it ends, unless it hangs.
        let has_wine = left.iter().any(|process| process.program == "wineserver");
        let (ended, signal) = if has_wine && started.elapsed() < WINE_END_LIMIT {
            ("wineserver", libc::SIGTERM)
        } else {
            ("", libc::SIGKILL)
        };
        for process in left.iter().filter(|one| one.program.ends_with(ended)) {
            // SAFETY: the signal goes to a process of this user's Vinegar.
            unsafe { libc::kill(process.pid, signal) };
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// What is left in sandboxes whose Vinegar has ended, and whether one is still
/// ending: it saves Studio's settings while Wine runs on beside it.
fn remains(mut left: Vec<Sandboxed>) -> (Vec<Sandboxed>, bool) {
    let holding = |holds: fn(&str) -> bool| {
        let holding = left.iter().filter(|process| holds(&process.program));
        holding
            .map(|process| process.sandbox.clone())
            .collect::<HashSet<_>>()
    };
    let vinegars = holding(|program| program == "vinegar");
    let wines = holding(|program| program == "wineserver");
    // One that holds nothing yet only starts.
    let used = holding(|program| program != "bwrap");
    left.retain(|process| used.contains(&process.sandbox) && !vinegars.contains(&process.sandbox));
    (left, !vinegars.is_disjoint(&wines))
}

/// Whether Wine serves this Studio from the sandbox of another one.
pub(crate) fn served_elsewhere(pid: u32) -> bool {
    sandbox(&pid.to_string()).is_some_and(|sandbox| {
        let mut beside = sandboxed()
            .into_iter()
            .filter(|other| other.sandbox == sandbox);
        !beside.any(|other| other.program == "wineserver")
    })
}

/// A process in a sandbox of Vinegar.
struct Sandboxed {
    sandbox: PathBuf,
    pid: i32,
    program: String,
}

/// The sandbox of Vinegar a process is in, by its process namespace.
fn sandbox(process: &str) -> Option<PathBuf> {
    let space = |process: &str| fs::read_link(format!("/proc/{process}/ns/pid")).ok();
    let sandbox = space(process).filter(|sandbox| Some(sandbox) != space("self").as_ref())?;
    let about = fs::read_to_string(format!("/proc/{process}/root/.flatpak-info")).ok()?;
    let name = format!("name={FLATPAK_APP}");
    about.lines().any(|line| line == name).then_some(sandbox)
}

fn sandboxed() -> Vec<Sandboxed> {
    processes()
        .filter_map(|(pid, _)| {
            let program = fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
            Some(Sandboxed {
                sandbox: sandbox(&pid.to_string())?,
                pid: pid.try_into().ok()?,
                program: program.trim_end().to_string(),
            })
        })
        .collect()
}

/// Every running Vinegar.
fn vinegars() -> Vec<u32> {
    processes()
        .filter(|(_, line)| program(line.split('\0').next().unwrap_or_default()) == "vinegar")
        .map(|(pid, _)| pid)
        .collect()
}

/// Whether a Vinegar that refused to start Studio, or started it without the
/// folder of the place, was only ending after its last Studio. It saves the
/// settings of Studio first.
fn have_ended(vinegars: &[u32]) -> bool {
    let asked = Instant::now();
    while vinegars
        .iter()
        .any(|pid| crate::daemon::is_process_alive(*pid))
    {
        if asked.elapsed() > Duration::from_secs(10) {
            return false;
        }
        thread::sleep(Duration::from_millis(50));
    }
    !vinegars.is_empty()
}

/// Vinegar's newest log and how long it is.
fn log_end(logs: &Path) -> Option<(PathBuf, u64)> {
    fs::read_dir(logs)
        .ok()?
        .flatten()
        .filter_map(|log| Some((log.metadata().ok()?, log.path())))
        .max_by_key(|(log, _)| log.modified().ok())
        .map(|(log, path)| (path, log.len()))
}

/// What Vinegar logged after `before`.
fn logged_since(logs: &Path, before: Option<&(PathBuf, u64)>) -> String {
    let read = || {
        let now = log_end(logs).filter(|now| Some(now) != before)?;
        let mut log = fs::File::open(&now.0).ok()?;
        if let Some((_, length)) = before.filter(|(path, _)| *path == now.0) {
            log.seek(SeekFrom::Start(*length)).ok()?;
        }
        let mut added = Vec::new();
        log.read_to_end(&mut added).ok()?;
        Some(String::from_utf8_lossy(&added).into_owned())
    };
    read().unwrap_or_default()
}

/// The error Vinegar shows in a window of its own.
fn error_in(log: &str) -> Option<String> {
    let (_, error) = log
        .lines()
        .find_map(|line| line.split_once(" ERR Error! err="))?;
    Some(serde_json::from_str(error).unwrap_or_else(|_| error.to_string()))
}

fn is_flatpak(launcher: &Path) -> bool {
    launcher.file_name() == Some(OsStr::new("flatpak"))
}

fn command_line(launcher: &Path) -> String {
    if is_flatpak(launcher) {
        format!("flatpak run {FLATPAK_APP}")
    } else {
        "vinegar".to_string()
    }
}

/// Every running Studio with its command line, whose files on Wine's `Z:`
/// drive are named as Linux names them.
pub(crate) fn studios() -> Vec<(u32, String)> {
    processes()
        .filter_map(|(pid, line)| {
            if line.is_empty() {
                end_dead_window(pid);
            }
            studio_command_line(&line)?;
            let studio = studio_command_line(&own_arguments(pid)?)?;
            if waits_for_a_crash_report(pid) {
                let _ = crate::studio::input::terminate_studio_process(pid);
                return None;
            }
            Some((pid, studio))
        })
        .filter(|(pid, studio)| !headless::is_foreign(studio, *pid))
        .collect()
}

/// The arguments of a process, or None for one with a single thread. It is a
/// Studio that has not begun yet, or the copy of one from which Wine starts a
/// program, with the arguments of that Studio until the program begins.
fn own_arguments(pid: u32) -> Option<String> {
    if crate::daemon::linux_stat(pid)?[17] == "1" {
        return None;
    }
    // A copy may begin its program between the two, so they are read last.
    arguments_in(&Path::new("/proc").join(pid.to_string()))
}

/// A Studio whose main thread crashed has lost its command line, yet its
/// window stays on the desktop until the other threads are ended too.
fn end_dead_window(pid: u32) {
    let mut threads = (fs::read_dir(format!("/proc/{pid}/task"))
        .into_iter()
        .flatten())
    .flatten();
    let is_studio = threads.any(|thread| {
        arguments_in(&thread.path()).is_some_and(|line| studio_command_line(&line).is_some())
    });
    // One that has only just begun had none for an instant.
    let main = Path::new("/proc").join(pid.to_string());
    if is_studio && arguments_in(&main).is_some_and(|line| line.is_empty()) {
        let _ = crate::studio::input::terminate_studio_process(pid);
    }
}

/// Whether a Studio crashed and Wine's crash reporter, which needs three
/// seconds, cannot read it: its main thread then stays in one sleep of a minute.
fn waits_for_a_crash_report(pid: u32) -> bool {
    const REPORT_LIMIT: Duration = Duration::from_secs(5);
    static ASLEEP: Mutex<BTreeMap<u32, (String, Instant)>> = Mutex::new(BTreeMap::new());

    let read = |file| fs::read_to_string(format!("/proc/{pid}/{file}")).unwrap_or_default();
    let mut asleep = ASLEEP.lock_recover();
    if read("wchan") != "hrtimer_nanosleep" {
        asleep.remove(&pid);
        return false;
    }
    let status = read("status");
    let mut lines = status.lines();
    let sleeps = lines.find(|line| line.starts_with("voluntary_ctxt_switches"));
    let sleeps = sleeps.unwrap_or_default();
    match asleep.get(&pid) {
        Some((known, since)) if known == sleeps => since.elapsed() >= REPORT_LIMIT,
        _ => {
            asleep.insert(pid, (sleeps.to_string(), Instant::now()));
            false
        }
    }
}

/// Every process of this user with the arguments it was started with.
fn processes() -> impl Iterator<Item = (u32, String)> {
    // SAFETY: getuid only reads the id of this process's user.
    let user = unsafe { libc::getuid() };
    let processes = fs::read_dir("/proc").into_iter().flatten().flatten();
    processes.filter_map(move |process| {
        let pid = process.file_name().to_str()?.parse().ok()?;
        let own = process.metadata().ok()?.uid() == user;
        Some((pid, own.then(|| arguments_in(&process.path()))??))
    })
}

fn arguments_in(process: &Path) -> Option<String> {
    let line = fs::read(process.join("cmdline")).ok()?;
    Some(String::from_utf8_lossy(&line).into_owned())
}

fn studio_command_line(line: &str) -> Option<String> {
    let mut arguments = line
        .trim_end_matches('\0')
        .split('\0')
        .skip_while(|argument| program(argument).starts_with("wine"));
    let studio = arguments.next()?;
    crate::studio::is_studio_program(program(studio)).then(|| {
        std::iter::once(studio)
            .chain(arguments)
            .map(|argument| match linux_path(argument) {
                Some(file) => format!("\"{}\"", file.display()),
                None => format!("\"{argument}\""),
            })
            .collect::<Vec<_>>()
            .join(" ")
    })
}

fn program(argument: &str) -> &str {
    argument.rsplit(['/', '\\']).next().unwrap_or(argument)
}

pub(crate) fn wine_path(argument: &OsStr) -> OsString {
    if !Path::new(argument).is_absolute() {
        return argument.to_os_string();
    }
    format!("Z:{}", argument.to_string_lossy().replace('/', "\\")).into()
}

/// The place file a Studio has open: the one it holds a lock file beside,
/// else the one it was started with. Without a window it can hold one beside a
/// copy, with changes that were not saved.
pub(crate) fn place_file(pid: u32) -> Option<PathBuf> {
    /// The handle by which each Studio held that lock file last: a look at all
    /// it has open takes 2 ms.
    static LOCKS: Mutex<BTreeMap<u32, PathBuf>> = Mutex::new(BTreeMap::new());
    if let Some(session) = crate::studio::headless::of(pid) {
        return session.place()?.file;
    }
    let locked = |handle: &Path| crate::studio::target::place_of_lock(&fs::read_link(handle).ok()?);
    let known = LOCKS.lock_recover().get(&pid).cloned();
    let known = known.and_then(|handle| locked(&handle));
    let found = known.or_else(|| {
        let (place, handle) =
            handles_of(pid)?.find_map(|handle| Some((locked(&handle)?, handle)))?;
        LOCKS.lock_recover().insert(pid, handle);
        Some(place)
    });
    found.or_else(|| {
        let line = arguments_in(Path::new(&format!("/proc/{pid}")))?;
        super::launched_place(&studio_command_line(&line)?)?.file
    })
}

/// The file a path on Wine's `Z:` drive, its name for `/`, leads to.
pub(crate) fn linux_path(path: &str) -> Option<PathBuf> {
    let path = path.strip_prefix(['Z', 'z'])?.strip_prefix(':')?;
    path.starts_with(['/', '\\'])
        .then(|| PathBuf::from(path.replace('\\', "/")))
}

/// What the process has open.
fn handles_of(pid: u32) -> Option<impl Iterator<Item = PathBuf>> {
    let handles = fs::read_dir(format!("/proc/{pid}/fd")).ok()?;
    Some(handles.flatten().map(|handle| handle.path()))
}

/// The log a running Studio writes.
pub(crate) fn log_file(pid: u32) -> Option<PathBuf> {
    handles_of(pid)?
        .filter_map(|open| fs::read_link(open).ok())
        .find(|file| {
            file.file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| name.contains("_Studio_") && name.ends_with(".log"))
        })
}

/// The session a running Studio names at the top of its log.
pub(crate) fn session(pid: u32) -> Option<String> {
    static KNOWN: Mutex<BTreeMap<(u32, u64), String>> = Mutex::new(BTreeMap::new());
    const LOG_HEAD_BYTES: u64 = 64 * 1024;

    let studio = (pid, start_ticks(pid)?);
    let mut known = KNOWN.lock_recover();
    if let Some(session) = known.get(&studio) {
        return Some(session.clone());
    }
    let mut head = Vec::new();
    let log = fs::File::open(log_file(pid)?).ok()?;
    log.take(LOG_HEAD_BYTES).read_to_end(&mut head).ok()?;
    let head = String::from_utf8_lossy(&head);
    let (_, session) = head.split_once("Session GUID is ")?;
    let session = session.split_whitespace().next()?.to_string();
    known.insert(studio, session.clone());
    Some(session)
}

/// When a process started, in clock ticks after the boot.
pub(crate) fn start_ticks(pid: u32) -> Option<u64> {
    crate::app::update::process_start_identity(pid)?
        .parse()
        .ok()
}

pub(crate) fn started_unix(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string("/proc/stat").ok()?;
    let boot = stat.lines().find_map(|line| line.strip_prefix("btime "))?;
    // SAFETY: sysconf only reads a system constant.
    let ticks = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok()?;
    Some(boot.trim().parse::<u64>().ok()? + start_ticks(pid)?.checked_div(ticks)?)
}

/// What is `%LOCALAPPDATA%\Roblox` to the Studio that ran last.
pub(crate) fn roblox_directory() -> Option<PathBuf> {
    roblox_directory_in(&folders().collect::<Vec<_>>(), renium_prefix())
}

/// The same to the Studio of Vinegar and to Renium Studio, where they ran.
pub(crate) fn roblox_directories() -> [Option<PathBuf>; 2] {
    [
        roblox_directory_in(&folders().collect::<Vec<_>>(), None),
        roblox_directory_in(&[], renium_prefix()),
    ]
}

pub(super) fn renium_prefix() -> Option<PathBuf> {
    Some(crate::studio::renium::data()?.join("prefix"))
}

/// The temporary folder of Renium Studio's Windows user.
pub(crate) fn renium_temp() -> Option<PathBuf> {
    Some(user_directory_in(&renium_prefix()?)?.with_file_name("Temp"))
}

/// Makes the folder for the plugin before Renium Studio has ever run.
pub(crate) fn prepare_renium_prefix() -> Result<()> {
    let prefix = renium_prefix().context("HOME is not set")?;
    if !prefix.exists() {
        let roblox = user_directory_in(&prefix).context("This user has no name")?;
        fs::create_dir_all(&roblox)
            .with_context(|| format!("Failed to create {}", roblox.display()))?;
        crate::app::setup::finish_update()?;
    }
    Ok(())
}

/// `AppData\Local\Roblox` in the home of that Studio's Windows user. Studio
/// looks for its plugins there, wherever `%LOCALAPPDATA%` leads.
pub(crate) fn user_directory(roblox: &Path) -> Option<PathBuf> {
    user_directory_in(&prefix_of(roblox)?)
}

fn user_directory_in(prefix: &Path) -> Option<PathBuf> {
    // SAFETY: the entry stays valid until the next call, and its name is copied.
    let user = unsafe {
        let entry = libc::getpwuid(libc::getuid()).as_ref()?;
        std::ffi::CStr::from_ptr(entry.pw_name)
            .to_str()
            .ok()?
            .to_string()
    };
    let users = prefix.join("drive_c/users");
    Some(users.join(user).join("AppData/Local/Roblox"))
}

/// The file a path of that Studio leads to, on whichever drive.
pub(crate) fn drive_path(roblox: &Path, path: &str) -> Option<String> {
    let (drive, path) = path.split_once(':')?;
    let drive = prefix_of(roblox)?.join(format!("dosdevices/{}:", drive.to_lowercase()));
    let path = path.replace('\\', "/");
    let file = fs::canonicalize(drive)
        .ok()?
        .join(path.trim_start_matches('/'));
    Some(file.display().to_string())
}

/// Wine's folder of the Studio that ran last.
pub(super) fn prefix() -> Option<PathBuf> {
    prefix_of(&roblox_directory()?)
}

fn prefix_of(roblox: &Path) -> Option<PathBuf> {
    let own = |folder: &PathBuf| roblox.starts_with(folder);
    let vinegar = folders().find(own).map(|vinegar| vinegar.join(PREFIX));
    vinegar.or_else(|| renium_prefix().filter(own))
}

const PREFIX: &str = "prefixes/studio";

/// Where Vinegar keeps its things, as a command of its own and as the Flatpak.
pub(super) fn folders() -> impl Iterator<Item = PathBuf> {
    homes(DATA).into_iter().flatten()
}

const DATA: [&str; 3] = ["XDG_DATA_HOME", ".local/share", "data"];
const CACHE: [&str; 3] = ["XDG_CACHE_HOME", ".cache", "cache"];
const CONFIG: [&str; 3] = ["XDG_CONFIG_HOME", ".config", "config"];

fn homes([variable, own, flatpak]: [&str; 3]) -> Option<[PathBuf; 2]> {
    let home = PathBuf::from(env::var_os("HOME")?);
    let own = env::var_os(variable).map_or_else(|| home.join(own), PathBuf::from);
    let flatpak = home.join(".var/app").join(FLATPAK_APP).join(flatpak);
    Some([own, flatpak].map(|home| home.join("vinegar")))
}

/// Vinegar keeps the folder in its own; a prefix from before it did so, and
/// that of Renium Studio, hold it for their Windows user.
fn roblox_directory_in(vinegars: &[PathBuf], renium: Option<PathBuf>) -> Option<PathBuf> {
    let prefixes = vinegars.iter().map(|vinegar| vinegar.join(PREFIX));
    prefixes
        .chain(renium)
        .filter_map(|prefix| fs::read_dir(prefix.join("drive_c/users")).ok())
        .flat_map(|users| users.flatten())
        .map(|user| user.path().join("AppData/Local"))
        .chain(vinegars.iter().map(|vinegar| vinegar.join("appdata")))
        .map(|local| local.join("Roblox"))
        .filter(|roblox| roblox.is_dir())
        .max_by_key(|roblox| {
            fs::metadata(roblox.join("logs"))
                .and_then(|logs| logs.modified())
                .unwrap_or(UNIX_EPOCH)
        })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::os::unix::fs::{PermissionsExt, symlink};

    pub(crate) struct StandIn(pub(crate) PathBuf);

    impl StandIn {
        pub(crate) fn new(name: &str, program: &str, script: &str) -> Self {
            let folder = env::temp_dir().join(format!("renium-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&folder);
            fs::create_dir_all(&folder).unwrap();
            let path = folder.join(program);
            fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            for studio in ["RobloxStudioBeta.exe", "renium-engine.exe"] {
                symlink("/bin/sh", folder.join(studio)).unwrap();
            }
            fs::write(folder.join("My Game.rbxl"), "").unwrap();
            Self(folder)
        }
    }

    impl Drop for StandIn {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const STUDIO: &str = r#"[ -e "${0%/*}/ending" ] && exit 1; [ -e "${0%/*}/setup" ] && rm "${0%/*}/setup" && echo "WRN Bootstrapper currently in setup, ignoring run request" >> "${0%/*}/a.log" && exit 0; "${0%/*}/RobloxStudioBeta.exe" -c 'import threading, time; threading.Thread(target=time.sleep, args=(60,)).start()' "$@" &"#;

    #[test]
    fn vinegars_configuration_gets_the_flags_and_keeps_the_rest() {
        const COUNT: &str = "FIntStudioMaxInstanceCount = \"100000\"\n";
        const OTHERS: &str = "FIntStudioPerInstanceMemoryMB = \"1\"\nFIntServerAndClientsTestExecutorFetchTestArgTaskTimeoutInMs = \"10000\"\n";
        let table = format!("[studio.fflags]\n{COUNT}{OTHERS}");
        for (before, after) in [
            ("", Some(table.clone())),
            (
                "# mine\n[studio]\nrenderer = \"Vulkan\"",
                Some(format!(
                    "# mine\n[studio]\nrenderer = \"Vulkan\"\n\n{table}"
                )),
            ),
            (
                "[ studio.fflags ] # mine\nFFlagOther = true\n\n[env]\nA = \"1\"\n",
                Some(format!(
                    "[ studio.fflags ] # mine\n{COUNT}{OTHERS}FFlagOther = true\n\n[env]\nA = \"1\"\n"
                )),
            ),
            (
                "[studio.fflags]\nFIntStudioMaxInstanceCount = 4\n",
                Some(format!(
                    "[studio.fflags]\n{OTHERS}FIntStudioMaxInstanceCount = 4\n"
                )),
            ),
            (table.as_str(), None),
            ("[studio]\nfflags = { FFlagOther = true }\n", None),
            ("not toml", None),
        ] {
            assert_eq!(with_studio_flags(before), after, "{before}");
        }
    }

    #[test]
    fn a_first_start_has_the_folders_and_links_that_studio_needs() {
        let name = "project::workflows::vinegar::tests::a_first_start_has_the_folders_and_links_that_studio_needs";
        if !crate::tests::support::runs_for_a_new_user(name) {
            return;
        }
        let home = PathBuf::from(env::var_os("HOME").unwrap());
        prepare_renium_prefix().unwrap();
        let renium = user_directory_in(&renium_prefix().unwrap()).unwrap();
        assert!(renium.is_dir());

        let exported = home.join("flatpak/exports/share/applications");
        fs::create_dir_all(&exported).unwrap();
        let file = format!("{FLATPAK_APP}.desktop");
        fs::write(exported.join(&file), "").unwrap();
        for _ in 0..2 {
            offer_to_the_browser().unwrap();
            let offered = fs::read_link(home.join("applications").join(&file));
            assert_eq!(offered.unwrap(), exported.join(&file));
        }

        let prefix = home.join("vinegar").join(PREFIX);
        let roblox = prefix.join("drive_c/users/me/AppData/Local/Roblox");
        fs::create_dir_all(&roblox).unwrap();
        fs::create_dir(prefix.join("dosdevices")).unwrap();
        symlink("../drive_c", prefix.join("dosdevices/c:")).unwrap();
        symlink("/", prefix.join("dosdevices/z:")).unwrap();
        let drive = fs::canonicalize(prefix.join("drive_c")).unwrap();
        for (path, file) in [
            (r"C:\Mine\Plugins", Some(drive.join("Mine/Plugins"))),
            ("Z:/srv/plugins", Some("/srv/plugins".into())),
            (r"D:\Plugins", None),
            ("Plugins", None),
        ] {
            let file = file.map(|file| file.display().to_string());
            assert_eq!(drive_path(&roblox, path), file, "{path}");
        }
    }

    #[test]
    fn vinegar_opens_a_place_and_its_studio_is_found_and_closed() {
        for (name, program, script) in [
            ("vinegar", "vinegar", format!("shift; {STUDIO}")),
            (
                "flatpak",
                "flatpak",
                format!(
                    r#"[ "$1" = info ] && exit 0; [ "$2 $3" = "--filesystem=home --filesystem=${{0%/*}}" ] || exit 3; shift 5; {STUDIO}"#
                ),
            ),
        ] {
            let home = StandIn::new(name, program, &script);
            let studio = home.0.join("RobloxStudioBeta.exe");
            fs::remove_file(&studio).unwrap();
            symlink("/usr/bin/python3", studio).unwrap();
            let file = home.0.join("My Game.rbxl");
            let launcher = launcher(home.0.as_os_str()).unwrap();
            assert_eq!(launcher, home.0.join(program));
            // A Vinegar that sets another Studio up drops the first request.
            fs::write(home.0.join("setup"), "").unwrap();
            // The Vinegar of a Studio that has just closed refuses this one.
            let ending = home.0.join("ending");
            fs::write(&ending, "").unwrap();
            let mut earlier = Command::new("/bin/sh")
                .arg0("vinegar")
                .args(["-c", "sleep 0.3; rm \"$0\"; :"])
                .arg(&ending)
                .spawn()
                .unwrap();
            // A program that has just begun has no command line for an instant.
            while ending.exists() && !vinegars().contains(&earlier.id()) {
                thread::yield_now();
            }
            thread::spawn(move || earlier.wait());
            let pid = start(&launcher, &[file.as_os_str()], &home.0).unwrap();
            let line = studios().into_iter().find(|(found, _)| *found == pid);
            let target = super::super::launched_place(&line.unwrap().1).unwrap();
            assert_eq!(target.file, Some(file));
            let now = std::time::SystemTime::now().duration_since(UNIX_EPOCH);
            assert!(now.unwrap().as_secs().abs_diff(started_unix(pid).unwrap()) < 5);
            crate::studio::input::terminate_studio_process(pid).unwrap();
            let closed = Instant::now();
            while studios().iter().any(|(found, _)| *found == pid) {
                assert!(closed.elapsed() < Duration::from_secs(5));
                thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[test]
    fn a_studio_has_the_place_open_that_it_holds_a_lock_beside() {
        let home = StandIn::new("lock", "vinegar", "");
        for (opens, expected) in [
            ("", "My Game.rbxl"),
            ("exec 3> 'An other.rbxl.lock'", "An other.rbxl"),
            (
                "mkdir AutoSaves; exec 3> 'AutoSaves/My Game_AutoRecovery_0.rbxl.lock' 4> 'An other.rbxl.lock'",
                "An other.rbxl",
            ),
        ] {
            let mut studio = Command::new(home.0.join("RobloxStudioBeta.exe"))
                .current_dir(&home.0)
                .args(["-c", &format!("{opens}\necho opened\nread end")])
                .arg(home.0.join("My Game.rbxl"))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut opened = [0; 6];
            let said = studio.stdout.as_mut().unwrap();
            said.read_exact(&mut opened).unwrap();
            assert_eq!(place_file(studio.id()), Some(home.0.join(expected)));
            studio.kill().unwrap();
            studio.wait().unwrap();
        }
    }

    #[test]
    fn only_what_a_vinegar_that_ended_left_is_ended() {
        for (programs, ended, waits) in [
            ("", "", false),
            ("a bwrap", "", false),
            ("a vinegar", "", false),
            ("a bwrap, a vinegar, a wineserver", "", true),
            ("a bwrap, a wineserver", "a bwrap, a wineserver", false),
            (
                "a vinegar, b explorer.exe, c bwrap",
                "b explorer.exe",
                false,
            ),
            (
                "a vinegar, a wineserver, b wineserver",
                "b wineserver",
                true,
            ),
        ] {
            let running = programs.split(", ").filter_map(|one| one.split_once(' '));
            let running = running.map(|(sandbox, program)| Sandboxed {
                sandbox: sandbox.into(),
                pid: 0,
                program: program.into(),
            });
            let (left, ending) = remains(running.collect());
            let left = left
                .iter()
                .map(|one| format!("{} {}", one.sandbox.display(), one.program));
            let left = left.collect::<Vec<_>>().join(", ");
            assert_eq!((left.as_str(), ending), (ended, waits), "{programs}");
        }
    }

    #[test]
    fn a_studio_whose_main_thread_crashed_is_ended() {
        let exits = format!("ctypes.CDLL(None).syscall({}, 0)", libc::SYS_exit);
        for (main, ends) in [
            (&exits[..], true),
            ("ctypes.CDLL(None).sleep(60)", true),
            ("while True: ctypes.CDLL(None).usleep(500000)", false),
        ] {
            let script = format!(
                "import ctypes, threading, time\nthreading.Thread(target=time.sleep, args=(60,)).start()\n{main}"
            );
            let mut studio = Command::new("python3")
                .arg0("RobloxStudioBeta.exe")
                .args(["-c", &script])
                .spawn()
                .unwrap();
            let started = Instant::now();
            let limit = Duration::from_secs(if ends { 20 } else { 8 });
            while studio.try_wait().unwrap().is_none() && started.elapsed() < limit {
                studios();
                thread::sleep(Duration::from_millis(20));
            }
            assert_eq!(studio.try_wait().unwrap().is_some(), ends, "{main}");
            let _ = studio.kill();
            studio.wait().unwrap();
        }
    }

    #[test]
    fn a_studio_that_only_starts_is_left_alone() {
        let home = StandIn::new("starts", "vinegar", "");
        let starts = r#"ended=0; for _ in $(seq 400); do
"$0" -c 'n=0; while [ $n -lt 300 ]; do n=$((n + 1)); sleep 0.2; done' & sleep 0.003; kill $!; wait $!
[ $? = 137 ] && ended=$((ended + 1)); done; echo $ended"#;
        let mut starter = Command::new("/bin/sh")
            .args(["-c", starts])
            .arg(home.0.join("RobloxStudioBeta.exe"))
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let started = format!("/proc/{0}/task/{0}/children", starter.id());
        while starter.try_wait().unwrap().is_none() {
            let started = fs::read_to_string(&started).unwrap_or_default();
            for pid in started.split_whitespace() {
                if arguments_in(&Path::new("/proc").join(pid)).as_deref() == Some("") {
                    end_dead_window(pid.parse().unwrap());
                }
            }
        }
        let mut ended = String::new();
        let mut said = starter.stdout.take().unwrap();
        said.read_to_string(&mut ended).unwrap();
        assert_eq!(ended.trim(), "0");
    }

    #[test]
    fn the_copy_a_studio_starts_programs_from_is_no_studio() {
        // The Studio is itself a copy, of the program that Wine started for it.
        // Of its own two copies one has outlived the process that made it.
        let script = "import os, sys, threading
wait = lambda: os.read(0, 1)
if os.fork(): os._exit(0)
if not os.fork(): wait(); os._exit(0)
if not os.fork():
    if not os.fork(): wait()
    os._exit(0)
os.wait()
threading.Thread(target=wait).start()
print(os.getpid(), flush=True)";
        let mut first = Command::new("python3")
            .arg0("RobloxStudioBeta.exe")
            .args(["-c", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut said = String::new();
        let mut told = BufReader::new(first.stdout.as_mut().unwrap());
        told.read_line(&mut said).unwrap();
        let found = studios().into_iter();
        let found = found.filter(|(_, line)| line.contains("os.getpid()"));
        let found = found.map(|(pid, _)| pid).collect::<Vec<_>>();
        assert_eq!(found, [said.trim().parse::<u32>().unwrap()]);
        drop(first.stdin.take());
        first.wait().unwrap();
    }

    #[test]
    fn a_studio_whose_arguments_change_is_found() {
        // Wine takes its own name out of them while the Studio already runs.
        // This one ends with its input, so also when the test fails.
        let script = "import os, sys, threading
fields = open('/proc/self/stat').read().rsplit(')', 1)[1].split()
memory = os.open('/proc/self/mem', os.O_RDWR)
def change():
    while True:
        for last in b'01':
            os.pwrite(memory, bytes([last]), int(fields[46]) - 2)
threading.Thread(target=change, daemon=True).start()
print('changes', flush=True)
sys.stdin.read()";
        let mut studio = Command::new("python3")
            .arg0("RobloxStudioBeta.exe")
            .args(["-c", script, "0"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut said = [0; 7];
        let changes = studio.stdout.as_mut().unwrap();
        changes.read_exact(&mut said).unwrap();
        for _ in 0..50 {
            assert!(studios().iter().any(|(pid, _)| *pid == studio.id()));
        }
        drop(studio.stdin.take());
        studio.wait().unwrap();
    }

    #[test]
    fn what_is_missing_is_named() {
        let home = StandIn::new("no-app", "flatpak", "exit 1");
        let error = launcher(home.0.as_os_str()).unwrap_err().to_string();
        assert!(
            error.contains("flatpak install flathub org.vinegarhq.Vinegar"),
            "{error}"
        );
        let [flatpak, logs] = ["flatpak", "logs"].map(|name| home.0.join(name));
        // Studios of tests beside this one have other places.
        let place = home.0.join("My Game.rbxl");
        let place = [place.as_os_str()];
        let error = start(&flatpak, &place, &logs).unwrap_err().to_string();
        assert!(
            error.contains("flatpak run org.vinegarhq.Vinegar"),
            "{error}"
        );
        fs::create_dir_all(&logs).unwrap();
        fs::write(logs.join("a.log"), "18:10:53 ERR Error! err=old\n").unwrap();
        symlink("/bin/sh", home.0.join("vinegar")).unwrap();
        fs::write(
            &flatpak,
            r#"#!/bin/sh
cd "${0%/*}"
begin() { "$@" -c 'echo $$ > "$0"; sleep 5; :' $of & while [ ! -s $of ]; do sleep 0.01; done; }
of=own; begin ./vinegar
of=another; begin setsid ./vinegar
echo '18:10:54 ERR Error! err="setup: Get \"https://a.b\": no route"' >> logs/a.log
sleep 5
"#,
        )
        .unwrap();
        let error = start(&flatpak, &place, &logs).unwrap_err().to_string();
        assert_eq!(
            error,
            "Vinegar could not start Studio: setup: Get \"https://a.b\": no route"
        );
        let [own, another] = ["own", "another"].map(|of| {
            let pid = fs::read_to_string(home.0.join(of)).unwrap();
            pid.trim().parse::<u32>().unwrap()
        });
        let failed = Instant::now();
        while crate::daemon::is_process_alive(own) {
            assert!(failed.elapsed() < Duration::from_secs(4));
            thread::sleep(Duration::from_millis(10));
        }
        assert!(crate::daemon::is_process_alive(another));
        // SAFETY: the signal goes to the stand-in started above.
        unsafe { libc::kill(another as i32, libc::SIGTERM) };
    }

    #[test]
    fn studio_is_told_from_what_starts_it() {
        for (line, expected) in [
            (
                "Z:\\home\\u\\RobloxStudioBeta.exe\0Z:\\home\\u\\My Game.rbxl\0",
                Some("\"/home/u/RobloxStudioBeta.exe\" \"/home/u/My Game.rbxl\""),
            ),
            (
                "/opt/wine64-preloader\0/opt/wine\0/d/RobloxStudioBeta.exe\0--task\0EditPlace\0",
                Some("\"/d/RobloxStudioBeta.exe\" \"--task\" \"EditPlace\""),
            ),
            (
                "Z:\\home\\u\\renium-engine.exe\0",
                Some("\"/home/u/renium-engine.exe\""),
            ),
            ("vinegar\0run\0Z:\\home\\u\\RobloxStudioBeta.exe\0", None),
            ("", None),
        ] {
            assert_eq!(studio_command_line(line).as_deref(), expected, "{line}");
        }
        assert_eq!(
            linux_path("Z:/home/u/a.rbxl"),
            Some("/home/u/a.rbxl".into())
        );
        assert_eq!(linux_path("C:/a.rbxl"), None);
    }

    #[test]
    fn the_folder_of_the_studio_that_ran_last_counts() {
        let home = StandIn::new("folders", "vinegar", "");
        let [own, flatpak] = ["own", "flatpak"].map(|name| home.0.join(name));
        assert_eq!(
            roblox_directory_in(&[own.clone(), flatpak.clone()], None),
            None
        );
        let old = own.join("prefixes/studio/drive_c/users/u/AppData/Local/Roblox");
        fs::create_dir_all(old.join("logs")).unwrap();
        assert_eq!(
            roblox_directory_in(&[own.clone(), flatpak.clone()], None),
            Some(old)
        );
        thread::sleep(Duration::from_millis(20));
        let new = flatpak.join("appdata/Roblox");
        fs::create_dir_all(new.join("logs")).unwrap();
        let vinegars = [own, flatpak];
        assert_eq!(roblox_directory_in(&vinegars, None), Some(new));
        thread::sleep(Duration::from_millis(20));
        let prefix = home.0.join("renium-studio/prefix");
        let new = prefix.join("drive_c/users/u/AppData/Local/Roblox");
        fs::create_dir_all(new.join("logs")).unwrap();
        assert_eq!(roblox_directory_in(&vinegars, Some(prefix)), Some(new));
    }
}
