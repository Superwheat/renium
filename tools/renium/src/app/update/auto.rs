//! The default daemon installs a newer release by itself once Renium is idle:
//! no Studio is connected, nothing has asked it for anything for a while, and
//! it is the only Renium process left. An update stops every daemon and
//! installs the editor extension, so it waits for anything else of Renium that
//! runs, whichever copy that is.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use super::{
    env_truthy, install_bytes, lifecycle_state_dir, managed_core_root, newer_than_running,
    resolved_current_executable,
};
use crate::app::output::log_global;
use crate::app::timing::current_millis;

/// The Studio action of an unattended update: close none, give up if one is connected.
pub(crate) const NO_STUDIO: &str = "none";
/// Has a daemon end as soon as it serves no work.
pub(crate) const END_WHEN_SERVED: &str = "endWhenServed";
const QUIET_BEFORE_INSTALL: Duration = Duration::from_secs(5 * 60);
const RETRY_AFTER_MS: u128 = 6 * 60 * 60 * 1000;
const WORKERS: [&str; 4] = [
    "audio-worker",
    "audio-global-worker",
    "fps-worker",
    "fps-global-worker",
];

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    #[serde(default)]
    disabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    attempted_at_unix_ms: Option<u128>,
}

fn record_path() -> Result<PathBuf> {
    Ok(lifecycle_state_dir()?.join("auto-update.json"))
}

fn read_record() -> Record {
    record_path()
        .ok()
        .and_then(|path| fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn write_record(record: &Record) -> Result<()> {
    install_bytes(&record_path()?, &serde_json::to_vec(record)?)
}

pub(super) fn set_enabled(enabled: bool) -> Result<()> {
    write_record(&Record {
        disabled: !enabled,
        ..read_record()
    })
}

pub(super) fn enabled() -> bool {
    !env_truthy(std::env::var_os("RENIUM_NO_AUTO_UPDATE").as_deref()) && !read_record().disabled
}

/// Whether `version` may be tried now: a failed install is not repeated for hours.
fn due(record: &Record, version: &str, now: u128) -> bool {
    record.version.as_deref() != Some(version)
        || record
            .attempted_at_unix_ms
            .is_none_or(|attempted| now < attempted || now - attempted >= RETRY_AFTER_MS)
}

/// Whether a process with this command line is one the daemon itself keeps:
/// the argument after the program names a worker.
pub(super) fn is_worker(command_line: &str) -> bool {
    subcommand(command_line).is_some_and(|command| WORKERS.contains(&command))
}

pub(crate) fn subcommand(command_line: &str) -> Option<&str> {
    let line = command_line.trim_start();
    let arguments = match line.strip_prefix('"') {
        Some(quoted) => quoted.split_once('"').map(|(_, rest)| rest),
        None => line.split_once(char::is_whitespace).map(|(_, rest)| rest),
    };
    arguments
        .and_then(|arguments| arguments.split_whitespace().next())
        .map(|argument| argument.trim_matches('"'))
}

/// Every other Renium process on the machine, with its command line.
#[cfg(windows)]
pub(crate) fn other_processes() -> Vec<(u32, String)> {
    super::renium_processes()
        .into_iter()
        .map(|(pid, image)| {
            let command_line = crate::studio::performance::process_command_line(pid);
            (pid, command_line.unwrap_or(image))
        })
        .collect()
}

/// Every other Renium process on the machine, with its command line. A list
/// that `ps` does not give counts as one: nothing is known to be idle.
#[cfg(unix)]
pub(crate) fn other_processes() -> Vec<(u32, String)> {
    let listed = Command::new("ps")
        .args(["-axww", "-o", "pid=,args="])
        .output()
        .ok()
        .filter(|output| output.status.success());
    let Some(output) = listed else {
        return vec![(0, "a process that `ps` could not list".to_string())];
    };
    let own = std::process::id();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let (pid, command_line) = line.trim_start().split_once(char::is_whitespace)?;
            let pid = pid.parse::<u32>().ok()?;
            let program = std::path::Path::new(command_line.split_whitespace().next()?);
            let renium = match program.file_name()?.to_str()? {
                "renium" => true,
                // Other programs are called `rbx` too: one counts unless it
                // is known to be something else.
                "rbx" => fs::read_link(format!("/proc/{pid}/exe"))
                    .or_else(|_| fs::canonicalize(program))
                    .ok()
                    .is_none_or(|image| image.file_name().is_some_and(|name| name == "renium")),
                _ => false,
            };
            (pid != own && renium).then(|| (pid, command_line.trim().to_string()))
        })
        .collect()
}

/// What else of Renium runs besides `allowed` and the daemon's workers.
fn other_work(allowed: &[u32]) -> Option<String> {
    for (name, pid) in crate::project::workflows::running_daemons() {
        if !allowed.contains(&pid) {
            return Some(format!("daemon {name} (pid {pid})"));
        }
    }
    other_processes()
        .into_iter()
        .find(|(pid, command_line)| !allowed.contains(pid) && !is_worker(command_line))
        .map(|(pid, command_line)| {
            let shown = command_line.chars().take(120).collect::<String>();
            format!("{shown} (pid {pid})")
        })
}

fn refuse_other_work(allowed: &[u32]) -> Result<()> {
    if let Some(other) = other_work(allowed) {
        bail!("Renium is in use by {other}; the update waits until it has ended");
    }
    Ok(())
}

/// An unattended `rbx upd apply` runs beside the default daemon that started it.
pub(super) fn refuse_when_busy() -> Result<()> {
    let mut allowed = vec![std::process::id()];
    allowed.extend(
        crate::project::workflows::running_daemons()
            .into_iter()
            .filter(|(name, _)| name == "default")
            .map(|(_, pid)| pid),
    );
    refuse_other_work(&allowed)
}

/// Starts the install of `version` when the daemon that asks is all that is
/// left of Renium. Returns whether it started one.
pub(crate) fn install_when_idle(
    version: &str,
    studio_connected: bool,
    quiet_for: Option<Duration>,
) -> bool {
    // `RENIUM_AUTO_UPDATE_QUIET_MS` sets another wait for tests.
    let quiet_before_install = std::env::var("RENIUM_AUTO_UPDATE_QUIET_MS")
        .ok()
        .and_then(|value| value.parse().ok())
        .map_or(QUIET_BEFORE_INSTALL, Duration::from_millis);
    if studio_connected
        || quiet_for.is_none_or(|quiet| quiet < quiet_before_install)
        || !newer_than_running(version)
        || !enabled()
    {
        return false;
    }
    let Ok(executable) = resolved_current_executable() else {
        return false;
    };
    if managed_core_root(&executable).is_none() {
        return false;
    }
    let record = read_record();
    let now = current_millis();
    if !due(&record, version, now) || other_work(&[std::process::id()]).is_some() {
        return false;
    }
    let attempt = Record {
        version: Some(version.to_string()),
        attempted_at_unix_ms: Some(now),
        ..record
    };
    if write_record(&attempt).is_err() {
        return false;
    }
    let mut command = Command::new(&executable);
    command
        .args(["upd", "apply", "--unattended"])
        .stdin(Stdio::null())
        .stdout(log_file().map_or_else(Stdio::null, Stdio::from))
        .stderr(log_file().map_or_else(Stdio::null, Stdio::from));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    match command.spawn() {
        Ok(_) => {
            log_global(
                3,
                format_args!(
                    "[renium] installing {version}: no Studio is connected and nothing else of Renium runs"
                ),
            );
            true
        }
        Err(error) => {
            log_global(
                3,
                format_args!("[renium] could not start the install of {version}: {error}"),
            );
            false
        }
    }
}

/// What the unattended install printed last, beside the daemon's log.
fn log_file() -> Option<fs::File> {
    let path = crate::app::output::daemon_log_path()?.with_file_name("auto-update.log");
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_install_is_retried_after_hours_and_a_newer_release_at_once() {
        let record = Record {
            disabled: false,
            version: Some("1.2.3".to_string()),
            attempted_at_unix_ms: Some(1_000_000),
        };
        assert!(!due(&record, "1.2.3", 1_000_000 + RETRY_AFTER_MS - 1));
        assert!(due(&record, "1.2.3", 1_000_000 + RETRY_AFTER_MS));
        assert!(due(&record, "1.2.3", 999_999));
        assert!(due(&record, "1.2.4", 1_000_001));
        assert!(due(&Record::default(), "1.2.3", 0));
    }

    #[test]
    fn the_daemons_own_workers_do_not_count_as_use() {
        assert!(is_worker(
            r#""C:\Renium\bin\rbx.exe" audio-global-worker --pid 4"#
        ));
        assert!(is_worker(
            "/home/u/.local/share/renium/renium fps-worker 12"
        ));
        assert!(!is_worker(r#""C:\Renium\bin\renium.exe" mcp"#));
        assert!(!is_worker("renium bd --ports 8781,8782"));
        assert!(is_worker("rbx.exe fps-global-worker"));
        assert!(!is_worker("rbx f fps-worker"));
        assert!(!is_worker(
            r#""C:\Program Files\Renium\rbx.exe" f "audio-worker""#
        ));
        assert!(!is_worker("renium"));
    }

    #[test]
    fn switching_off_keeps_the_last_attempt() {
        let record = Record {
            disabled: true,
            version: Some("1.2.3".to_string()),
            attempted_at_unix_ms: Some(5),
        };
        let text = serde_json::to_string(&record).unwrap();
        assert_eq!(
            text,
            r#"{"disabled":true,"version":"1.2.3","attemptedAtUnixMs":5}"#
        );
        let read: Record = serde_json::from_str("{}").unwrap();
        assert!(!read.disabled && read.version.is_none());
    }

    /// The installed program is this test program here, which refuses the words
    /// of an update, and `ps` lists what the test says.
    #[cfg(unix)]
    #[test]
    fn a_release_installs_by_itself_once_nothing_else_of_renium_runs() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let test = "app::update::auto::tests::a_release_installs_by_itself_once_nothing_else_of_renium_runs";
        if !crate::tests::support::runs_for_a_new_user(test) {
            return;
        }
        let folder = crate::tests::support::program_dir("auto-update");
        let program = resolved_current_executable().unwrap();
        symlink(program.parent().unwrap(), folder.join("renium")).unwrap();
        let listed = folder.join("listed");
        let runs = |line: &str| fs::write(&listed, line).unwrap();
        runs("");
        let ps = folder.join("ps");
        fs::write(&ps, format!("#!/bin/sh\ncat '{}'\n", listed.display())).unwrap();
        fs::set_permissions(&ps, fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:/usr/bin:/bin", folder.display());
        // SAFETY: this test is alone in its process.
        unsafe { std::env::set_var("PATH", path) };

        let (newer, quiet) = ("99.0.0", Some(QUIET_BEFORE_INSTALL));
        let of = |version| install_when_idle(version, false, quiet);
        assert!(!of(newer), "not a program of a folder of its own");
        // SAFETY: as above.
        unsafe { std::env::set_var("XDG_DATA_HOME", &folder) };
        assert!(!install_when_idle(newer, true, quiet), "a Studio is open");
        let soon = QUIET_BEFORE_INSTALL - Duration::from_secs(1);
        assert!(!install_when_idle(newer, false, Some(soon)));
        assert!(!install_when_idle(newer, false, None), "it serves");
        assert!(!of("0.0.1") && !of(env!("CARGO_PKG_VERSION")));
        set_enabled(false).unwrap();
        assert!(!of(newer), "switched off");
        set_enabled(true).unwrap();
        let said = crate::app::output::daemon_log_path()
            .unwrap()
            .with_file_name("auto-update.log");
        fs::create_dir_all(said.parent().unwrap()).unwrap();
        runs("  4 /opt/renium mcp\n");
        assert!(!of(newer), "an agent uses it");
        assert!(read_record().version.is_none());

        let own = std::process::id();
        runs(&format!(
            "{own} renium bd\n 5 renium fps-worker\n 6 vim renium\n"
        ));
        assert!(of(newer));
        let started = std::time::Instant::now();
        while !fs::read_to_string(&said).is_ok_and(|said| said.contains("unattended")) {
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "no install ran"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!of(newer), "the same one again at once");
        assert!(of("99.0.1"));
    }
}
