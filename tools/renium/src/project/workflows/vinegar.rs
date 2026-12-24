//! Roblox Studio on Linux: Vinegar runs it in Wine, as a command of its own or
//! as the Flatpak.

use std::collections::HashSet;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{Context, Result, bail};

const FLATPAK_APP: &str = "org.vinegarhq.Vinegar";
const STUDIO_START_LIMIT: Duration = Duration::from_secs(120);
const REMAINS_LIMIT: Duration = Duration::from_secs(3);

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
    let kind = usize::from(is_flatpak(launcher));
    let [data, cache] = [DATA, CACHE].map(|place| homes(place).map(|homes| homes[kind].clone()));
    let (data, cache) = data.zip(cache).context("HOME is not set")?;
    // Vinegar's very first run would only show a welcome page, and Studio
    // loads no plugin that comes after it started.
    if !data.exists() {
        fs::create_dir_all(data.join("appdata/Roblox"))
            .with_context(|| format!("Failed to create {}", data.display()))?;
        crate::app::setup::finish_update()?;
    }
    start(launcher, arguments, &cache.join("logs"))
}

fn start(launcher: &Path, arguments: &[&OsStr], logs: &Path) -> Result<u32> {
    let logged = log_end(logs);
    let running = studios()
        .into_iter()
        .map(|(pid, _)| pid)
        .collect::<Vec<_>>();
    let line = std::iter::once("RobloxStudioBeta.exe".into())
        .chain(arguments.iter().map(|argument| argument.to_string_lossy()))
        .collect::<Vec<_>>();
    let line = studio_command_line(&line.join("\0"));
    let place = line.and_then(|line| super::launched_place(&line));
    let file = arguments
        .iter()
        .map(Path::new)
        .find(|argument| argument.is_absolute());
    let folder = file.and_then(Path::parent);
    let mut command = Command::new(launcher);
    if is_flatpak(launcher) {
        if running.is_empty() {
            end_remains();
        }
        command.arg("run");
        if let Some(folder) = folder {
            let mut access = OsString::from("--filesystem=");
            access.push(folder);
            command.arg(access);
        }
        command.arg(FLATPAK_APP);
    }
    let mut vinegar = command
        .arg("run")
        .args(arguments.iter().map(|argument| wine_path(argument)))
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("Failed to launch {}", launcher.display()))?;
    let (sender, ended) = mpsc::channel();
    thread::spawn(move || sender.send(vinegar.wait()));
    let started = Instant::now();
    let pid = loop {
        if let Some((pid, _)) = studios()
            .into_iter()
            .find(|(pid, line)| !running.contains(pid) && super::launched_place(line) == place)
        {
            break pid;
        }
        if let Ok(Ok(status)) = ended.try_recv()
            && !status.success()
        {
            bail!(
                "Vinegar ended with {status} before Studio started. Run `{}` in a terminal to see why",
                command_line(launcher)
            );
        }
        if let Some(error) = logged_error(logs, logged.as_ref()) {
            bail!("Vinegar could not start Studio: {error}");
        }
        if started.elapsed() > STUDIO_START_LIMIT {
            bail!(
                "Vinegar has not started Studio within {} s. Its first run downloads Wine and Studio: wait until its window has gone, then retry",
                STUDIO_START_LIMIT.as_secs()
            );
        }
        thread::sleep(Duration::from_millis(50));
    };
    if let Some((file, folder)) = file.zip(folder)
        && let Err(error) = fs::metadata(format!("/proc/{pid}/root{}", file.display()))
        && error.kind() == ErrorKind::NotFound
    {
        crate::studio::input::terminate_studio_process(pid)?;
        bail!(
            "The Vinegar that already runs cannot read {folder}. Run `flatpak override --user --filesystem={folder} {FLATPAK_APP}`, close the Studios it has open, then retry",
            folder = folder.display()
        );
    }
    Ok(pid)
}

/// Ends what a Studio that was closed by force leaves in its sandbox. The next
/// Studio, in a sandbox of its own, would run on the Wine of that one, which
/// reaches no program outside of its sandbox.
fn end_remains() {
    let started = Instant::now();
    while started.elapsed() < REMAINS_LIMIT {
        let mut left = sandboxed();
        // One that holds nothing yet only starts.
        let used = left.iter().filter(|process| process.program != "bwrap");
        let used = used.map(|process| process.sandbox.clone());
        let used = used.collect::<HashSet<_>>();
        left.retain(|process| used.contains(&process.sandbox));
        if left.is_empty() {
            return;
        }
        let runs = |wanted: &str| left.iter().any(|process| process.program == wanted);
        // Wine's server writes the registry before it ends.
        let (ended, signal) = if runs("wineserver") {
            ("wineserver", libc::SIGTERM)
        } else {
            ("", libc::SIGKILL)
        };
        // Vinegar ends by itself after its last Studio.
        for process in left.iter().filter(|_| !runs("vinegar")) {
            if process.program.ends_with(ended) {
                // SAFETY: the signal goes to a process of this user's Vinegar.
                unsafe { libc::kill(process.pid, signal) };
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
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
    let processes = fs::read_dir("/proc").into_iter().flatten().flatten();
    processes
        .filter_map(|process| {
            let process = process.file_name().into_string().ok()?;
            let program = fs::read_to_string(format!("/proc/{process}/comm")).ok()?;
            Some(Sandboxed {
                sandbox: sandbox(&process)?,
                pid: process.parse().ok()?,
                program: program.trim_end().to_string(),
            })
        })
        .collect()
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

/// The error Vinegar shows in a window of its own, logged after `before`.
fn logged_error(logs: &Path, before: Option<&(PathBuf, u64)>) -> Option<String> {
    let now = log_end(logs)?;
    if Some(&now) == before {
        return None;
    }
    let mut log = fs::File::open(&now.0).ok()?;
    if let Some((_, length)) = before.filter(|(path, _)| *path == now.0) {
        log.seek(SeekFrom::Start(*length)).ok()?;
    }
    let mut added = Vec::new();
    log.read_to_end(&mut added).ok()?;
    let added = String::from_utf8_lossy(&added);
    let (_, error) = added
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
    let Ok(processes) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    processes
        .flatten()
        .filter_map(|process| {
            let pid = process.file_name().to_str()?.parse().ok()?;
            Some((pid, studio_line(pid)?))
        })
        .collect()
}

fn studio_line(pid: u32) -> Option<String> {
    let line = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    studio_command_line(&String::from_utf8_lossy(&line))
}

fn studio_command_line(line: &str) -> Option<String> {
    let mut arguments = line
        .trim_end_matches('\0')
        .split('\0')
        .skip_while(|argument| program(argument).starts_with("wine"));
    let studio = arguments.next()?;
    program(studio)
        .eq_ignore_ascii_case("RobloxStudioBeta.exe")
        .then(|| {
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

/// The place file a Studio has open: the one it was started with, else the one
/// its log says it opened last.
pub(crate) fn place_file(pid: u32) -> Option<PathBuf> {
    match super::launched_place(&studio_line(pid)?) {
        Some(started_with) => started_with.file,
        None => linux_path(&crate::studio::diagnosis::opened_place(pid)?),
    }
}

/// The file a path on Wine's `Z:` drive, its name for `/`, leads to.
fn linux_path(path: &str) -> Option<PathBuf> {
    let path = path.strip_prefix(['Z', 'z'])?.strip_prefix(':')?;
    path.starts_with(['/', '\\'])
        .then(|| PathBuf::from(path.replace('\\', "/")))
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
    roblox_directory_in(&folders().collect::<Vec<_>>())
}

/// Where Vinegar keeps its things, as a command of its own and as the Flatpak.
pub(super) fn folders() -> impl Iterator<Item = PathBuf> {
    homes(DATA).into_iter().flatten()
}

const DATA: [&str; 3] = ["XDG_DATA_HOME", ".local/share", "data"];
const CACHE: [&str; 3] = ["XDG_CACHE_HOME", ".cache", "cache"];

fn homes([variable, own, flatpak]: [&str; 3]) -> Option<[PathBuf; 2]> {
    let home = PathBuf::from(env::var_os("HOME")?);
    let own = env::var_os(variable).map_or_else(|| home.join(own), PathBuf::from);
    let flatpak = home.join(".var/app").join(FLATPAK_APP).join(flatpak);
    Some([own, flatpak].map(|home| home.join("vinegar")))
}

/// Vinegar keeps the folder in its own; a prefix from before it did so holds
/// it for its Windows user.
fn roblox_directory_in(vinegars: &[PathBuf]) -> Option<PathBuf> {
    vinegars
        .iter()
        .flat_map(|vinegar| {
            let users = fs::read_dir(vinegar.join("prefixes/studio/drive_c/users"));
            let users = users.into_iter().flatten().flatten();
            users
                .map(|user| user.path().join("AppData/Local"))
                .chain([vinegar.join("appdata")])
        })
        .map(|local| local.join("Roblox"))
        .filter(|roblox| roblox.is_dir())
        .max_by_key(|roblox| {
            fs::metadata(roblox.join("logs"))
                .and_then(|logs| logs.modified())
                .unwrap_or(UNIX_EPOCH)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    struct StandIn(PathBuf);

    impl StandIn {
        fn new(name: &str, program: &str, script: &str) -> Self {
            let folder = env::temp_dir().join(format!("renium-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&folder);
            fs::create_dir_all(&folder).unwrap();
            let path = folder.join(program);
            fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            symlink("/bin/sh", folder.join("RobloxStudioBeta.exe")).unwrap();
            fs::write(folder.join("My Game.rbxl"), "").unwrap();
            Self(folder)
        }
    }

    impl Drop for StandIn {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const STUDIO: &str =
        r#""${0%/*}/RobloxStudioBeta.exe" -c 'while :; do sleep 0.2; done' "$@" &"#;

    #[test]
    fn vinegar_opens_a_place_and_its_studio_is_found_and_closed() {
        for (name, program, script) in [
            ("vinegar", "vinegar", format!("shift; {STUDIO}")),
            (
                "flatpak",
                "flatpak",
                format!(
                    r#"[ "$1" = info ] && exit 0; [ "$2" = "--filesystem=${{0%/*}}" ] || exit 3; shift 4; {STUDIO}"#
                ),
            ),
        ] {
            let home = StandIn::new(name, program, &script);
            let file = home.0.join("My Game.rbxl");
            let launcher = launcher(home.0.as_os_str()).unwrap();
            assert_eq!(launcher, home.0.join(program));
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
    fn what_is_missing_is_named() {
        let home = StandIn::new("no-app", "flatpak", "exit 1");
        let error = launcher(home.0.as_os_str()).unwrap_err().to_string();
        assert!(
            error.contains("flatpak install flathub org.vinegarhq.Vinegar"),
            "{error}"
        );
        let [flatpak, logs] = ["flatpak", "logs"].map(|name| home.0.join(name));
        let error = start(&flatpak, &[], &logs).unwrap_err().to_string();
        assert!(
            error.contains("flatpak run org.vinegarhq.Vinegar"),
            "{error}"
        );
        fs::create_dir_all(&logs).unwrap();
        fs::write(logs.join("a.log"), "18:10:53 ERR Error! err=old\n").unwrap();
        fs::write(
            &flatpak,
            r#"#!/bin/sh
echo '18:10:54 ERR Error! err="setup: Get \"https://a.b\": no route"' >> "${0%/*}/logs/a.log"
sleep 5
"#,
        )
        .unwrap();
        let error = start(&flatpak, &[], &logs).unwrap_err().to_string();
        assert_eq!(
            error,
            "Vinegar could not start Studio: setup: Get \"https://a.b\": no route"
        );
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
        assert_eq!(roblox_directory_in(&[own.clone(), flatpak.clone()]), None);
        let old = own.join("prefixes/studio/drive_c/users/u/AppData/Local/Roblox");
        fs::create_dir_all(old.join("logs")).unwrap();
        assert_eq!(
            roblox_directory_in(&[own.clone(), flatpak.clone()]),
            Some(old)
        );
        thread::sleep(Duration::from_millis(20));
        let new = flatpak.join("appdata/Roblox");
        fs::create_dir_all(new.join("logs")).unwrap();
        assert_eq!(roblox_directory_in(&[own, flatpak]), Some(new));
    }
}
