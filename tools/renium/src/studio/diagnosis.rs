use std::cmp::Ordering;
use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use semver::Version;
use serde_json::{Value, json};

use crate::app::build::VERSION;
use crate::app::setup::{PLUGIN_ASSET_NAME, roblox_plugins_dir, studio_user_dir};
use crate::automation::StudioReopenTarget;
#[cfg(target_os = "linux")]
use crate::project::workflows::vinegar;
use crate::project::workflows::{StudioWindow, place_windows, studio_windows};
use crate::studio::headless;
use crate::studio::renium::Kind;

pub(crate) struct StudioProcess {
    pub(crate) pid: u32,
    pub(crate) started_unix: Option<u64>,
    pub(crate) title: Option<String>,
}

#[cfg(windows)]
fn process_list(titles: bool) -> Vec<StudioProcess> {
    let running = crate::system::processes::running().unwrap_or_default();
    let studios = running
        .into_iter()
        .filter(|process| process.is_studio() && !headless::is_foreign(&process.name, process.pid));
    studios
        .map(|process| StudioProcess {
            pid: process.pid,
            started_unix: studio_process_started_unix(process.pid),
            title: titles
                .then(|| crate::studio::input::studio_window_title(process.pid).ok())
                .flatten(),
        })
        .collect()
}

/// The processes that run, and whether each is Studio.
#[cfg(target_os = "macos")]
pub(crate) fn running_processes() -> Vec<(u32, bool)> {
    // SAFETY: without a buffer the call only counts.
    let running = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    // More may start before the next call.
    let mut pids = vec![0; usize::try_from(running).unwrap_or(0) + 64];
    let size = size_of_val(pids.as_slice()) as libc::c_int;
    // SAFETY: at most `size` bytes are written, which `pids` has.
    let listed = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
    pids.truncate(usize::try_from(listed).unwrap_or(0));
    pids.sort_unstable();
    pids.into_iter()
        .map(|pid| {
            let program = crate::studio::native::serializer::process_executable_path(pid);
            let studio = program.is_ok_and(|program| {
                crate::studio::is_studio(&program)
                    && !headless::is_foreign(&program.to_string_lossy(), pid)
            });
            (pid, studio && runs_a_program_of_its_own(pid))
        })
        .collect()
}

/// False for the copy of a process that one program starts another from: it
/// looks like the process itself for a moment.
#[cfg(target_os = "macos")]
pub(crate) fn runs_a_program_of_its_own(pid: u32) -> bool {
    /// "process has called exec" in `sys/proc_info.h`.
    const PROC_FLAG_EXEC: u32 = 0x4000;
    crate::daemon::process_info(pid).is_some_and(|info| info.pbi_flags & PROC_FLAG_EXEC != 0)
}

#[cfg(target_os = "macos")]
fn process_list(titles: bool) -> Vec<StudioProcess> {
    running_processes()
        .into_iter()
        .filter(|(_, studio)| *studio)
        .map(|(pid, _)| StudioProcess {
            pid,
            started_unix: studio_process_started_unix(pid),
            title: titles
                .then(|| crate::studio::input::studio_window_title(pid).ok())
                .flatten(),
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn process_list(titles: bool) -> Vec<StudioProcess> {
    vinegar::studios()
        .into_iter()
        .map(|(pid, _)| StudioProcess {
            pid,
            started_unix: vinegar::started_unix(pid),
            title: titles
                .then(|| crate::editor::review::local_place_path_for_pid(pid))
                .flatten()
                .map(|file| file.display().to_string()),
        })
        .collect()
}

pub(crate) fn studio_processes() -> Vec<StudioProcess> {
    #[cfg(test)]
    if let Some(windows) = crate::project::workflows::TEST_STUDIO_WINDOWS.get() {
        let process = |(pid, _, started_unix)| StudioProcess {
            pid,
            started_unix,
            title: None,
        };
        return windows().into_iter().map(process).collect();
    }
    process_list(true)
}

#[cfg(target_os = "macos")]
pub(crate) fn studio_process_started_unix(pid: u32) -> Option<u64> {
    crate::daemon::process_info(pid).map(|info| info.pbi_start_tvsec)
}

#[cfg(target_os = "linux")]
pub(crate) use vinegar::started_unix as studio_process_started_unix;

#[cfg(windows)]
pub(crate) fn studio_process_started_unix(pid: u32) -> Option<u64> {
    let ticks = crate::app::update::process_start_identity(pid)?;
    let since_epoch = (ticks.parse::<u64>().ok()?).checked_sub(116_444_736_000_000_000)?;
    Some(since_epoch / 10_000_000)
}

pub(crate) fn studio_process_ids() -> Vec<u32> {
    process_list(false)
        .into_iter()
        .map(|process| process.pid)
        .collect()
}

pub(crate) fn studio_log_directory() -> Option<PathBuf> {
    #[cfg(windows)]
    let logs = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Roblox/logs");
    #[cfg(target_os = "macos")]
    let logs = PathBuf::from(std::env::var_os("HOME")?).join("Library/Logs/Roblox");
    #[cfg(target_os = "linux")]
    let logs = vinegar::roblox_directory()?.join("logs");
    Some(logs)
}

/// Wine gives Studio a pid of its own, so its log does not tell whose it is.
#[cfg(target_os = "linux")]
pub(crate) fn studio_log_for_process(pid: u32, _started_unix: Option<u64>) -> Option<PathBuf> {
    vinegar::log_file(pid)
}

// Studio names its process near the top of each log, for example
// "Constructing UIThreadNotifier for process '4700' ...".
/// The process marker sits in a Studio log's first lines.
#[cfg(not(target_os = "linux"))]
const LOG_HEAD_BYTES: u64 = 8 * 1024;

#[cfg(not(target_os = "linux"))]
pub(crate) fn studio_log_for_process(pid: u32, started_unix: Option<u64>) -> Option<PathBuf> {
    let marker = format!("for process '{pid}'");
    let mut found: Option<(u64, PathBuf)> = None;
    let folder = headless::of(pid).and_then(|session| session.log_folder());
    let folder = folder.or_else(studio_log_directory)?;
    for entry in std::fs::read_dir(folder).ok()?.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !name.contains("Studio") || !name.ends_with(".log") {
            continue;
        }
        let created = entry
            .metadata()
            .ok()
            .and_then(|metadata| metadata.created().ok())
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |time| time.as_secs());
        // A reused PID must not match the log of an older Studio, and a log
        // created long after this process started belongs to a later one.
        if started_unix.is_some_and(|started| created + 300 < started || created > started + 120) {
            continue;
        }
        let mut head = Vec::new();
        let Ok(file) = std::fs::File::open(&path) else {
            continue;
        };
        if file.take(LOG_HEAD_BYTES).read_to_end(&mut head).is_err() {
            continue;
        }
        if String::from_utf8_lossy(&head).contains(&marker)
            && found.as_ref().is_none_or(|(time, _)| created >= *time)
        {
            found = Some((created, path));
        }
    }
    found.map(|(_, path)| path)
}

/// Why the latest place open of this Studio failed, read from its log, or None
/// when it opened a place or has not finished trying.
/// The startup part of a Studio log: every state the diagnosis reads (place
/// open, hang, sign-in) is logged in the first megabyte, and a long session's
/// log runs to tens of megabytes.
const LOG_STARTUP_BYTES: u64 = 1024 * 1024;

fn studio_log_startup(pid: u32, started_unix: Option<u64>) -> Option<String> {
    log_startup(&studio_log_for_process(pid, started_unix)?)
}

fn log_startup(log: &Path) -> Option<String> {
    let file = std::fs::File::open(log).ok()?;
    let mut head = Vec::new();
    file.take(LOG_STARTUP_BYTES).read_to_end(&mut head).ok()?;
    Some(String::from_utf8_lossy(&head).into_owned())
}

/// More than most tests log.
const LOG_END_BYTES: u64 = 4 * 1024 * 1024;

pub(crate) fn studio_log_end(pid: u32) -> Option<String> {
    log_end(&studio_log_for_process(
        pid,
        studio_process_started_unix(pid),
    )?)
}

fn log_end(log: &Path) -> Option<String> {
    log_back_to(log, |_| true)
}

/// The end of a log, from before the place that `holds` looks for.
fn log_back_to(log: &Path, holds: impl Fn(&str) -> bool) -> Option<String> {
    let mut file = std::fs::File::open(log).ok()?;
    let length = file.metadata().ok()?.len();
    let mut bytes = LOG_END_BYTES;
    loop {
        let start = length.saturating_sub(bytes);
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut end = Vec::new();
        file.read_to_end(&mut end).ok()?;
        let end = String::from_utf8_lossy(&end);
        let whole = match start {
            0 => &*end,
            _ => end.split_once('\n').map_or("", |(_, lines)| lines),
        };
        if start == 0 || holds(whole) {
            return Some(whole.to_owned());
        }
        bytes *= 4;
    }
}

/// Whether a line of a log begins an entry. A message of several lines goes on
/// without a stamp.
fn is_stamped(line: &str) -> bool {
    line.get(10..11) == Some("T")
}

/// Why this Studio could not save its place to the file, for a save that began
/// at some moment, in Studio's own words.
pub(crate) fn failed_save(pid: u32, began: SystemTime) -> Option<String> {
    failed_save_in_log(&studio_log_end(pid)?, &log_stamp(began))
}

fn failed_save_in_log(text: &str, began: &str) -> Option<String> {
    let mut lines = (text.lines()).skip_while(|line| !is_stamped(line) || *line < began);
    let mut reason = String::new();
    while let Some(line) = lines.next() {
        if line.contains("displayLocalSaveResult - local save failure") {
            return Some(reason);
        }
        if let Some((_, message)) = line.split_once("Error saving file '") {
            let more = lines.clone().take_while(|line| !is_stamped(line));
            let told = [message].into_iter().chain(more).collect::<Vec<_>>();
            let told = told.join(" ");
            let words = told
                .split_once("' - ")
                .map_or(told.as_str(), |(_, why)| why);
            reason = words.split_whitespace().collect::<Vec<_>>().join(" ");
        }
    }
    None
}

/// How a test closed that was stopped at some moment.
#[derive(Default)]
pub(crate) struct Closing {
    /// What held it up, such as a script's `BindToClose`. The log of a Studio
    /// on a Mac does not say it.
    pub(crate) waits: Vec<String>,
    /// The game's errors from then on, as entries of a console. The test's own
    /// console is gone by then, and Studio shows none of `BindToClose`.
    pub(crate) errors: Vec<Value>,
}

/// A moment as a Studio log stamps its lines.
fn log_stamp(at: SystemTime) -> String {
    let millis = (at.duration_since(UNIX_EPOCH)).map_or(0, |since| since.subsec_millis());
    let stamp = crate::app::report::utc_stamp(at);
    format!("{}.{millis:03}", stamp.trim_end_matches('Z'))
}

/// Whether Studio itself ended the test that began at some moment, because its
/// player was kicked. It asks in a dialog whether the test goes on, and ends it
/// when the dialog of an earlier kick is still open.
pub(crate) fn a_kick_ended_the_test(pid: u32, began: SystemTime) -> bool {
    studio_log_end(pid).is_some_and(|log| a_kick_ended_it_in_log(&log, &log_stamp(began)))
}

fn a_kick_ended_it_in_log(text: &str, began: &str) -> bool {
    let clock = |line: &str| line.split(',').nth(1)?.parse::<f64>().ok();
    let (mut refused, mut ended) = (None, false);
    for line in text.lines() {
        if line.contains("ShowDialogAsync failed") && line.contains("PlayTestKickDialog") {
            refused = clock(line);
        } else if line.contains("[FLog::PlaySoloManager] stopPlaySoloImpl") {
            let refused = refused.zip(clock(line));
            ended = line >= began && refused.is_some_and(|(refused, now)| now - refused < 1.0);
        }
    }
    ended
}

/// How a test closed whose processes were `pids`, or one of a `session`.
pub(crate) fn closing(
    session: Option<&headless::Session>,
    pids: &HashSet<u32>,
    began: SystemTime,
) -> Closing {
    let logs = session.and_then(|session| session.logs(began));
    let logs = logs.unwrap_or_else(|| {
        let log = |pid: &u32| studio_log_for_process(*pid, studio_process_started_unix(*pid));
        pids.iter().filter_map(log).collect()
    });
    let began = log_stamp(began);
    let is_earlier = |log: &str| {
        let first = log.lines().find(|line| is_stamped(line));
        first.is_some_and(|line| line < began.as_str())
    };
    let mut closing = Closing::default();
    for log in logs {
        if let Some(log) = log_back_to(&log, is_earlier) {
            closing.waits.extend(close_waits_in_log(&log, &began));
            closing.errors.extend(errors_in_log(&log, &began));
        }
    }
    closing
}

/// What Studio logs when it starts a test inside the Edit window's process.
const TEST_STARTS: &str = "] initiatePlaySolo: ";

/// The errors that Studio `pid` logged from the start of its test until some
/// moment, as entries of a console.
pub(crate) fn errors_before(pid: u32, until: SystemTime) -> Vec<Value> {
    let log = studio_log_for_process(pid, studio_process_started_unix(pid));
    let log = log.and_then(|log| log_back_to(&log, |log| log.contains(TEST_STARTS)));
    errors_before_in_log(&log.unwrap_or_default(), &log_stamp(until))
}

fn errors_before_in_log(log: &str, until: &str) -> Vec<Value> {
    let is_before = |line: &&str| !is_stamped(line) || *line < until;
    let before = log.split_inclusive('\n').take_while(is_before);
    let log = &log[..before.map(str::len).sum()];
    errors_in_log(&log[log.rfind(TEST_STARTS).unwrap_or_default()..], "")
}

/// What Studio logs of a handler of `BindToClose` that raised an error.
const CLOSE_ERROR: &str = "[FLog::CloseDataModel] onBoundCloseFunctionError - ";

/// Whether a message names the line of a frame, `Script 'PATH', Line N`.
fn is_named_by(message: &str, frame: &str) -> bool {
    let (path, line) = frame.split_once("', Line ").unwrap_or_default();
    let line = line.split(' ').next().unwrap_or_default();
    let path = path.trim_start_matches("Script '");
    !line.is_empty() && message.contains(&format!("{path}:{line}:"))
}

fn errors_in_log(text: &str, began: &str) -> Vec<Value> {
    let mut lines = (text.lines()).skip_while(|line| !is_stamped(line) || *line < began);
    let mut errors = Vec::<Value>::new();
    while let Some(line) = lines.next() {
        let error = if let Some((_, message)) = line.split_once(CLOSE_ERROR) {
            // One raised before the handler waited was logged as any other too.
            errors.retain(|error| error["message"] != message);
            json!({ "level": "error", "message": message, "where": "in BindToClose" })
        } else if let Some((_, message)) = line.split_once("[FLog::CreatorError] Error: ") {
            let mut stack = (lines.clone())
                .take_while(|line| !line.contains("[FLog::CreatorError]"))
                .filter_map(|line| Some(line.split_once("[FLog::CreatorOutput] Info: ")?.1))
                .take_while(|said| *said != "Stack End")
                .filter(|said| said.starts_with("Script '"))
                .collect::<Vec<_>>();
            // One of the engine has neither, one of a script that does not
            // compile only the line.
            let line = message.split(':').nth(1).unwrap_or_default();
            if stack.is_empty() && line.parse::<u32>().is_err() {
                continue;
            }
            stack.retain(|frame| !is_named_by(message, frame));
            let place = Some(stack.join("\n")).filter(|place| !place.is_empty());
            json!({ "level": "error", "message": message, "where": place })
        } else {
            continue;
        };
        // Plugins end with the test as well.
        let text = error.to_string();
        if !text.contains(".rbxm") && !text.contains("cloud_") {
            errors.push(error);
        }
    }
    errors
}

struct CloseWait<'a> {
    what: &'a str,
    since: f64,
    ended: Option<(f64, &'a str)>,
}

/// Longer than any stop: such a wait is one of an earlier test.
const LONGEST_CLOSE_SECONDS: f64 = 60.0;

fn close_waits_in_log(text: &str, began: &str) -> Vec<String> {
    let mut waits = Vec::<CloseWait>::new();
    let mut now = 0.0;
    let mut raised = false;
    for line in text.lines() {
        let mut columns = line.splitn(3, ',');
        let (Some(stamp), Some(clock), Some(rest)) =
            (columns.next(), columns.next(), columns.next())
        else {
            continue;
        };
        let Ok(clock) = clock.parse::<f64>() else {
            continue;
        };
        now = clock;
        let failed = match std::mem::replace(&mut raised, line.contains(CLOSE_ERROR)) {
            true => "failed after",
            false => "was cut off after",
        };
        let Some((_, event)) = rest.split_once("[FLog::CloseDataModel] Drain: ") else {
            continue;
        };
        if let Some(what) = event.strip_prefix("waiting on ") {
            waits.push(CloseWait {
                what: what.strip_prefix("shutdown participant ").unwrap_or(what),
                since: clock,
                ended: None,
            });
            continue;
        }
        let ended = event.strip_prefix("completed ").map(|what| (what, "took"));
        let failed = event.strip_prefix("failed ").map(|what| (what, failed));
        if let Some((what, how)) = ended.or(failed)
            && let Some(at) = waits
                .iter()
                .position(|wait| wait.what == what && wait.ended.is_none())
        {
            if stamp < began {
                waits.remove(at);
            } else {
                waits[at].ended = Some((clock, how));
            }
        }
    }
    let mut said = waits
        .iter()
        .filter_map(|wait| {
            let (end, how) = wait.ended.unwrap_or((now, "was still running after"));
            let seconds = end - wait.since;
            (1.0..LONGEST_CLOSE_SECONDS)
                .contains(&seconds)
                .then(|| format!("{} {how} {seconds:.0} s", wait.what))
        })
        .collect::<Vec<_>>();
    said.dedup();
    said
}

pub(crate) fn studio_open_failure(pid: u32, started_unix: Option<u64>) -> Option<String> {
    open_failure_in_log(&studio_log_startup(pid, started_unix)?)
}

/// A Studio that opened the Roblox sign-in dialog instead of its place: the
/// account's Studio session ended (Studio clears its cookies when a network
/// failure interrupts the sign-in check), and only the user can sign in again.
pub(crate) fn studio_signed_out(pid: u32, started_unix: Option<u64>) -> bool {
    studio_log_startup(pid, started_unix).is_some_and(|text| signed_out_in_log(&text))
}

pub(crate) fn studio_process_signed_out(pid: u32) -> bool {
    studio_signed_out(pid, studio_process_started_unix(pid))
}

/// Whether a Studio that has just started has yet to log in.
#[cfg(target_os = "linux")]
pub(crate) fn is_logging_in(pid: u32) -> bool {
    const LONGEST_LOGIN: Duration = Duration::from_secs(60);
    let started = vinegar::started_unix(pid);
    let age = started.and_then(|at| (UNIX_EPOCH + Duration::from_secs(at)).elapsed().ok());
    age.is_some_and(|age| age < LONGEST_LOGIN)
        && !studio_log_startup(pid, started).is_some_and(|log| {
            log.contains("[FLog::StudioKeyEvents] login [end]") || signed_out_in_log(&log)
        })
}

fn signed_out_in_log(text: &str) -> bool {
    text.lines()
        .filter_map(|line| {
            let asks = line.contains("[FLog::StudioKeyEvents] show login dialog")
                || line.contains("[FLog::QuickSignInUtil] Starting awaitQuickSignIn");
            (asks || line.contains("[FLog::StudioKeyEvents] login [end][success]")).then_some(asks)
        })
        .next_back()
        .unwrap_or_default()
}

/// A Studio whose own hang monitor escalated a main-thread hang before it
/// opened a place, read from its log. Studio 0.741 hangs windows opened while
/// another Studio window is running, usually before the automatic sign-in
/// finishes: the first window keeps the sign-in mutex locked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StartupHang {
    pub(crate) instances_at_launch: u32,
    pub(crate) signed_in: bool,
}

pub(crate) fn studio_startup_hang(pid: u32, started_unix: Option<u64>) -> Option<StartupHang> {
    startup_hang_in_log(&studio_log_startup(pid, started_unix)?)
}

fn startup_hang_in_log(text: &str) -> Option<StartupHang> {
    let mut hang = None;
    let mut instances_at_launch = 1;
    let mut signed_in = false;
    for line in text.lines() {
        if let Some((_, count)) = line.split_once("Running instance count at launch ") {
            instances_at_launch = count.trim().parse().unwrap_or(1);
        } else if line.contains("[FLog::LoginController] Login got Standalone DM ready") {
            signed_in = true;
        } else if line.contains("[FLog::StudioHangMonitor] Hang Detected") {
            hang = Some(StartupHang {
                instances_at_launch,
                signed_in,
            });
        } else if line.contains("[telemetryLog] State: OpenPlaceSuccess") {
            return None;
        }
    }
    hang
}

/// The macOS permission prompts on screen that concern Studio.
#[derive(Default)]
struct PermissionPrompts {
    /// The question of each prompt that names Studio.
    named: Vec<String>,
    /// An unanswered Documents request can block file reads even in a new process.
    launch_block: Option<String>,
    /// Prompts whose text could not be read.
    unread: usize,
    /// Whether they stayed unread because Accessibility is off for the app
    /// that started Renium.
    accessibility_off: bool,
}

/// macOS asks before Studio may read the Documents folder, where its plugins
/// and settings live, and asks again when Studio's signature changes: after
/// every Studio update, once Renium has prepared the new version. A Studio
/// that needs the answer opens no place until someone gives it.
#[cfg(target_os = "macos")]
fn studio_permission_prompts() -> PermissionPrompts {
    use crate::studio::input;
    sort_system_prompts(input::system_prompts(), input::accessibility_granted)
}

#[cfg(not(target_os = "macos"))]
fn studio_permission_prompts() -> PermissionPrompts {
    PermissionPrompts::default()
}

#[cfg(target_os = "macos")]
fn sort_system_prompts(
    prompts: Vec<Option<String>>,
    accessibility_granted: impl FnOnce() -> bool,
) -> PermissionPrompts {
    let mut sorted = PermissionPrompts::default();
    for prompt in prompts {
        let Some(text) = prompt else {
            sorted.unread += 1;
            continue;
        };
        if let Some(question) = text.lines().next()
            && asked_by_studio(question)
        {
            // Studio includes its own usage description below the localized question.
            if text.contains("Documents folder") {
                sorted.launch_block = Some(format!(
                    "{PROMPT_LEAD} {question} Answer the prompt before opening another Studio window."
                ));
                sorted.named.insert(0, question.to_string());
            } else {
                sorted.named.push(question.to_string());
            }
        }
    }
    sorted.accessibility_off = sorted.unread > 0 && !accessibility_granted();
    sorted
}

/// Whether a prompt's question is asked on Studio's behalf: macOS opens the
/// question with the name of the app that asks, in quotes.
#[cfg(target_os = "macos")]
fn asked_by_studio(question: &str) -> bool {
    let name = question
        .trim_start_matches(|character: char| !character.is_alphanumeric())
        .to_lowercase();
    !question.starts_with(char::is_alphanumeric)
        && ["robloxstudio", "roblox studio"].iter().any(|app| {
            name.strip_prefix(app)
                .is_some_and(|rest| rest.starts_with(|c: char| !c.is_alphanumeric()))
        })
}

/// A Documents request can outlive the Studio that raised it. Opening another
/// window while macOS holds its file reads can hang Studio before plugins load.
#[cfg(target_os = "macos")]
pub(crate) fn blocked_launch() -> Option<String> {
    studio_permission_prompts().launch_block
}

/// Whether macOS shows a question that may hold a window until it is answered.
pub(crate) fn a_question_waits() -> bool {
    studio_permission_prompts().wait()
}

impl PermissionPrompts {
    fn wait(&self) -> bool {
        self.unread > 0 || !self.named.is_empty()
    }
}

/// How long a Studio's request to open its place must have stayed pending
/// before a permission prompt on screen counts as what holds it. A launch
/// that proceeds logs the start of the open within a second of asking.
const PROMPT_HOLD_SECONDS: u64 = 20;
/// Renium Studio loads a plugin that comes while a place is open.
const PLUGIN_LOAD_SECONDS: u64 = 5;

/// When the place was requested, if it never began loading or stalled mid-open.
fn studio_place_open_pending(pid: u32, started_unix: Option<u64>) -> Option<u64> {
    place_open_pending_in_log(&studio_log_startup(pid, started_unix)?)
}

pub(crate) fn has_opened_its_place(pid: u32) -> bool {
    crate::studio::headless::of(pid).is_some()
        || studio_log_startup(pid, studio_process_started_unix(pid))
            .is_some_and(|log| log.contains("[telemetryLog] State: OpenPlaceSuccess"))
}

/// When a Studio opened its place, if it has not loaded the plugin there.
fn opened_without_plugin_in_log(text: &str) -> Option<u64> {
    let (_, opening) = text.rsplit_once("[telemetryLog] State: OpenPlaceLoadDataModel")?;
    let (before, _) = opening.split_once("[telemetryLog] State: OpenPlaceSuccess")?;
    let loaded = format!("loadPlugin user_{PLUGIN_ASSET_NAME}");
    (!opening.contains(&loaded)).then(|| log_seconds(before.lines().last()?))?
}

/// A Studio log line carries the seconds since Studio started as its second
/// field.
fn log_seconds(line: &str) -> Option<u64> {
    line.split(',')
        .nth(1)?
        .split('.')
        .next()?
        .trim()
        .parse()
        .ok()
}

fn place_open_pending_in_log(text: &str) -> Option<u64> {
    let mut requested = None;
    let mut loading = false;
    for line in text.lines() {
        if line.contains("[FLog::PlaceManager] Start to open place") {
            loading = false;
            requested = log_seconds(line);
        } else if line.contains("[telemetryLog] State: OpenPlaceSuccess")
            || line.contains("[telemetryLog] State: OpenPlaceFailure")
        {
            requested = None;
        } else if line.contains("[FLog::StudioKeyEvents] open place (")
            || line.contains("[telemetryLog] State: OpenPlace")
        {
            loading = true;
        } else if line.contains("[FLog::StudioHangMonitor] Hang In Progress") {
            loading = false;
        }
    }
    if loading { None } else { requested }
}

/// Whether a place open requested `requested` seconds into the life of a
/// Studio that is now `age` seconds old has been pending for the hold period.
fn pending_for_the_hold_period(age: Option<u64>, requested: Option<u64>) -> bool {
    matches!(
        (age, requested),
        (Some(age), Some(requested)) if age.saturating_sub(requested) >= PROMPT_HOLD_SECONDS
    )
}

fn open_failure_in_log(text: &str) -> Option<String> {
    let mut failure = None;
    let mut awaiting_message = false;
    for line in text.lines() {
        if line.contains("[telemetryLog] State: OpenPlaceSuccess")
            || line.contains("[FLog::PlaceManager] Start to open place")
        {
            failure = None;
            awaiting_message = false;
        } else if line.contains("studio-open-place/v1/openplace?")
            && let Some((_, error)) = line.split_once("message:HttpError: ")
        {
            // Without a network Studio asks for the place once, logs no
            // failure state and stays at its start page.
            let error = error.split_whitespace().next().unwrap_or_default();
            failure = Some(format!("no connection to Roblox (HttpError: {error})"));
            awaiting_message = false;
        } else if line.contains("[telemetryLog] State: OpenPlaceFailure") {
            failure = Some("Studio could not open the place".to_string());
            awaiting_message = true;
        } else if awaiting_message
            && let Some((_, message)) = line.split_once("[telemetryLog] ErrorMessage:")
        {
            let message = message.trim();
            if !message.is_empty() {
                failure = Some(message.to_string());
            }
            awaiting_message = false;
        }
    }
    failure
}

fn modified_unix(path: &Path) -> Option<u64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let since_epoch = modified.duration_since(UNIX_EPOCH).ok()?;
    Some(since_epoch.as_secs())
}

fn plugin_file() -> Option<(String, Option<u64>)> {
    let path = roblox_plugins_dir().ok()?.join(PLUGIN_ASSET_NAME);
    Some((path.display().to_string(), modified_unix(&path)))
}

pub(crate) fn note_outdated(clients: &mut [Value]) {
    for client in clients.iter_mut().filter(|c| c["role"] == "edit") {
        if let Some(outdated) = outdated_studio(client) {
            client["outdated"] = json!(outdated);
        }
    }
}

/// What a connected Studio still runs of another Renium than this one, with
/// the step that ends it.
pub(crate) fn outdated_studio(client: &Value) -> Option<String> {
    #[cfg(target_os = "macos")]
    let helper = crate::studio::native::serializer::studio_external_helper().ok()?;
    #[cfg(target_os = "macos")]
    let helper = modified_unix(&helper);
    #[cfg(not(target_os = "macos"))]
    let helper = None;
    let plugin = client["bridgeVersion"].as_str()?;
    if plugin == VERSION && helper.is_none() {
        return None;
    }
    let pid = client["pid"].as_u64()?.try_into().ok()?;
    let started = studio_process_started_unix(pid)?;
    let replaced = |file: Option<u64>| file.is_some_and(|modified| modified > started);
    let plugin_file = plugin_file().and_then(|(_, modified)| modified);
    outdated_part(plugin, VERSION, replaced(plugin_file), replaced(helper))
}

/// `plugin_replaced` and `helper_replaced` tell that the file a Studio loaded
/// has been replaced since it started.
fn outdated_part(
    plugin: &str,
    running: &str,
    plugin_replaced: bool,
    helper_replaced: bool,
) -> Option<String> {
    let release = |text: &str| Version::parse(text).ok();
    let part = match release(plugin).cmp(&release(running)) {
        Ordering::Greater => {
            return Some(format!(
                "This Studio runs the plugin of Renium {plugin} and this is Renium {running}: {}",
                crate::app::update::how_to_update()
            ));
        }
        Ordering::Less => format!("the plugin of Renium {plugin}"),
        Ordering::Equal if helper_replaced => "the native helper of an older Renium".to_string(),
        Ordering::Equal => return None,
    };
    let setup = if plugin_replaced || helper_replaced {
        ""
    } else {
        "run `rbx setup`, then "
    };
    Some(format!(
        "This Studio still runs {part}: {setup}restart Studio with `rbx sx --save` and `rbx ro`"
    ))
}

/// How long a Studio process may take to open its place and connect the
/// plugin before its silence counts as a problem.
const STARTING_GRACE_SECONDS: u64 = 180;

/// What the daemon can see of Studio: its processes, the installed plugin,
/// the connected clients, and the project's bound place.
struct Observation<'a> {
    studio_running: bool,
    plugin: Option<&'a (String, Option<u64>)>,
    clients_connected: bool,
    open_places: &'a [String],
    closed: Option<&'a str>,
    /// Windows of a test of that place are open, its Edit window is not.
    tests_left: bool,
    /// Whether the project names its place, so that `ro` can open it.
    place_is_known: bool,
    /// The place file that is asked for and does not exist.
    missing_file: Option<&'a str>,
    open_failures: &'a [(u32, String)],
    startup_hangs: &'a [(u32, StartupHang)],
    signed_out: &'a [u32],
    suspended: &'a [u32],
    starting: &'a [(u32, u64)],
    prompts: &'a PermissionPrompts,
    prompt_held: &'a [u32],
    panel: Option<&'a PanelFinding>,
    /// Opened their place and did not load the plugin, with when they started.
    without_plugin: &'a [(u32, Option<u64>)],
}

/// What the Renium panel of a Studio that serves no command was told to do,
/// from the plugin settings Studio keeps on disk: a Studio that is not
/// connected cannot say it any other way.
#[derive(Default)]
struct PanelSettings {
    auto_connect_off: bool,
    ports: Option<Vec<u16>>,
    records: Vec<PanelRecord>,
}

struct PanelRecord {
    reason: String,
    at: u64,
    place: String,
}

/// Why a Studio's panel keeps it off this daemon; `of_a_place` where the
/// panel of one named place said so, which holds beside connected Studios.
struct PanelFinding {
    text: String,
    of_a_place: bool,
}

fn panel_settings_in(text: &str) -> Option<PanelSettings> {
    let settings: Value = serde_json::from_str(text).ok()?;
    let records = settings["Renium_panelState"]
        .as_object()
        .map(|records| {
            records
                .values()
                .filter_map(|record| {
                    Some(PanelRecord {
                        reason: record["reason"].as_str()?.to_string(),
                        at: record["at"].as_u64()?,
                        place: record["place"].as_str().unwrap_or_default().to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(PanelSettings {
        auto_connect_off: settings["Renium_autoConnect"] == false,
        ports: settings["Renium_ports"].as_array().map(|ports| {
            ports
                .iter()
                .filter_map(|port| port.as_u64().and_then(|port| u16::try_from(port).ok()))
                .collect()
        }),
        records,
    })
}

/// The settings of the Studio user who used a plugin last: Studio keeps one
/// settings file per signed-in user.
fn panel_settings() -> Option<PanelSettings> {
    let newest = std::fs::read_dir(studio_user_dir().ok()?)
        .ok()?
        .filter_map(|entry| {
            let path = entry.ok()?.path().join("InstalledPlugins/0/settings.json");
            let modified = std::fs::metadata(&path).ok()?.modified().ok()?;
            Some((modified, path))
        })
        .max_by_key(|(modified, _)| *modified)?;
    panel_settings_in(&std::fs::read_to_string(newest.1).ok()?)
}

fn clock_utc(unix: u64) -> String {
    format!("{:02}:{:02} UTC", unix % 86400 / 3600, unix % 3600 / 60)
}

/// What the panel settings say of the running Studios (start time and window
/// title) that have not connected to the daemon on `daemon_ports`. A record
/// counts where one of them was running when it was written and shows its place.
fn panel_finding(
    settings: &PanelSettings,
    studios: &[(Option<u64>, Option<&str>)],
    daemon_ports: Option<&[u16]>,
) -> Option<PanelFinding> {
    if studios.is_empty() {
        return None;
    }
    let record = settings
        .records
        .iter()
        .filter(|record| {
            studios.iter().any(|(started, title)| {
                started.is_none_or(|started| record.at >= started)
                    && title.is_none_or(|title| title.contains(&record.place))
            })
        })
        .max_by_key(|record| record.at);
    if let Some(record) = record {
        let place = &record.place;
        let at = clock_utc(record.at);
        let text = match record.reason.as_str() {
            "websocketLimit" => format!(
                "Studio reached its WebSocket limit in \"{place}\". Disconnect other plugins that use WebSockets to free a connection for Renium."
            ),
            "user" => format!(
                "The Studio with \"{place}\" open was disconnected in its Renium panel at {at} (Disconnect was pressed there), so it serves no command. Ask the user to press Connect in that Studio's Renium panel, or reopen the place with `rbx ro`."
            ),
            "autoReconnectOff" => format!(
                "The Studio with \"{place}\" open lost its connection at {at} and stays disconnected, because Auto reconnect is off in its Renium panel settings. Press Connect in that Studio's Renium panel, or reopen the place with `rbx ro`."
            ),
            _ => format!(
                "The Studio with \"{place}\" open waits for Connect to be pressed in its Renium panel, because Auto connect is off in the panel's settings. Turn Auto connect on there to have Studio connect by itself."
            ),
        };
        return Some(PanelFinding {
            text,
            of_a_place: true,
        });
    }
    if let (Some(panel), Some(daemon)) = (settings.ports.as_deref(), daemon_ports)
        && !panel.is_empty()
        && panel != daemon
    {
        let list = |ports: &[u16]| {
            ports
                .iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        };
        return Some(PanelFinding {
            text: format!(
                "Studio is running, but its Renium panel is set to ports {} and this daemon listens on {}; a Studio that Renium did not open connects to the panel's ports. Set the ports back in the Renium panel's settings, or open the place with `rbx so` or `rbx ro`.",
                list(panel),
                list(daemon)
            ),
            of_a_place: false,
        });
    }
    settings.auto_connect_off.then(|| PanelFinding {
        text: "Studio is running, but Auto connect is off in the Renium panel's settings, so it waits for Connect to be pressed in the panel. Turn Auto connect on there to have Studio connect by itself.".to_string(),
        of_a_place: false,
    })
}

/// The lead of every sentence that quotes a macOS prompt; the scenario
/// runner stops a run on it.
const PROMPT_LEAD: &str = "macOS is asking on this Mac's screen:";

fn held_verdict(pid: u32, question: &str) -> String {
    format!(
        "Studio (pid {pid}) is still opening its place. {PROMPT_LEAD} {question} Ask the user to answer the prompt, then check `rbx status`."
    )
}

/// What a prompt on screen may mean for a Studio that has not connected,
/// appended to a verdict that names another cause.
fn prompt_note(prompts: &PermissionPrompts) -> String {
    match prompts.named.first() {
        Some(question) => format!(
            " {PROMPT_LEAD} {question} A Studio that needs that answer does not connect until the user gives it."
        ),
        None if prompts.unread > 0 => format!(
            " macOS is showing a prompt on this Mac's screen that Renium could not read{}; if it asks on RobloxStudio's behalf, a Studio that needs the answer does not connect until the user gives it.",
            if prompts.accessibility_off {
                " (Accessibility is off for the app that started Renium)"
            } else {
                ""
            }
        ),
        None => String::new(),
    }
}

pub(crate) const NOT_OPEN: &str = "is not open in Studio";

/// What to try after a Studio window that ended while it started.
pub(crate) const IF_IT_ENDS_AGAIN: &str = if cfg!(target_os = "linux") {
    "; if it ends again, close every other Studio first, so that Wine and the graphics driver start afresh"
} else {
    ""
};

fn verdict_text(observation: &Observation<'_>) -> String {
    if !observation.studio_running
        && let Some(reason) = &observation.prompts.launch_block
    {
        return reason.clone();
    }
    let note = prompt_note(observation.prompts);
    if let Some(failure) = failure_verdict(observation) {
        return format!("{failure}{note}");
    }
    if let (Some(pid), Some(question)) = (
        observation.prompt_held.first(),
        observation.prompts.named.first(),
    ) {
        return held_verdict(*pid, question);
    }
    let has_plugin = !matches!(observation.plugin, Some((_, None)));
    let may_be_another = match has_plugin
        && !observation.place_is_known
        && !observation.clients_connected
    {
        true => {
            " If that Studio belongs to something else, leave it: `rbx so` opens this project's place."
        }
        false => "",
    };
    format!("{}{may_be_another}{note}", connection_verdict(observation))
}

/// A Studio that is not running, or one that reported its own failure.
fn failure_verdict(observation: &Observation<'_>) -> Option<String> {
    if let Some(place) = observation.closed {
        let others = match observation.open_places {
            [] => String::new(),
            open => format!(
                " Studio has {} open; `--place NAME` picks one of those.",
                open.join(", ")
            ),
        };
        let open = match (observation.place_is_known, observation.missing_file) {
            (true, _) => "`rbx ro` opens it.".to_string(),
            (false, Some(file)) => match crate::studio::target::place_filter() {
                Some(_) => {
                    format!("{file}, which --place or RENIUM_PLACE names, does not exist.")
                }
                None => format!("{file} does not exist."),
            },
            (false, None) => {
                "`rbx so` opens it, `rbx so [UNIVERSE_ID:]PLACE_ID` a published one.".to_string()
            }
        };
        let tests = match observation.tests_left {
            true => " Windows of a test of it are still open; `rbx sx` closes them.",
            false => "",
        };
        return Some(format!("{place} {NOT_OPEN}; {open}{tests}{others}"));
    }
    if !observation.studio_running {
        return Some(
            "Studio is not running; open the place with `rbx so FILE`, `rbx so [UNIVERSE_ID:]PLACE_ID`, or `rbx --place <ID> ro`. A saved place file needs no Studio: `rbx pi FILE` imports it into the files."
                .to_string(),
        );
    }
    if let Some(pid) = observation.suspended.first() {
        return Some(format!(
            "Studio (pid {pid}) is suspended and connects only once `kill -CONT {pid}` lets it go on. `rbx sx --terminate --pid {pid}` closes it without saving."
        ));
    }
    if let Some((pid, reason)) = observation.open_failures.first() {
        return Some(format!(
            "Studio (pid {pid}) could not open its place: {}. It is left at its start page; `rbx sx --terminate --pid {pid}` closes it, then check that the signed-in Studio account can edit the place and run `rbx so FILE`, `rbx so [UNIVERSE_ID:]PLACE_ID`, or `rbx ro` again.",
            reason.trim_end_matches('.')
        ));
    }
    if let Some(pid) = observation.signed_out.first() {
        return Some(match Kind::of(*pid) {
            Kind::Renium => format!(
                "Nobody is signed in to Renium Studio (pid {pid}). Somebody has to sign in once in its window, which may be behind the others; it opens the place then. After that run the command again."
            ),
            _ => format!(
                "Studio (pid {pid}) is signed out and shows the Roblox sign-in dialog instead of its place; sign in to Studio, then run the command again."
            ),
        });
    }
    let (pid, hang) = observation.startup_hangs.first()?;
    let stage = if hang.signed_in {
        "after signing in at launch"
    } else {
        "while signing in at launch"
    };
    let advice = if hang.instances_at_launch > 1 {
        "Studio 0.741 hangs windows opened while another Studio window is running; close this window and open the place again, and if it hangs again close every Studio window first or open the place from the running Studio with File > Open"
    } else {
        "close it and open the place again"
    };
    Some(format!(
        "Studio (pid {pid}) hung {stage} (its own hang monitor reported it) and will not open its place or connect; {advice}."
    ))
}

/// Why a running Studio that reported no failure serves no command of this
/// project.
fn connection_verdict(observation: &Observation<'_>) -> String {
    let Observation {
        plugin,
        clients_connected,
        open_places,
        starting,
        panel,
        without_plugin,
        ..
    } = *observation;
    if let Some((path, None)) = plugin {
        return format!(
            "The Renium Studio plugin is missing from {path}; run `rbx setup` to install it, then restart Studio."
        );
    }
    if !clients_connected && let Some(panel) = panel.filter(|p| p.of_a_place) {
        return panel.text.clone();
    }
    if let (Some((pid, started)), Some((path, modified))) = (without_plugin.first(), plugin) {
        if modified
            .zip(*started)
            .is_some_and(|(modified, started)| modified > started)
        {
            return format!(
                "Studio (pid {pid}) did not load {path}, which was written after it started. Save the place in Studio if it holds work, close it (`rbx sx --terminate` does so without saving), then run `rbx ro`."
            );
        }
        return format!(
            "Studio (pid {pid}) opened its place but did not load {path}. Turn Renium on in Studio under Plugins > Manage Plugins, then reopen the place with `rbx ro`."
        );
    }
    if let Some((pid, elapsed)) = starting.first() {
        if let Some(stands) = crate::studio::native::serializer::wine_stands(*pid) {
            return format!("Studio (pid {pid}) started {elapsed}s ago and waits. {stands}.");
        }
        return format!(
            "Studio (pid {pid}) started {elapsed}s ago and has not connected. Check the Renium panel and run `rbx status` to see current progress."
        );
    }
    if !clients_connected {
        return match panel {
            Some(panel) => panel.text.clone(),
            None => "Studio is running, but no Renium plugin has connected. Press Connect in its Renium panel, or reopen the place with `rbx ro`.".to_string(),
        };
    }
    if open_places.is_empty() {
        return "Only Play session clients are connected; an Edit session is needed.".to_string();
    }
    let disconnected = panel
        .filter(|panel| panel.of_a_place)
        .map(|panel| format!(" {}", panel.text))
        .unwrap_or_default();
    let open = open_places.join(", ");
    match crate::studio::target::place_filter() {
        Some(place) => {
            format!(
                "Studio has {open} open, not {place}, which --place or RENIUM_PLACE names.{disconnected}"
            )
        }
        None => format!(
            "Studio has {open} open, but no connected Studio matches this project; `rbx ro` reopens the project's place (`rbx ro --check` names it), and `--place NAME` before the command picks one of those.{disconnected}"
        ),
    }
}

/// What the running Studios are to the project in `root` whose place `target`
/// names, where that is known, else `selector`: a Studio on another place, or
/// a window of a test, neither counts as starting nor as one that may still
/// connect.
pub(crate) fn diagnose(
    clients: &[Value],
    target: Option<&StudioReopenTarget>,
    root: &Path,
    selector: &str,
) -> Value {
    let processes = studio_processes();
    // A look through all that runs takes 45 ms where that is thousands.
    let windows = match processes.is_empty() {
        true => Vec::new(),
        false => studio_windows(),
    };
    let places = place_windows(target, root, selector, clients, &windows);
    let running = (processes, &*windows);
    diagnose_windows(clients, running, None, target, selector, places)
}

/// What the Studio with this pid is up to, whatever its place.
pub(crate) fn diagnose_pid(clients: &[Value], pid: u32) -> Value {
    let running = (studio_processes(), &[][..]);
    diagnose_windows(clients, running, Some(pid), None, "", Default::default())
}

/// The place as a sentence names it: its file's name, or its id.
fn place_name(target: &StudioReopenTarget) -> Option<String> {
    match (&target.file, target.place_id) {
        (Some(file), _) => Some(file.file_name()?.to_string_lossy().into_owned()),
        (None, id) => id.map(|id| format!("Place {id}")),
    }
}

fn last_progress(log: &str) -> Option<String> {
    let mut shutdown = None;
    for line in log.lines().rev() {
        let Some((at, _)) = line.split_once(',') else {
            continue;
        };
        if !at.ends_with('Z') || !at.contains('T') || at.len() > 36 {
            continue;
        }
        let state = if line.contains("[FLog::TeamCreateManager] Disconnected due to") {
            if line.contains("(1025)") {
                "Team Create disconnected (1025)"
            } else {
                "Team Create disconnected"
            }
        } else if line.contains("Unhandled exception")
            || line.contains("CrashReporter] Crash")
            || line.contains("Crash dump")
        {
            "Studio crashed"
        } else if line.contains("[FLog::StudioApplicationState] AboutToQuit")
            || line.contains("[FLog::StudioApplicationState] LastWindowClosed")
            || line.contains("Studio completely shut down")
            || line.contains("Studio shutdown")
        {
            shutdown.get_or_insert_with(|| format!("Studio exited at {at}"));
            continue;
        } else if line.contains("[telemetryLog] State: OpenPlaceSuccess")
            || line.contains("[FLog::TeamCreateManager] Connected")
        {
            return shutdown.or_else(|| Some(format!("Place opened at {at}")));
        } else if line.contains("[telemetryLog] State: OpenPlaceFailure") {
            return shutdown.or_else(|| Some(format!("Place failed to open at {at}")));
        } else if line.contains("[FLog::PlaceManager] Start to open place")
            || line.contains("[FLog::StudioKeyEvents] open place (")
            || line.contains("[telemetryLog] State: OpenPlace")
        {
            return shutdown.or_else(|| Some(format!("Opening place since {at}")));
        } else {
            continue;
        };
        return Some(format!("{state} at {at}"));
    }
    shutdown
}

fn studio_progress(pid: Option<u32>, started: Option<u64>) -> Option<String> {
    let path = if let Some(pid) = pid {
        studio_log_for_process(pid, started)?
    } else {
        fs_recent_log()?
    };
    let mut file = std::fs::File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(size.saturating_sub(256 * 1024)))
        .ok()?;
    let mut tail = Vec::new();
    file.take(256 * 1024).read_to_end(&mut tail).ok()?;
    last_progress(&String::from_utf8_lossy(&tail))
}

fn fs_recent_log() -> Option<PathBuf> {
    std::fs::read_dir(studio_log_directory()?)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            if !name.contains("Studio") || !name.ends_with(".log") {
                return None;
            }
            let modified = entry.metadata().ok()?.modified().ok()?;
            (modified.elapsed().ok()?.as_secs() < 86400).then_some((modified, entry.path()))
        })
        .max()
        .map(|(_, path)| path)
}

#[test]
fn team_create_loss_supersedes_startup_and_is_cleared_on_reconnect() {
    let log = "2026-12-15T01:37:46Z,456,[FLog::TeamCreateManager] Disconnected due to Disconnected from game, please reconnect (1025)";
    for (event, expected) in [
        (
            "[FLog::StudioApplicationState] AboutToQuit",
            "Studio exited",
        ),
        ("Unhandled exception", "Studio crashed"),
    ] {
        let line = format!("2026-12-15T01:37:55Z,465,[FLog::Studio] {event}");
        assert_eq!(
            last_progress(&line).unwrap(),
            format!("{expected} at 2026-12-15T01:37:55Z")
        );
    }
    assert_eq!(
        last_progress(log).unwrap(),
        "Team Create disconnected (1025) at 2026-12-15T01:37:46Z"
    );
    assert!(
        last_progress(&format!(
            "{log}\n2026-12-15T01:37:55Z,465,[FLog::TeamCreateManager] Connected"
        ))
        .unwrap()
        .contains("Place opened")
    );
}

fn diagnose_windows(
    clients: &[Value],
    (mut processes, windows): (Vec<StudioProcess>, &[StudioWindow]),
    pid: Option<u32>,
    target: Option<&StudioReopenTarget>,
    selector: &str,
    (on_place, elsewhere): (Vec<u32>, Vec<u32>),
) -> Value {
    processes.retain(|p| pid.is_none_or(|pid| pid == p.pid));
    // One that was just killed stays connected for a moment.
    let clients = clients
        .iter()
        .filter(|client| match client["pid"].as_u64() {
            Some(client) => processes.iter().any(|p| u64::from(p.pid) == client),
            None => pid.is_none(),
        })
        .cloned()
        .collect::<Vec<_>>();
    // An engine without a window got its plugin as it was started.
    let plugin = plugin_file().filter(|_| {
        let windowed = |process: &StudioProcess| Kind::of(process.pid) != Kind::Headless;
        let here = |process: &StudioProcess| !elsewhere.contains(&process.pid);
        let all_elsewhere = !processes.iter().any(here);
        processes.is_empty()
            || processes
                .iter()
                .any(|process| windowed(process) && (all_elsewhere || here(process)))
    });
    let open_places = clients
        .iter()
        .filter(|client| client["role"] == "edit")
        .filter_map(|client| client["placeName"].as_str().map(str::to_string))
        .collect::<Vec<_>>();
    let connected_pids = clients
        .iter()
        .filter_map(|client| client["pid"].as_u64())
        .collect::<Vec<_>>();
    // The Studios that may be the project's and have not connected.
    let silent = processes
        .iter()
        .filter(|process| {
            !connected_pids.contains(&u64::from(process.pid)) && !elsewhere.contains(&process.pid)
        })
        .collect::<Vec<_>>();
    let open_here = clients.iter().any(|client| {
        client["role"] == "edit"
            && (on_place.iter().any(|pid| client["pid"] == *pid)
                || target.is_some_and(|target| {
                    target.file.is_none() && json!(target.place_id) == client["placeId"]
                }))
    });
    let undecided = target.is_none()
        && clients.iter().any(|client| {
            client["role"] == "edit" && !elsewhere.iter().any(|pid| client["pid"] == *pid)
        });
    let nothing_may_connect = silent.is_empty() && !open_here && !undecided;
    let closed = match target {
        Some(target) => place_name(target).filter(|_| nothing_may_connect),
        None => (nothing_may_connect && !processes.is_empty())
            .then(|| "The place of this project".to_string()),
    };
    let tests_left = (closed.as_ref().and(target))
        .map(|target| crate::project::workflows::tests_of(target, windows))
        .unwrap_or_default();
    let missing_file = Some(selector.trim())
        .filter(|file| crate::studio::target::names_place_file(file) && !Path::new(file).is_file());
    let open_failures = silent
        .iter()
        .filter_map(|process| {
            studio_open_failure(process.pid, process.started_unix)
                .map(|reason| (process.pid, reason))
        })
        .collect::<Vec<_>>();
    let mut startup_hangs = silent
        .iter()
        .filter_map(|process| {
            studio_startup_hang(process.pid, process.started_unix).map(|hang| (process.pid, hang))
        })
        .collect::<Vec<_>>();
    let signed_out = silent
        .iter()
        .filter(|process| {
            studio_signed_out(process.pid, process.started_unix)
                || headless::of(process.pid).is_some_and(|window| window.is_signed_out())
        })
        .map(|process| process.pid)
        .collect::<Vec<_>>();
    let suspended = silent
        .iter()
        .map(|process| process.pid)
        .filter(|pid| crate::daemon::is_suspended(*pid))
        .collect::<Vec<_>>();
    let mut unconnected = silent;
    unconnected.retain(|process| {
        !open_failures.iter().any(|(pid, _)| *pid == process.pid)
            && !signed_out.contains(&process.pid)
            && !suspended.contains(&process.pid)
    });
    let prompts = if unconnected.is_empty() && !processes.is_empty() {
        PermissionPrompts::default()
    } else {
        studio_permission_prompts()
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |value| value.as_secs());
    let prompt_held = if prompts.named.is_empty() {
        Vec::new()
    } else {
        unconnected
            .iter()
            .filter(|process| {
                pending_for_the_hold_period(
                    process
                        .started_unix
                        .map(|started| now.saturating_sub(started)),
                    studio_place_open_pending(process.pid, process.started_unix),
                )
            })
            .map(|process| process.pid)
            .collect::<Vec<_>>()
    };
    if prompts.launch_block.is_some() {
        startup_hangs.retain(|(pid, _)| !prompt_held.contains(pid));
    }
    unconnected.retain(|process| !startup_hangs.iter().any(|(pid, _)| *pid == process.pid));
    let installed = plugin.as_ref().and_then(|(_, modified)| *modified);
    let is_new = installed.is_some_and(|at| now.saturating_sub(at) < PLUGIN_LOAD_SECONDS);
    let without_plugin = unconnected
        .iter()
        .filter(|process| {
            let opened = studio_log_startup(process.pid, process.started_unix)
                .and_then(|text| opened_without_plugin_in_log(&text));
            let age = process.started_unix.map(|at| now.saturating_sub(at));
            let loads_it = is_new && Kind::of(process.pid) == Kind::Renium;
            !loads_it && pending_for_the_hold_period(age, opened)
        })
        .map(|process| (process.pid, process.started_unix))
        .collect::<Vec<_>>();
    let starting = unconnected
        .iter()
        .filter(|process| {
            !prompt_held.contains(&process.pid)
                && !without_plugin.iter().any(|(pid, _)| *pid == process.pid)
        })
        .filter_map(|process| {
            let elapsed = now.saturating_sub(process.started_unix?);
            (elapsed < STARTING_GRACE_SECONDS).then_some((process.pid, elapsed))
        })
        .collect::<Vec<_>>();
    let waiting = unconnected
        .iter()
        .map(|process| (process.started_unix, process.title.as_deref()))
        .collect::<Vec<_>>();
    let panel = (!waiting.is_empty())
        .then(panel_settings)
        .flatten()
        .and_then(|settings| {
            let ports = crate::studio::bridge::daemon_bridge_ports();
            panel_finding(&settings, &waiting, ports.as_deref())
        });
    let mut verdict = verdict_text(&Observation {
        studio_running: !processes.is_empty(),
        plugin: plugin.as_ref(),
        clients_connected: !clients.is_empty(),
        open_places: &open_places,
        closed: closed.as_deref(),
        tests_left: !tests_left.is_empty(),
        place_is_known: target.is_some(),
        missing_file,
        open_failures: &open_failures,
        startup_hangs: &startup_hangs,
        signed_out: &signed_out,
        suspended: &suspended,
        starting: &starting,
        prompts: &prompts,
        prompt_held: &prompt_held,
        panel: panel.as_ref(),
        without_plugin: &without_plugin,
    });
    let progress = if closed.is_some() {
        None
    } else if processes.is_empty() {
        studio_progress(pid, None)
    } else if let [process] = unconnected.as_slice() {
        if let Some(title) = process.title.as_deref() {
            verdict.push_str(&format!(" Window: {title:?}."));
        }
        studio_progress(Some(process.pid), process.started_unix)
    } else {
        None
    };
    if let Some(progress) = &progress {
        let scope = if processes.is_empty() && pid.is_none() {
            "Most recent Studio log"
        } else {
            "Last Studio log event"
        };
        verdict.push_str(&format!(" {scope}: {progress}."));
    }
    json!({
        "lastProgress":progress,
        "panelBlock":panel.filter(|p| p.of_a_place).map(|p| p.text),
        "closed": closed,
        "openHere": open_here,
        "unconnectedHere": on_place.iter().filter(|pid| !connected_pids.contains(&u64::from(**pid))).collect::<Vec<_>>(),
        "testsLeft": tests_left,
        "undecided": undecided,
        "elsewhere": elsewhere,
        "studioProcesses": processes.iter().map(|process| json!({
            "pid": process.pid,
            "startedUnix": process.started_unix,
            "title": process.title,
        })).collect::<Vec<_>>(),
        "plugin": plugin.as_ref().map(|(path, modified)| json!({"path": path, "modifiedUnix": modified})),
        "openPlaces": open_places,
        "openFailures": open_failures.iter().map(|(pid, reason)| json!({"pid": pid, "reason": reason})).collect::<Vec<_>>(),
        "startupHangs": startup_hangs.iter().map(|(pid, hang)| json!({"pid": pid, "instancesAtLaunch": hang.instances_at_launch, "signedIn": hang.signed_in})).collect::<Vec<_>>(),
        "signedOut": signed_out,
        "suspended": suspended,
        "withoutPlugin": without_plugin.iter().map(|(pid, _)| json!({"pid": pid})).collect::<Vec<_>>(),
        "permissionPrompts": prompts.named,
        "heldByPrompt": prompt_held,
        "starting": starting.iter().map(|(pid, elapsed)| json!({"pid": pid, "elapsedSeconds": elapsed})).collect::<Vec<_>>(),
        "verdict": verdict,
    })
}

/// Whether no Studio runs that has the project's place or may turn out to.
pub(crate) fn is_closed(diagnosis: &Value) -> bool {
    !diagnosis["closed"].is_null()
        || (diagnosis["studioProcesses"].as_array()).is_none_or(Vec::is_empty)
}

/// Whether waiting for the project's Studio is pointless: none has its place,
/// or the one that may have it cannot connect any more.
pub(crate) fn is_hopeless(diagnosis: &Value, clients: &[Value]) -> bool {
    is_closed(diagnosis)
        || diagnosis["undecided"] != true
            && !is_starting(diagnosis)
            && !may_still_connect(diagnosis, clients)
}

pub(crate) const NOT_CONNECTED: &str = "The project's Studio did not connect";

/// The refusal of a request that found no Studio of its project after
/// `waited`: the verdict alone where none runs or the place is not open.
pub(crate) fn refusal(diagnosis: &Value, waited: Duration) -> String {
    let verdict = diagnosis["verdict"].as_str().unwrap_or_default();
    if is_closed(diagnosis) {
        return verdict.to_string();
    }
    let within = match waited.is_zero() {
        true => String::new(),
        false => format!(" within {:.1}s", waited.as_secs_f64()),
    };
    format!("{NOT_CONNECTED}{within}. {verdict}")
}

/// What a request waits for while no Studio of its project is connected.
pub(crate) fn awaited(diagnosis: &Value, seconds: f64) -> String {
    let what = match diagnosis["starting"][0]["pid"].as_u64() {
        Some(pid) => format!("Studio (pid {pid}), which is still starting,"),
        None => "the project's Studio".to_string(),
    };
    format!("Waiting up to {seconds:.0} s for {what} to connect")
}

/// Whether a diagnosis reports a Studio at the Roblox sign-in dialog or one
/// that is suspended: waiting for it to connect is pointless until the user
/// signs in or lets it go on.
pub(crate) fn needs_the_user(diagnosis: &Value) -> bool {
    ["signedOut", "suspended"].iter().any(|key| {
        diagnosis[key]
            .as_array()
            .is_some_and(|pids| !pids.is_empty())
    })
}

/// Whether a diagnosis reports this Studio as held by a macOS permission
/// prompt: it asked to open its place and waits for the user's answer.
pub(crate) fn is_held_by_prompt(diagnosis: &Value, pid: u32) -> bool {
    diagnosis["heldByPrompt"].as_array().is_some_and(|pids| {
        pids.iter()
            .any(|held| held.as_u64() == Some(u64::from(pid)))
    })
}

/// The verdict for this Studio when a diagnosis reports it as held by a
/// macOS permission prompt.
pub(crate) fn held_by_prompt_verdict(diagnosis: &Value, pid: u32) -> Option<String> {
    let question = diagnosis["permissionPrompts"]
        .as_array()?
        .first()?
        .as_str()?;
    is_held_by_prompt(diagnosis, pid).then(|| held_verdict(pid, question))
}

/// Whether a `status` wait may still end with a connected Studio: none needs
/// the user, and one is still opening its place or, for a project
/// that has matched no runtime yet (`unmatched`), may still connect.
pub(crate) fn worth_waiting(diagnosis: &Value, clients: &[Value], unmatched: bool) -> bool {
    !needs_the_user(diagnosis)
        && (is_starting(diagnosis) || unmatched && may_still_connect(diagnosis, clients))
}

/// Whether a diagnosis reports a Studio that is still opening its place.
pub(crate) fn is_starting(diagnosis: &Value) -> bool {
    diagnosis["starting"]
        .as_array()
        .is_some_and(|starting| !starting.is_empty())
}

/// Whether a Studio process the project has not matched yet may still
/// connect: one runs whose Edit session is not among `clients` and that no
/// macOS permission prompt holds, and none failed to open its place, hung at
/// launch or left the plugin out. A `status -w` keeps waiting for it (a
/// daemon restart or a fresh launch connects its plugin a few seconds later).
/// When every running Studio has its Edit session connected, nothing is left
/// to wait for, unless one shows the project's place and is not matched yet.
/// A Play client does not cover its process: it can share the process of an
/// Edit session that has not reconnected yet.
pub(crate) fn may_still_connect(diagnosis: &Value, clients: &[Value]) -> bool {
    if diagnosis["openHere"] == true {
        return true;
    }
    let non_empty = |key: &str| {
        diagnosis[key]
            .as_array()
            .is_some_and(|values| !values.is_empty())
    };
    let unconnected = diagnosis["studioProcesses"]
        .as_array()
        .is_some_and(|processes| {
            processes.iter().any(|process| {
                let held = process["pid"]
                    .as_u64()
                    .and_then(|pid| u32::try_from(pid).ok())
                    .is_some_and(|pid| is_held_by_prompt(diagnosis, pid));
                !held
                    && !diagnosis["elsewhere"]
                        .as_array()
                        .is_some_and(|elsewhere| elsewhere.contains(&process["pid"]))
                    && !clients.iter().any(|client| {
                        client["role"] == "edit"
                            && client["pid"].as_u64() == process["pid"].as_u64()
                    })
            })
        });
    unconnected
        && !non_empty("openFailures")
        && !non_empty("startupHangs")
        && !needs_the_user(diagnosis)
        && !non_empty("withoutPlugin")
}

#[cfg(test)]
mod tests {
    use super::{
        Observation, PermissionPrompts, StartupHang, open_failure_in_log, startup_hang_in_log,
        verdict_text,
    };

    #[test]
    fn a_process_is_as_old_as_it_is() {
        let mut process = crate::tests::support::sleeper();
        let started = super::studio_process_started_unix(process.id());
        process.kill().unwrap();
        process.wait().unwrap();
        let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
        let age = now.abs_diff(started.unwrap());
        assert!(age <= 20, "{age} s old");
    }

    #[test]
    fn a_studio_from_before_an_update_is_named_with_the_step_that_helps() {
        let part = |plugin: &str, replaced: [bool; 2]| {
            super::outdated_part(plugin, "0.8.0", replaced[0], replaced[1])
        };
        assert_eq!(part("0.8.0", [true, false]), None);
        for (plugin, replaced, expected) in [
            (
                "0.7.6",
                [true, false],
                "This Studio still runs the plugin of Renium 0.7.6: restart Studio with `rbx sx --save` and `rbx ro`",
            ),
            (
                "0.7.6",
                [false, false],
                "This Studio still runs the plugin of Renium 0.7.6: run `rbx setup`, then restart Studio with `rbx sx --save` and `rbx ro`",
            ),
            (
                "0.8.0",
                [false, true],
                "This Studio still runs the native helper of an older Renium: restart Studio with `rbx sx --save` and `rbx ro`",
            ),
            (
                "0.10.0",
                [true, true],
                "This Studio runs the plugin of Renium 0.10.0 and this is Renium 0.8.0: run `rbx upd apply`",
            ),
        ] {
            assert_eq!(part(plugin, replaced).as_deref(), Some(expected));
        }
    }

    static NO_PROMPTS: PermissionPrompts = PermissionPrompts {
        named: Vec::new(),
        launch_block: None,
        unread: 0,
        accessibility_off: false,
    };
    const RUNS: Observation<'static> = Observation {
        studio_running: true,
        plugin: None,
        clients_connected: false,
        open_places: &[],
        closed: None,
        tests_left: false,
        place_is_known: false,
        missing_file: None,
        open_failures: &[],
        startup_hangs: &[],
        signed_out: &[],
        suspended: &[],
        starting: &[],
        prompts: &NO_PROMPTS,
        prompt_held: &[],
        panel: None,
        without_plugin: &[],
    };

    #[test]
    fn a_studio_at_the_sign_in_dialog_is_reported_signed_out_and_not_waited_for() {
        let log = "2026-11-02T09:56:58.340Z,1.3,b63c,6 [FLog::StudioTimingLog] Authenticated : NO
                   2026-11-02T09:56:58.401Z,1.4,b63c,6,Info [FLog::StudioKeyEvents] show login dialog [start]
";
        let page = "2026-12-24T18:51:19.933Z,4.9,0190,6,Info [FLog::StudioKeyEvents] login (automatic) [start]
                   2026-12-24T18:51:21.419Z,6.4,0208,6,Info [FLog::QuickSignInUtil] Starting awaitQuickSignIn via polling: code=ABC123
";
        for prompt in [log, page] {
            assert!(super::signed_out_in_log(prompt), "{prompt}");
            assert!(!super::signed_out_in_log(&format!(
                "{prompt}2026-12-24T18:52:01.946Z,46.9,0190,6,Info [FLog::StudioKeyEvents] login [end][success]\n"
            )));
        }
        assert!(!super::signed_out_in_log(
            "2026-11-02T09:56:58.340Z,1.3,b63c,6 [FLog::StudioTimingLog] Authenticated : NO
"
        ));
        for (key, said) in [
            ("signedOut", "(pid 4711) is signed out"),
            ("suspended", "`kill -CONT 4711` lets it go on"),
        ] {
            let only = |of: &str| if of == key { &[4711][..] } else { &[] };
            let verdict = verdict_text(&Observation {
                signed_out: only("signedOut"),
                suspended: only("suspended"),
                starting: &[(4711, 3)],
                ..RUNS
            });
            assert!(verdict.contains(said), "{verdict}");
            let diagnosis = serde_json::json!({key: [4711], "studioProcesses": [{"pid": 4711}]});
            assert!(super::needs_the_user(&diagnosis));
            assert!(!super::may_still_connect(&diagnosis, &[]));
        }
        for (state, hopeless) in [
            ("signedOut", true),
            ("withoutPlugin", true),
            ("starting", false),
            ("elsewhere", true),
            ("undecided", false),
        ] {
            let mut found = serde_json::json!({"studioProcesses": [{"pid": 4711}]});
            found[state] = match state {
                "undecided" => serde_json::json!(true),
                "elsewhere" => serde_json::json!([4711]),
                _ => serde_json::json!([{"pid": 4711}]),
            };
            assert_eq!(super::is_hopeless(&found, &[]), hopeless, "{state}");
            found["starting"] = serde_json::json!([{"pid": 4712}]);
            assert!(!super::is_hopeless(&found, &[]), "{state}");
        }

        // Without a known place it may be the Studio of something else.
        let may_be_left = |place_is_known| {
            let starting = &[(4711, 3)];
            let observation = Observation {
                starting,
                place_is_known,
                ..RUNS
            };
            verdict_text(&observation).contains("leave it")
        };
        assert_eq!([true, false].map(may_be_left), [false, true]);

        // A place no Studio has open is said before anything about others.
        let closed = verdict_text(&Observation {
            clients_connected: true,
            open_places: &["Lobby".to_string()],
            closed: Some("Obby.rbxl"),
            tests_left: true,
            place_is_known: true,
            ..RUNS
        });
        let diagnosis = serde_json::json!({
            "closed": "Obby.rbxl", "studioProcesses": [{"pid": 4711}], "verdict": closed,
        });
        assert_eq!(
            super::refusal(&diagnosis, std::time::Duration::from_secs(1)),
            "Obby.rbxl is not open in Studio; `rbx ro` opens it. Windows of a test of it are still open; `rbx sx` closes them. Studio has Lobby open; `--place NAME` picks one of those."
        );
    }

    /// The engine of a Studio without a window brings its plugin along. What a
    /// Studio of another project lacks is nothing to this one.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_place_that_opens_without_a_window_asks_for_no_plugin() {
        use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

        static OWN: AtomicU32 = AtomicU32::new(0);
        fn window(pid: u32, file: &str) -> (u32, String, Option<u64>) {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
            let line = format!("RobloxStudioBeta.exe \"{file}\"");
            (pid, line, Some(now.unwrap().as_secs() - 5))
        }
        if !crate::tests::support::runs_for_a_new_user(
            "studio::diagnosis::tests::a_place_that_opens_without_a_window_asks_for_no_plugin",
        ) {
            return;
        }
        let data = crate::studio::renium::data().unwrap();
        let user = data.join("prefix/drive_c/users/user/AppData/Local/Roblox");
        std::fs::create_dir_all(user).unwrap();
        crate::project::workflows::TEST_STUDIO_WINDOWS.set(Some(|| {
            vec![
                window(11, "/other/Other.rbxl"),
                window(OWN.load(Relaxed), "/own/Game.rbxl"),
            ]
        }));
        let own = crate::automation::StudioReopenTarget {
            file: Some("/own/Game.rbxl".into()),
            game_id: None,
            place_id: None,
        };
        let session = data.join("1-1.json");
        std::fs::write(
            session.with_extension("place"),
            serde_json::to_vec(&own).unwrap(),
        )
        .unwrap();
        let verdict = |pid: u32| {
            OWN.store(pid, Relaxed);
            super::diagnose(&[], Some(&own), std::path::Path::new("/own"), "")
        };
        let mut engine = std::process::Command::new("sleep")
            .arg("60")
            .env(crate::studio::headless::SESSION_VARIABLE, &session)
            .spawn()
            .unwrap();
        // It shows a moment after the program began.
        let environment = format!("/proc/{}/environ", engine.id());
        let is_shown = (0..1000).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(1));
            std::fs::read(&environment).is_ok_and(|shown| !shown.is_empty())
        });
        assert!(is_shown);
        let [windowless, usual] = [engine.id(), 14].map(verdict);
        engine.kill().unwrap();
        engine.wait().unwrap();
        let asks =
            |found: &serde_json::Value| found["verdict"].as_str().unwrap().contains("`rbx setup`");
        assert!(asks(&usual) && usual["plugin"].is_object(), "{usual}");
        assert!(
            !asks(&windowless) && windowless["plugin"].is_null(),
            "{windowless}"
        );
    }

    #[test]
    fn only_a_studio_that_may_have_the_place_is_waited_for() {
        use crate::project::workflows::{TEST_SERVED_BY_OTHERS, TEST_STUDIO_WINDOWS};

        fn folder(name: &str) -> std::path::PathBuf {
            std::env::temp_dir().join(format!("renium-waits-{}-{name}", std::process::id()))
        }
        fn window(pid: u32, arguments: &str) -> (u32, String, Option<u64>) {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
            let line = format!("RobloxStudioBeta.exe {arguments}");
            (pid, line, Some(now.unwrap().as_secs() - 5))
        }
        fn on(folder: &std::path::Path) -> String {
            format!("\"{}\"", folder.join("Game.rbxl").display())
        }
        for name in ["own", "other"] {
            std::fs::create_dir_all(folder(name)).unwrap();
            let project = folder(name).join(crate::project::config::PROJECT_FILE_NAME);
            std::fs::write(project, "{}").unwrap();
            std::fs::write(folder(name).join("Game.rbxl"), "").unwrap();
        }
        std::fs::create_dir_all(folder("loose")).unwrap();
        let own = crate::automation::StudioReopenTarget {
            file: Some(folder("own").join("Game.rbxl")),
            game_id: None,
            place_id: None,
        };
        let lobby = crate::automation::StudioReopenTarget {
            file: None,
            game_id: Some(10),
            place_id: Some(20),
        };
        let missing = folder("own").join("gone.rbxl").display().to_string();
        type Windows = fn() -> Vec<(u32, String, Option<u64>)>;
        let none: Windows = Vec::new;
        let of_others: Windows = || {
            let other = on(&folder("other"));
            vec![
                window(11, &other),
                window(12, &format!("-task StartServer {other}")),
                window(13, "--task StartClient -instanceId StudioPlayer_1"),
            ]
        };
        let with_own: Windows = || {
            let [own, other] = ["own", "other"].map(|name| on(&folder(name)));
            vec![window(11, &other), window(14, &own)]
        };
        let own_test: Windows = || {
            let own = on(&folder("own"));
            vec![window(15, &format!("--task StartClient {own}"))]
        };
        let untold: Windows = || vec![window(16, "")];
        let loose: Windows = || vec![window(17, &on(&folder("loose")))];
        let published: Windows = || vec![window(18, "--placeId 20 --universeId 10")];
        let edit = |pid: u32| {
            let project = (pid == 19).then(|| folder("other"));
            serde_json::json!([{ "role": "edit", "pid": pid, "placeName": "Game.rbxl", "project": project }])
        };
        let told: Windows = || vec![window(19, "")];
        let missing = &missing[..];
        for (case, windows, connected, target, selector, waited_for) in [
            ("another project's, no file", told, Some(19), None, "", None),
            ("no Studio", none, None, Some(&own), "", None),
            ("others, place known", of_others, None, Some(&own), "", None),
            ("others, no place", of_others, None, None, "", None),
            ("others, file missing", of_others, None, None, missing, None),
            ("another one connected", of_others, Some(11), None, "", None),
            (
                "the same, file missing",
                of_others,
                Some(11),
                None,
                missing,
                None,
            ),
            ("others, another id", published, None, None, "30", None),
            ("its own", with_own, Some(11), Some(&own), "", Some(14)),
            ("its own, no place", with_own, None, None, "", Some(14)),
            ("a window of its test", own_test, None, Some(&own), "", None),
            (
                "a place not told yet",
                untold,
                None,
                Some(&own),
                "",
                Some(16),
            ),
            ("a file of no project", loose, None, None, "", Some(17)),
            ("another daemon's, no place", loose, None, None, "", None),
            (
                "another daemon's, its own file",
                with_own,
                None,
                Some(&own),
                "",
                Some(14),
            ),
            ("its own id", published, None, Some(&lobby), "", Some(18)),
            (
                "another daemon's, its own id",
                published,
                None,
                Some(&lobby),
                "",
                None,
            ),
            ("the id asked for", published, None, None, "20", Some(18)),
            (
                "a name no id tells",
                published,
                None,
                None,
                "Lobby",
                Some(18),
            ),
        ] {
            TEST_STUDIO_WINDOWS.set(Some(windows));
            let of_others = case.starts_with("another daemon's");
            TEST_SERVED_BY_OTHERS.set(if of_others { &[14, 17, 18] } else { &[] });
            let clients = connected.map(edit).unwrap_or(serde_json::json!([]));
            let clients = clients.as_array().unwrap();
            let found = super::diagnose(clients, target, &folder("own"), selector);
            assert_eq!(found["starting"][0]["pid"].as_u64(), waited_for, "{case}");
            assert_eq!(super::is_closed(&found), waited_for.is_none(), "{case}");
            let left = [15].iter().filter(|_| case == "a window of its test");
            assert_eq!(
                found["testsLeft"],
                serde_json::json!(left.collect::<Vec<_>>()),
                "{case}"
            );
            let its_own: &[u32] = match case {
                "its own" | "another daemon's, its own file" => &[14],
                "its own id" => &[18],
                _ => &[],
            };
            assert_eq!(
                found["unconnectedHere"],
                serde_json::json!(its_own),
                "{case}"
            );
            assert_eq!(
                super::worth_waiting(&found, clients, true),
                waited_for.is_some(),
                "{case}"
            );
        }
        TEST_SERVED_BY_OTHERS.set(&[17]);
        let elsewhere = [17, 15].map(crate::project::workflows::works_elsewhere);
        assert!(
            elsewhere[0]
                .as_ref()
                .unwrap()
                .contains("a copy of the place file")
        );
        assert_eq!(elsewhere[1], None);
        TEST_SERVED_BY_OTHERS.set(&[]);
        TEST_STUDIO_WINDOWS.set(Some(loose));
        let connected = edit(17);
        let found = super::diagnose(connected.as_array().unwrap(), None, &folder("own"), "");
        assert!(found["undecided"] == true && !super::is_closed(&found));
        TEST_STUDIO_WINDOWS.set(Some(of_others));
        let refused = |target, selector: &str| {
            let found = super::diagnose(&[], target, &folder("own"), selector);
            super::refusal(&found, std::time::Duration::ZERO)
        };
        let edit_pushed = |error: String| {
            crate::bytecode::edit::unless_closed(Err(anyhow::Error::msg(error)))
                .map(|answer| answer["reason"].as_str().unwrap().to_string())
        };
        let silent = super::refusal(&found, std::time::Duration::ZERO);
        assert!(!silent.contains("within"), "{silent}");
        assert_eq!(edit_pushed(silent.clone()).unwrap(), silent);
        assert_eq!(
            edit_pushed(refused(Some(&own), "")).unwrap(),
            "the place is not open in Studio; `rbx ps` opens it and pushes"
        );
        let lost = "the pinned Studio runtime disconnected or has no connected channel";
        assert!(edit_pushed(lost.to_string()).is_err());
        assert_eq!(
            refused(Some(&own), ""),
            "Game.rbxl is not open in Studio; `rbx ro` opens it."
        );
        let killed = edit(14);
        let found = super::diagnose(killed.as_array().unwrap(), Some(&own), &folder("own"), "");
        assert_eq!(
            super::refusal(&found, std::time::Duration::ZERO),
            refused(Some(&own), ""),
            "a Studio that was just killed"
        );
        assert_eq!(
            refused(None, ""),
            "The place of this project is not open in Studio; `rbx so` opens it, `rbx so [UNIVERSE_ID:]PLACE_ID` a published one."
        );
        assert_eq!(
            refused(None, missing),
            format!("The place of this project is not open in Studio; {missing} does not exist.")
        );
        TEST_STUDIO_WINDOWS.set(None);
        for name in ["own", "other", "loose"] {
            std::fs::remove_dir_all(folder(name)).unwrap();
        }
    }

    #[test]
    fn a_studio_kept_off_by_its_panel_is_named_with_the_reason() {
        let settings = super::panel_settings_in(
            r#"{"Renium_ports":[8781,8782],"Renium_autoConnect":false,"Renium_panelState":{
                "1:Old":{"reason":"user","at":100,"place":"Old","placeId":1},
                "3:Race":{"reason":"websocketLimit","at":90061,"place":"Race","placeId":3},
                "2:Arena":{"reason":"user","at":90061,"place":"Arena","placeId":2}}}"#,
        )
        .unwrap();
        let verdict = |finding: Option<&super::PanelFinding>, connected: bool| {
            let places = ["Lobby".to_string()];
            verdict_text(&Observation {
                clients_connected: connected,
                open_places: if connected { &places } else { &[] },
                panel: finding,
                ..RUNS
            })
        };
        // The record of a Studio that is still running names its place and
        // when Disconnect was pressed; one from before it started, or of a
        // place no running Studio shows, does not.
        let arena = [(Some(90000), Some("Arena - Roblox Studio"))];
        let later = [(Some(100000), None)];
        let other = [(Some(50), Some("Lobby - Roblox Studio"))];
        let pressed = super::panel_finding(&settings, &arena, Some(&[8781, 8782])).unwrap();
        let full = super::panel_finding(&settings, &[(Some(90000), Some("Race"))], None);
        assert!(verdict(full.as_ref(), false).contains("WebSocket limit"));
        let alone = verdict(Some(&pressed), false);
        assert!(
            alone.contains("\"Arena\"") && alone.contains("01:01 UTC") && !alone.contains("Old"),
            "{alone}"
        );
        let beside = verdict(Some(&pressed), true);
        assert!(
            beside.contains("Lobby") && beside.contains("\"Arena\""),
            "{beside}"
        );
        // Without a record of a running Studio the panel's ports come first,
        // then its Auto connect setting.
        let ports = super::panel_finding(&settings, &later, Some(&[8791, 8792])).unwrap();
        assert!(ports.text.contains("8781, 8782") && ports.text.contains("8791, 8792"));
        assert!(!verdict(Some(&ports), true).contains("8781"));
        let auto = super::panel_finding(&settings, &later, Some(&[8781, 8782])).unwrap();
        assert!(auto.text.contains("Auto connect is off"), "{}", auto.text);
        let unshown = super::panel_finding(&settings, &other, Some(&[8781, 8782])).unwrap();
        assert!(!unshown.of_a_place, "{}", unshown.text);
        assert!(super::panel_finding(&settings, &[], Some(&[8791, 8792])).is_none());
        let quiet = super::panel_settings_in(r#"{"Renium_ports":[8781,8782]}"#).unwrap();
        assert!(super::panel_finding(&quiet, &later, Some(&[8781, 8782])).is_none());
        assert!(verdict(None, false).contains("no Renium plugin has connected"));
    }

    #[test]
    fn a_wait_says_what_it_waits_for_and_a_held_studio_what_holds_it() {
        use serde_json::json;
        let awaited = |diagnosis| super::awaited(&diagnosis, 20.4);
        let starting = json!({ "starting": [{ "pid": 7 }] });
        assert_eq!(
            awaited(starting),
            "Waiting up to 20 s for Studio (pid 7), which is still starting, to connect"
        );
        assert_eq!(
            awaited(json!({})),
            "Waiting up to 20 s for the project's Studio to connect"
        );
        let held = json!({ "heldByPrompt": [7], "permissionPrompts": ["May Studio read?"] });
        let told = super::held_by_prompt_verdict(&held, 7).unwrap();
        assert!(told.starts_with("Studio (pid 7) is still opening its place. macOS is asking on this Mac's screen: May Studio read? Ask the user"));
        assert_eq!(super::held_by_prompt_verdict(&held, 8), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_crash_notice_does_not_hide_the_documents_prompt() {
        let question = "“RobloxStudio” would like to access files in your Documents folder.";
        let shown = vec![
            Some("RobloxStudio quit unexpectedly.".into()),
            Some(question.into()),
        ];
        let prompts = super::sort_system_prompts(shown, || false);
        assert!(prompts.launch_block.unwrap().contains(question));
        assert_eq!(prompts.named, [question]);
        assert!(!prompts.accessibility_off);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_prompt_nobody_can_read_says_where_accessibility_is_off() {
        for granted in [false, true] {
            let prompts = super::sort_system_prompts(vec![None], || granted);
            let told = (prompts.unread, prompts.accessibility_off);
            assert_eq!(told, (1, !granted));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_program_is_a_studio_by_its_name_but_no_engine_of_somebody_else() {
        use crate::tests::support::NamedProgram;
        let [studio, engine] = ["RobloxStudio", "ReniumEngine"].map(NamedProgram::start);
        let pids = [studio.id(), engine.id(), std::process::id()];
        let running = super::running_processes();
        let is_studio = pids.map(|pid| {
            let found = running.iter().find(|(running, _)| *running == pid);
            found.map(|(_, studio)| *studio)
        });
        assert_eq!(is_studio, [Some(true), Some(false), Some(false)]);
        assert!(running.windows(2).all(|two| two[0].0 < two[1].0));
        let mut listed = super::process_list(false);
        listed.retain(|process| pids.contains(&process.pid));
        let [listed] = &listed[..] else {
            panic!("{} Studios are told", listed.len())
        };
        assert_eq!(listed.pid, studio.id());
        assert!(listed.started_unix.is_some());
    }

    #[test]
    fn a_studio_that_left_the_plugin_out_is_told_from_one_that_loads_it() {
        let start = "2026-12-24T20:07:22.392Z,10.392339,017c,6 [telemetryLog] State: OpenPlaceLoadDataModel\n";
        let loads = "2026-12-24T20:07:26.386Z,14.386553,0198,6,Info [FLog::PluginLoadingEnhanced] loadPlugin user_Renium.rbxm took 64.7 msec [dm=Edit otaVersion=-3]\n";
        let opened =
            "2026-12-24T20:07:26.500Z,14.500227,018c,6 [telemetryLog] State: OpenPlaceSuccess\n";
        for (log, expected) in [
            (format!("{start}{opened}"), Some(14)),
            (format!("{start}{loads}{opened}"), None),
            (format!("{start}{opened}{loads}"), None),
            (format!("{start}{loads}{opened}{start}{opened}"), Some(14)),
            (start.to_string(), None),
        ] {
            assert_eq!(super::opened_without_plugin_in_log(&log), expected);
        }
        // A plugin that was updated beside a running Studio still connects.
        let plugin = ("Renium.rbxm".to_string(), Some(200));
        for (without_plugin, expected) in [
            (&[][..], "started 9s ago"),
            (&[(4711, Some(100))], "written after it started"),
            (&[(4711, Some(300))], "Plugins > Manage Plugins"),
        ] {
            let verdict = verdict_text(&Observation {
                plugin: Some(&plugin),
                starting: &[(4711, 9)],
                without_plugin,
                ..RUNS
            });
            assert!(verdict.contains(expected), "{verdict}");
        }
    }

    #[test]
    fn a_long_log_is_read_only_at_its_start() {
        let log = crate::tests::support::temp_dir("long-log").join("0.1_Studio.log");
        let start = "t,2.1 [FLog::PlaceManager] Start to open place\n";
        std::fs::write(&log, start).unwrap();
        assert_eq!(super::log_startup(&log).as_deref(), Some(start));
        let file = std::fs::File::options().write(true).open(&log).unwrap();
        file.set_len(40 * super::LOG_STARTUP_BYTES).unwrap();
        let read = super::log_startup(&log).unwrap();
        assert!(read.starts_with(start));
        assert_eq!(read.len() as u64, super::LOG_STARTUP_BYTES);
    }

    #[test]
    fn a_stalled_open_is_not_a_success() {
        let mut log = "t,2.1 [FLog::PlaceManager] Start to open place\n\
            2026-12-20T23:33:23Z,2.6 [telemetryLog] State: OpenPlacePostLoadDataModel\n"
            .to_owned();
        assert_eq!(super::place_open_pending_in_log(&log), None);
        log.push_str("t,11.2 [FLog::StudioHangMonitor] Hang In Progress\n");
        assert_eq!(super::place_open_pending_in_log(&log), Some(2));
        assert!(super::last_progress(&log).unwrap().starts_with("Opening"));
        log.push_str("2026-12-20T23:33:48Z,27 [telemetryLog] State: OpenPlaceSuccess\n");
        assert_eq!(super::place_open_pending_in_log(&log), None);
    }

    /// Renium Studio takes a new plugin into a window that is open, Roblox's
    /// only as it opens a place.
    #[test]
    fn a_new_plugin_is_not_waited_for_where_the_window_cannot_load_it() {
        use crate::project::workflows::TEST_STUDIO_WINDOWS;
        const NAME: &str = "studio::diagnosis::tests::a_new_plugin_is_not_waited_for_where_the_window_cannot_load_it";
        if !crate::tests::support::runs_for_a_new_user(NAME) {
            return;
        }
        #[cfg(target_os = "linux")]
        {
            let data = crate::studio::renium::data().unwrap();
            let user = data.join("prefix/drive_c/users/user/AppData/Local/Roblox");
            std::fs::create_dir_all(user).unwrap();
        }
        let plugins = crate::app::setup::roblox_plugins_dir().unwrap();
        std::fs::create_dir_all(&plugins).unwrap();
        std::fs::write(plugins.join(super::PLUGIN_ASSET_NAME), "new").unwrap();
        let folder = match super::studio_log_directory() {
            Some(folder) if !cfg!(target_os = "linux") => folder,
            _ => crate::tests::support::temp_dir("no-plugin-log"),
        };
        std::fs::create_dir_all(&folder).unwrap();
        let pid = std::process::id();
        let log = folder.join("0.1_20261224T000100Z_Studio_1_last.log");
        let text = format!(
            "t,0.1 Constructing UIThreadNotifier for process '{pid}'\n\
             t,2.1 [telemetryLog] State: OpenPlaceLoadDataModel\n\
             t,3.1 [FLog::Output] hello\n\
             t,3.2 [telemetryLog] State: OpenPlaceSuccess\n"
        );
        std::fs::write(&log, text).unwrap();
        let _held_open = std::fs::File::open(&log).unwrap();
        TEST_STUDIO_WINDOWS.set(Some(|| {
            let now = super::UNIX_EPOCH.elapsed().unwrap().as_secs();
            vec![(std::process::id(), String::new(), Some(now - 60))]
        }));
        let found = super::diagnose_pid(&[], pid);
        TEST_STUDIO_WINDOWS.set(None);
        assert_eq!(found["withoutPlugin"][0]["pid"], pid, "{found}");
        assert!(!super::may_still_connect(&found, &[]), "{found}");
    }

    #[test]
    fn a_studio_is_known_by_what_its_own_log_says() {
        use std::io::Write as _;
        const NAME: &str = "studio::diagnosis::tests::a_studio_is_known_by_what_its_own_log_says";
        if !crate::tests::support::runs_for_a_new_user(NAME) {
            return;
        }
        // On Linux a Studio's log is the one it has open, wherever that lies.
        let folder = match super::studio_log_directory() {
            Some(folder) if !cfg!(target_os = "linux") => folder,
            _ => crate::tests::support::temp_dir("own-log"),
        };
        std::fs::create_dir_all(&folder).unwrap();
        let other = folder.join("0.1_20261224T000100Z_Studio_2_last.log");
        let opened = "t,3 [telemetryLog] State: OpenPlaceSuccess\n";
        std::fs::write(other, format!("t,0 for process '1'\n{opened}")).unwrap();
        let mine = folder.join("0.1_20261224T000100Z_Studio_1_last.log");
        let mut log = std::fs::File::create(mine).unwrap();
        let mut says = |text: &str| log.write_all(text.as_bytes()).unwrap();
        let pid = std::process::id();
        let started = super::studio_process_started_unix(pid);
        says(&format!(
            "t,0.1 Constructing UIThreadNotifier for process '{pid}'\n"
        ));
        says("t,2.1 [FLog::PlaceManager] Start to open place\n");
        assert_eq!(super::studio_place_open_pending(pid, started), Some(2));
        assert!(!super::has_opened_its_place(pid));
        says("t,2.5 [telemetryLog] State: OpenPlaceFailure\n");
        says("t,2.5 [telemetryLog] ErrorMessage: it is gone\n");
        let failure = super::studio_open_failure(pid, started);
        assert_eq!(failure.as_deref(), Some("it is gone"));
        says(opened);
        assert_eq!(super::studio_open_failure(pid, started), None);
        assert_eq!(super::studio_place_open_pending(pid, started), None);
        assert!(super::has_opened_its_place(pid));
        assert!(!super::studio_process_signed_out(pid));
        says("t,4 [FLog::StudioKeyEvents] show login dialog\n");
        assert!(super::studio_process_signed_out(pid));

        let main = "ServerScriptService.Main";
        says(&line(
            10,
            "PlaySoloManager] initiatePlaySolo: StartingPlayTest",
        ));
        says(&error(11, main, "no Shop"));
        says(&error(13, main, "heard"));
        let until = super::UNIX_EPOCH + super::Duration::from_millis(1_798_070_472_900);
        let errors = super::errors_before(pid, until);
        let told = errors.iter().map(|error| error["message"].as_str());
        assert_eq!(told.collect::<Vec<_>>(), [Some("no Shop")]);
    }

    #[test]
    fn a_slow_stop_names_what_it_waited_for() {
        let line = |second: u32, event: &str| {
            let clock = second + 100;
            format!(
                "2026-12-24T00:{:02}:{:02}.786Z,{clock}.786957,448c,6,Warning [FLog::CloseDataModel] Drain: {event}\n",
                second / 60,
                second % 60
            )
        };
        let log = [
            line(1, "waiting on BindToClose in ServerScriptService.Lost"),
            line(2, "waiting on BindToClose in ServerScriptService.Old"),
            line(9, "completed BindToClose in ServerScriptService.Old"),
            line(80, "waiting on shutdown participant DataStoreService"),
            line(80, "waiting on BindToClose in ServerScriptService.Saves"),
            line(80, "waiting on BindToClose in ServerScriptService.Bye"),
            line(80, "completed BindToClose in ServerScriptService.Bye"),
            line(80, "waiting on BindToClose in ServerScriptService.Stats"),
            line(80, "asked 21 participants, 1 reported outstanding work"),
            line(84, "completed DataStoreService"),
            line(110, "failed BindToClose in ServerScriptService.Saves"),
        ]
        .concat();
        assert_eq!(
            super::close_waits_in_log(&log, "2026-12-24T00:01:19.900"),
            [
                "DataStoreService took 4 s",
                "BindToClose in ServerScriptService.Saves was cut off after 30 s",
                "BindToClose in ServerScriptService.Stats was still running after 30 s",
            ]
        );
    }

    #[test]
    fn a_studio_held_by_a_question_of_macos_is_told_with_that_question() {
        let question = "\"RobloxStudio\" would like to access files in your Documents folder.";
        let diagnosis = serde_json::json!({ "heldByPrompt": [7], "permissionPrompts": [question] });
        let told = super::held_by_prompt_verdict(&diagnosis, 7).unwrap();
        for part in ["pid 7", super::PROMPT_LEAD, question, "answer the prompt"] {
            assert!(told.contains(part), "{told}");
        }
        assert_eq!(super::held_by_prompt_verdict(&diagnosis, 8), None);

        let mut prompts = PermissionPrompts::default();
        assert!(!prompts.wait());
        prompts.unread = 1;
        assert!(prompts.wait(), "one that could not be read may hold it too");
        prompts = PermissionPrompts {
            named: vec![question.into()],
            ..PermissionPrompts::default()
        };
        assert!(prompts.wait());
        let shown = super::studio_permission_prompts();
        assert_eq!(super::a_question_waits(), shown.wait());
    }

    #[test]
    fn a_failed_save_is_told_in_studios_words() {
        let log = "2026-12-27T02:02:30.000Z,2213.5,c11c,6,Error [FLog::CreatorError] Error: Error saving file 'C:/A b.rbxl' - An earlier one.\r
2026-12-27T02:02:30.001Z,2213.6,5a4c,6,Info [FLog::DataModelLocalFileSaver] displayLocalSaveResult - local save failure '' for C:/A b.rbxl\r
2026-12-27T02:02:31.857Z,2214.8,c11c,6,Info [FLog::DataModelLocalFileSaver] about to saveDataModelToLocalFile\r
2026-12-27T02:02:32.850Z,2215.8,0a7c,6,Info [FLog::DataModelLocalFileSaver] saveDataModelToLocalFile failed in 993 ms\r
2026-12-27T02:02:32.851Z,2215.8,0a7c,6,Error [FLog::CreatorError] Error: Error saving file 'C:/A b.rbxl' - Failed to save to file 'C:/A b.rbxl'.\r
\r
Existing data has not been overwritten. New data is temporarily saved in 'C:/A.rbxl'. - 'boost::filesystem::rename: Access is denied'\r
2026-12-27T02:02:32.852Z,2215.8,5a4c,6,Info [FLog::Other] unrelated\r
";
        let failed = |log: &str| super::failed_save_in_log(log, "2026-12-27T02:02:31.800");
        assert_eq!(failed(log), None);
        let end = |how: &str| {
            format!(
                "{log}2026-12-27T02:02:32.853Z,2215.8,5a4c,6,Info [FLog::DataModelLocalFileSaver] displayLocalSaveResult - local save {how}\n"
            )
        };
        assert_eq!(failed(&end("success")), None);
        assert_eq!(
            failed(&end("failure '' for C:/A b.rbxl")).as_deref(),
            Some(
                "Failed to save to file 'C:/A b.rbxl'. Existing data has not been overwritten. New data is temporarily saved in 'C:/A.rbxl'. - 'boost::filesystem::rename: Access is denied'"
            )
        );
    }

    fn line(second: u32, event: &str) -> String {
        format!("2026-12-24T00:01:{second:02}.400Z,{second}.400957,448c,6,Warning [FLog::{event}\n")
    }

    fn error(second: u32, script: &str, message: &str) -> String {
        let frame = format!("CreatorOutput] Info: Script '{script}', Line 7");
        [
            line(second, &format!("CreatorError] Error: {message}")),
            line(second, "CreatorOutput] Info: Stack Begin"),
            line(second, &frame),
            line(second, "CreatorOutput] Info: Stack End"),
        ]
        .concat()
    }

    #[test]
    fn errors_from_before_a_runtime_listened_are_found_behind_a_flood() {
        let folder = crate::tests::support::temp_dir("early-errors");
        let log = folder.join("log");
        let main = "ServerScriptService.Main";
        let starts = "PlaySoloManager] initiatePlaySolo: PlaceStateTransitionStatus becomes StartingPlayTest";
        let flood = line(12, "CreatorWarning] Warning: reached the limit");
        let text = [
            line(8, starts),
            error(9, main, "of an earlier test"),
            line(10, starts),
            line(
                11,
                "CreatorError] Error: ServerScriptService.New:3: Incomplete statement",
            ),
            line(
                11,
                "CreatorError] Error: Failed to load rbxassetid://1: timed out",
            ),
            error(11, main, "no Shop"),
            error(11, main, "ServerScriptService.Main:7: no Shop"),
            flood.repeat(super::LOG_END_BYTES as usize / flood.len()),
            error(13, main, "heard"),
        ];
        std::fs::write(&log, text.concat()).unwrap();
        let end = super::log_back_to(&log, |log| log.contains(super::TEST_STARTS)).unwrap();
        let errors = super::errors_before_in_log(&end, "2026-12-24T00:01:12.900");
        let found = (errors.iter())
            .map(|error| ["message", "where"].map(|field| error[field].as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            found,
            [
                [
                    Some("ServerScriptService.New:3: Incomplete statement"),
                    None
                ],
                [
                    Some("no Shop"),
                    Some("Script 'ServerScriptService.Main', Line 7")
                ],
                [Some("ServerScriptService.Main:7: no Shop"), None],
            ]
        );
    }

    #[test]
    fn a_stop_tells_the_errors_no_console_had_time_for() {
        let saves = "ServerScriptService.Saves";
        let log = [
            "goes on\n".to_owned(),
            error(10, saves, "told while it ran"),
            line(
                11,
                &format!("CloseDataModel] Drain: waiting on BindToClose in {saves}"),
            ),
            error(11, saves, "Coins is not a valid member of Player"),
            line(12, "CreatorError] Error: HTTP 404 (Not Found)"),
            error(12, "user_Tool.rbxm.Tool.Main", "a plugin"),
            error(19, saves, &format!("{saves}:4: no store")),
            line(
                19,
                &format!("CloseDataModel] onBoundCloseFunctionError - {saves}:4: no store"),
            ),
            line(
                19,
                &format!("CloseDataModel] Drain: failed BindToClose in {saves}"),
            ),
        ]
        .concat();
        let began = "2026-12-24T00:01:10.900";
        assert_eq!(
            super::errors_in_log(&log, began),
            [
                serde_json::json!({
                    "level": "error",
                    "message": "Coins is not a valid member of Player",
                    "where": "Script 'ServerScriptService.Saves', Line 7",
                }),
                serde_json::json!({
                    "level": "error",
                    "message": "ServerScriptService.Saves:4: no store",
                    "where": "in BindToClose",
                }),
            ]
        );
        assert_eq!(
            super::close_waits_in_log(&log, began),
            ["BindToClose in ServerScriptService.Saves failed after 8 s"]
        );
    }

    #[test]
    fn a_test_that_studio_ended_after_a_second_kick_is_told_from_one_that_was_stopped() {
        let stop = |second: u32| {
            format!(
                "2026-12-24T23:32:{second}.547Z,{second}.547951,36e8,6,Info [FLog::PlaySoloManager] stopPlaySoloImpl: PlaceStateTransitionStatus becomes StopPlaySolo with playtest running\n"
            )
        };
        let kick = "2026-12-24T23:32:28.538Z,28.538910,3c90,6,Error [FLog::DialogManager] Command DialogManager/ShowDialogAsync failed. Error: Dialog with the same URI already exists: DataModel:Standalone, PluginId:PlayTestKickDialog\n";
        let ended = |log: &str, began| super::a_kick_ended_it_in_log(log, began);
        let (kicked, before) = ([kick, &stop(28)].concat(), "2026-12-24T23:32:24.000");
        assert!(ended(&kicked, before));
        assert!(!ended(&kicked, "2026-12-24T23:32:40.000"));
        assert!(!ended(&[&kicked, &*stop(50)].concat(), before));
        assert!(!ended(&stop(28), before));
    }

    /// In Wine the log of a Studio is the one that its process holds open.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_log_of_a_running_studio_tells_why_its_save_failed() {
        let log = crate::tests::support::temp_dir("open-log").join("0.1_Studio_A1_last.log");
        let lines = "2027-01-02T08:00:00.000Z,1.0,a,6,Error Error saving file 'C:\\a.rbxl' - Access is denied\n\
            2027-01-02T08:00:00.001Z,1.1,a,6,Info displayLocalSaveResult - local save failure\n";
        std::fs::write(&log, lines).unwrap();
        let mut studio = std::process::Command::new("sleep")
            .arg("60")
            .stdin(std::fs::File::open(&log).unwrap())
            .spawn()
            .unwrap();
        let told = super::failed_save(studio.id(), std::time::UNIX_EPOCH);
        studio.kill().unwrap();
        studio.wait().unwrap();
        assert_eq!(told.as_deref(), Some("Access is denied"));
    }

    #[test]
    fn the_latest_open_attempt_decides_the_failure() {
        let failed = "a,b,c,6 [telemetryLog] State: OpenPlaceLoadDataModel\r\n\
            a,b,c,6 [telemetryLog] State: OpenPlaceFailure\r\n\
            a,b,c,6 [telemetryLog] ErrorType: DataModelLoadingFailure\r\n\
            a,b,c,6 [telemetryLog] ErrorMessage: User is not authorized to access Asset.\r\n";
        assert_eq!(
            open_failure_in_log(failed).as_deref(),
            Some("User is not authorized to access Asset.")
        );
        let of_another = format!("{failed}a,b,c,6 [telemetryLog] ErrorMessage: No sound.\n");
        assert_eq!(
            open_failure_in_log(&of_another).as_deref(),
            Some("User is not authorized to access Asset.")
        );
        let (untold, _) = failed
            .split_once("a,b,c,6 [telemetryLog] ErrorType")
            .unwrap();
        assert_eq!(
            open_failure_in_log(untold).as_deref(),
            Some("Studio could not open the place")
        );
        let recovered = format!("{failed}a,b,c,6 [telemetryLog] State: OpenPlaceSuccess\n");
        assert_eq!(open_failure_in_log(&recovered), None);
        let later = "a,b,c,6 [telemetryLog] ErrorMessage: Something else.\n";
        for log in [later, &(recovered + later)] {
            assert_eq!(open_failure_in_log(log), None, "{log}");
        }
        let (silent, rest) = failed.split_at(failed.find("a,b,c,6 [telemetryLog] ErrorT").unwrap());
        let success = "a,b,c,6 [telemetryLog] State: OpenPlaceSuccess\n";
        let refused = "t,6.6 message:HttpError: ConnectFail url:{ \"https://apis.roblox.com/studio-open-place/v1/openplace?placeId=1\" }\n";
        for (log, told) in [
            (format!("{silent}{success}{later}"), None),
            (
                format!("{silent}{refused}{later}"),
                Some("no connection to Roblox (HttpError: ConnectFail)"),
            ),
            (
                format!("{silent}{rest}{later}"),
                Some("User is not authorized to access Asset."),
            ),
        ] {
            assert_eq!(open_failure_in_log(&log).as_deref(), told, "{log}");
        }
        // What an attempt before this one says late is not of this one.
        let late = "a,b,c,6 [telemetryLog] State: OpenPlaceFailure\n\
            a,b,c,6 [FLog::PlaceManager] Start to open place with traceId: 2\n\
            a,b,c,6 [telemetryLog] ErrorMessage: User is not authorized to access Asset.\n";
        assert_eq!(open_failure_in_log(late), None);
        let offline = "t,5.8,6498,6,Info [FLog::PlaceManager] PlaceManager::createAndShowIDEDoc with task EditPlace\n\
            t,6.6,6678,12 [DFLog::HttpTraceError] HttpResponse(#47 0x14dbb0169f8) time:0.4ms (net:0.4ms timeInRetryQueue:0.0ms) error:3 message:HttpError: ConnectFail url:{ \"https://apis.roblox.com/studio-open-place/v1/openplace?placeId=1\" } ip: external:0 numberOfTimesRetried:0\n\
            t,6.7,6498,6,Info [DFLog::StudioPerformanceMeasurementsSummary] StudioPerformanceMeasurements summary for StudioOpenPlace: 4ms\n";
        assert_eq!(
            open_failure_in_log(offline).as_deref(),
            Some("no connection to Roblox (HttpError: ConnectFail)")
        );
        // Another request that failed the same way says nothing of the place.
        let elsewhere = offline.replace("studio-open-place/v1/openplace", "v1/universes/multiget");
        assert_eq!(open_failure_in_log(&elsewhere), None);
        // The same Studio opening the place again is no longer left there.
        let again = format!(
            "{offline}t,151.9,6498,6,Info [FLog::PlaceManager] Start to open place with traceId: 1\n"
        );
        assert_eq!(open_failure_in_log(&again), None);
        let hung = "x [FLog::SystemCheck] Running instance count at launch 2\nx [FLog::StudioKeyEvents] login (automatic) [start]\nx,Warning [FLog::StudioHangMonitor] Hang In Progress. HangId: 1\nx,Warning [FLog::StudioHangMonitor] Hang Detected. HangId: 1\n";
        assert_eq!(
            startup_hang_in_log(hung),
            Some(StartupHang {
                instances_at_launch: 2,
                signed_in: false
            })
        );
        let signed_in = "x [FLog::LoginController] Login got Standalone DM ready to enter User scope\nx,Warning [FLog::StudioHangMonitor] Hang Detected. HangId: 2\n";
        assert_eq!(
            startup_hang_in_log(signed_in),
            Some(StartupHang {
                instances_at_launch: 1,
                signed_in: true
            })
        );
        let stall = "x,Warning [FLog::StudioHangMonitor] Hang Detected. HangId: 3\n";
        let opened = "x [telemetryLog] State: OpenPlaceSuccess\n";
        for (first, then) in [(stall, opened), (opened, stall)] {
            assert_eq!(startup_hang_in_log(&format!("{first}{then}")), None);
        }
        assert_eq!(
            startup_hang_in_log(
                "x,Warning [FLog::StudioHangMonitor] Hang In Progress. HangId: 4\n"
            ),
            None
        );
    }
}
