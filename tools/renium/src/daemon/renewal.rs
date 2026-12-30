//! A daemon serves for days, and what Renium, the system or a driver in it
//! never gives back stays until its process ends. One that holds too much at
//! rest therefore starts another in its place, which takes over the ports, the
//! Studios and Live Sync, and ends.

use std::ffi::OsString;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::Value;

use super::{
    hold_start_turn, holds_ports, is_default_daemon, memory, retire_daemon_record,
    spawn_shared_daemon,
};
use crate::app::output::log_global;
use crate::app::update;
use crate::automation::State;
use crate::studio::automation::recording;
use crate::studio::bridge::{BRIDGE_ROLE_EDIT, BridgeServer};
use crate::studio::line;

/// The largest places leave less than a third of this in a daemon at rest.
const MOST_HELD: u64 = 2 << 30;
const LOOK_EVERY: Duration = Duration::from_secs(10);
/// Then it looks between two requests too, if they leave no quiet moment.
const LOOK_LATEST: Duration = Duration::from_secs(60);
const QUIET: Duration = Duration::from_secs(2);
/// The requests of one command follow each other sooner.
const BETWEEN: Duration = Duration::from_millis(250);
/// A place that needs this much by itself must not renew its daemon in a row.
const SETTLED: Duration = Duration::from_secs(300);
pub(crate) const TAKES_TO_END: Duration = Duration::from_secs(20);
/// How long nobody has asked anything of a daemon that nobody needs.
pub(super) const LEFT_AFTER: Duration = Duration::from_secs(60);

pub(super) struct Renewal {
    looked: Instant,
    most_held: u64,
}

impl Renewal {
    /// `RENIUM_MOST_HELD_MB` sets another limit for tests.
    pub(super) fn new() -> Self {
        let named = std::env::var("RENIUM_MOST_HELD_MB").ok();
        let named = named.and_then(|value| value.parse::<u64>().ok());
        Self {
            looked: Instant::now(),
            most_held: named.map_or(MOST_HELD, |megabytes| megabytes << 20),
        }
    }

    /// Whether another daemon was started, for which this one has to end. With
    /// its `record` commands wait until that one serves.
    pub(super) fn done(
        &mut self,
        bridge: &BridgeServer,
        state: &State,
        record: &dyn Fn(u32) -> Result<()>,
    ) -> bool {
        let works = || recording::runs() || bridge.works() || line::is_used();
        let since = self.looked.elapsed();
        let quiet = if since < LOOK_LATEST { QUIET } else { BETWEEN };
        if since < LOOK_EVERY
            || memory::quiet_for().is_none_or(|passed| passed < quiet)
            || (memory::uptime() < SETTLED && self.most_held == MOST_HELD)
            || works()
        {
            return false;
        }
        self.looked = Instant::now();
        let used = || {
            let mut clients = bridge.list_bridge_clients().into_iter();
            quiet < QUIET
                || clients.any(|client| client["role"] != BRIDGE_ROLE_EDIT)
                || !state.collab().is_idle()
        };
        let held = memory::held();
        if held < self.most_held || (held < 2 * self.most_held && used()) {
            return false;
        }
        memory::drop_caches();
        let held = memory::held();
        if held < self.most_held || works() || !memory::stop_serving(quiet, |_| true) {
            return false;
        }
        let started = start_successor().and_then(record);
        let said = match &started {
            Ok(()) => "another one takes over".to_string(),
            Err(error) => {
                memory::serve_on();
                format!("another one could not be started: {error:#}")
            }
        };
        log_global(
            1,
            format_args!(
                "[renium] the daemon holds {} MB at rest after {} minutes: {said}",
                held >> 20,
                memory::uptime().as_secs() / 60
            ),
        );
        started.is_ok()
    }
}

/// Time for the commands that still find this daemon to ask it.
const FOUND: Duration = Duration::from_millis(200);
const ANSWERED: Duration = Duration::from_millis(50);

/// Whether this daemon has to end because nobody needs it: no record leads to
/// it, or it has a name of its own and its projects are gone. The next command
/// that asks for the name starts it again.
pub(super) fn is_left(
    bridge: &BridgeServer,
    state: &State,
    paths: &[PathBuf],
    record: &dyn Fn(u32) -> Result<()>,
) -> bool {
    if memory::quiet_for().is_none_or(|passed| passed < LEFT_AFTER)
        || bridge.works()
        || recording::runs()
        || line::is_used()
        || !state.collab().is_idle()
        || !bridge.list_bridge_clients().is_empty()
    {
        return false;
    }
    let is_found = paths.iter().any(|path| leads_here(path));
    if is_found && (is_default_daemon() || !state.lost_its_projects()) {
        return false;
    }
    if is_found {
        for path in paths {
            let _ = retire_daemon_record(path);
        }
        std::thread::sleep(FOUND);
    }
    if memory::stop_serving(LEFT_AFTER, |_| true) {
        return true;
    }
    if is_found {
        let _ = record(std::process::id());
    }
    false
}

/// Whether the record at `path` is the one of this daemon.
fn leads_here(path: &Path) -> bool {
    let record = std::fs::read(path).ok();
    let record = record.and_then(|text| serde_json::from_slice::<Value>(&text).ok());
    record.is_some_and(|record| record["pid"] == std::process::id())
}

/// Ends once the commands that still found this daemon are told to wait for the
/// next one.
pub(super) fn end_for_another() -> ! {
    std::thread::sleep(FOUND);
    end()
}

/// Ends once those that asked have their answer.
pub(crate) fn end_soon() {
    std::thread::spawn(|| {
        std::thread::sleep(ANSWERED);
        end()
    });
}

/// Ends without the cleanup of drivers and libraries, during which the system
/// takes connections that nobody serves.
pub(super) fn end() -> ! {
    // SAFETY: nothing of this process is used any more.
    #[cfg(unix)]
    unsafe {
        libc::_exit(0)
    }
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        TerminateProcess(GetCurrentProcess(), 0);
        std::process::exit(0)
    }
}

fn start_successor() -> Result<u32> {
    update::refuse_during_install()?;
    let executable = crate::system::files::resolved_current_executable()
        .context("Cannot locate the Renium executable")?;
    let arguments = crate::system::arguments().into_iter().skip(1);
    let arguments = successor_arguments(arguments, std::process::id());
    let arguments = arguments.iter().map(OsString::as_os_str);
    Ok(spawn_shared_daemon(
        &executable,
        &arguments.collect::<Vec<_>>(),
    )?)
}

/// The command line of the daemon after the one with these `arguments`.
fn successor_arguments(arguments: impl Iterator<Item = OsString>, after: u32) -> Vec<OsString> {
    let mut arguments = arguments;
    let mut kept = Vec::new();
    while let Some(argument) = arguments.next() {
        if argument == "--report-port" || argument == "--after" {
            arguments.next();
        } else {
            kept.push(argument);
        }
    }
    kept.extend(["--after".into(), after.to_string().into()]);
    kept
}

/// Waits until the daemon before this one is gone, whose ports it takes, and
/// until no install runs.
pub(super) fn take_over_from(before: u32) -> Result<Option<File>> {
    let started = Instant::now();
    loop {
        let late = started.elapsed() > TAKES_TO_END;
        let gone = late || !holds_ports(before);
        match gone.then(hold_start_turn) {
            Some(turn) if late || turn.is_ok() => return turn,
            _ => std::thread::sleep(Duration::from_millis(5)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_record_with_its_pid_leads_to_a_daemon() {
        let folder = crate::tests::support::temp_dir("leads-here");
        let path = folder.join("daemon-left.json");
        for (pid, here) in [(std::process::id(), true), (std::process::id() + 1, false)] {
            std::fs::write(&path, format!("{{\"pid\":{pid}}}")).unwrap();
            assert_eq!(leads_here(&path), here);
        }
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(!leads_here(&path));
    }

    #[test]
    fn a_successor_gets_the_command_line_of_the_first() {
        let words = |line: &str| line.split(' ').map(OsString::from).collect::<Vec<_>>();
        let first = "bd --ports 8781,8782 --control-port 8780 --report-port 51000";
        let second = "bd --ports 8781,8782 --control-port 8780 --after 7";
        assert_eq!(
            successor_arguments(words(first).into_iter(), 7),
            words(second)
        );
        let third = "bd --ports 8781,8782 --control-port 8780 --after 9";
        assert_eq!(
            successor_arguments(words(second).into_iter(), 9),
            words(third)
        );
    }
}
