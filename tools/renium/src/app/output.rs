use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

use anyhow::{Result, bail};
use serde_json::{Map, Value, json};
use walkdir::WalkDir;

use crate::app::timing::current_millis;
use crate::bytecode::value_text::{Place, field_texts};
use crate::cli::Cli;
use crate::studio::automation::result_text::value_text;
use crate::system::LockRecover;

static LOG_FILE: std::sync::Mutex<Option<std::fs::File>> = std::sync::Mutex::new(None);
static WATCHDOG_LOG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
const LOG_FILE_LIMIT: u64 = 8 * 1024 * 1024;
const WATCHDOG_LOG_LIMIT: u64 = 2 * 1024 * 1024;
const LOG_FILE_LEVEL: u8 = 3;

pub(crate) fn daemon_log_path() -> Option<std::path::PathBuf> {
    crate::daemon::local_app_data_daemon_path().and_then(|path| {
        path.parent()
            .map(|parent| parent.join("logs").join("daemon.log"))
    })
}

pub(crate) fn plugin_watchdog_log_path() -> Option<std::path::PathBuf> {
    crate::daemon::local_app_data_daemon_path().and_then(|path| {
        path.parent()
            .map(|parent| parent.join("logs").join("plugin-watchdog.jsonl"))
    })
}

fn append_watchdog_jsonl(path: &std::path::Path, entry: &Value) {
    let _guard = WATCHDOG_LOG_LOCK.lock_recover();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if std::fs::metadata(path).is_ok_and(|metadata| metadata.len() > WATCHDOG_LOG_LIMIT) {
        let _ = std::fs::rename(path, path.with_extension("jsonl.1"));
    }
    if let Ok(line) = serde_json::to_string(entry)
        && let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
    {
        let _ = writeln!(file, "{line}");
    }
}

pub(crate) fn record_plugin_watchdog_incident(entry: &Value) {
    if let Some(path) = plugin_watchdog_log_path() {
        append_watchdog_jsonl(&path, entry);
    }
    log_global(1, format_args!("{}", watchdog_line(&entry["incident"])));
}

fn watchdog_line(incident: &Value) -> String {
    let text = |name: &str| incident[name].as_str();
    let ms = |name: &str| incident[name].as_u64().unwrap_or(0);
    let kind = text("kind").unwrap_or("unknown");
    // All that is known of a stall is what was open while it lasted.
    let named = match kind {
        "heartbeat_stall" => "open",
        _ => "source",
    };
    format!(
        "[renium-watchdog] kind={kind} {named}={} phase={} elapsedMs={} maxSliceMs={} error={}",
        text("source").unwrap_or("unknown"),
        text("phase").unwrap_or(""),
        ms("elapsedMs"),
        ms("maxSliceMs"),
        text("error").unwrap_or("")
    )
}

pub(crate) fn open_daemon_log() {
    let Some(path) = daemon_log_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    rotate_if_large(&path);
    if let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        *LOG_FILE.lock_recover() = Some(file);
        log_global(
            3,
            format_args!(
                "[renium] daemon {} ({}) started, pid {}",
                crate::app::build::VERSION,
                crate::app::build::GIT_HASH,
                std::process::id()
            ),
        );
    }
}

fn rotate_if_large(path: &std::path::Path) {
    if std::fs::metadata(path).is_ok_and(|metadata| metadata.len() > LOG_FILE_LIMIT) {
        let _ = std::fs::rename(path, path.with_extension("log.1"));
    }
}

fn append_log_file(message: fmt::Arguments<'_>) {
    let mut guard = LOG_FILE.lock_recover();
    let Some(file) = guard.as_mut() else {
        return;
    };
    let line = format!(
        "{} {}\n",
        crate::app::report::utc_stamp(std::time::SystemTime::now()),
        message
    );
    let _ = file.write_all(line.as_bytes());
    if file
        .metadata()
        .is_ok_and(|metadata| metadata.len() > LOG_FILE_LIMIT)
        && let Some(path) = daemon_log_path()
    {
        *guard = None;
        rotate_if_large(&path);
        *guard = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok();
    }
}

#[derive(Debug)]
pub(crate) struct ReportedFailure;

impl fmt::Display for ReportedFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("command reported a structured failure")
    }
}

impl std::error::Error for ReportedFailure {}

#[derive(Clone, Copy)]
pub(crate) enum OutputMode {
    Compact,
    Summary,
    Detail,
    Full,
}

impl OutputMode {
    pub(crate) fn parse(raw: &str) -> Result<Self> {
        match raw.to_ascii_lowercase().as_str() {
            "compact" | "comp" | "min" | "c" => Ok(Self::Compact),
            "summary" | "sum" | "s" => Ok(Self::Summary),
            "detail" | "details" | "d" => Ok(Self::Detail),
            "full" | "f" => Ok(Self::Full),
            other => bail!("Invalid output mode: {other}. Use compact, summary, detail, or full."),
        }
    }

    pub(crate) fn uses_short_keys(self) -> bool {
        matches!(self, Self::Compact)
    }
}

static LOG_LEVEL: AtomicU8 = AtomicU8::new(3);
static YES: AtomicBool = AtomicBool::new(false);
static MODE: AtomicU8 = AtomicU8::new(0);
static STREAM: AtomicBool = AtomicBool::new(false);
static TOKEN_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// How captured output is shaped. `Structured` keeps the value as the
/// extension's in-process calls expect; `Text` and `Json` reproduce what
/// `--output-mode text` and `--output-mode json` print.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum CaptureMode {
    Structured,
    Text,
    Json,
}

thread_local! {
    static CAPTURED_OUTPUT: RefCell<Result<Option<Value>, ()>> = const { RefCell::new(Err(())) };
    static CAPTURE_MODE: Cell<CaptureMode> = const { Cell::new(CaptureMode::Structured) };
    static CAPTURED_STDOUT: RefCell<Option<String>> = const { RefCell::new(None) };
}

fn output_is_captured() -> bool {
    CAPTURED_OUTPUT.with_borrow(Result::is_ok)
}

static FIELDS: std::sync::Mutex<Option<Vec<String>>> = std::sync::Mutex::new(None);

/// `--fields KEY,KEY` keeps only those keys of a printed result and of each
/// record inside it; `error` always stays. Where none is there, the keys that
/// are.
pub(crate) fn prime_fields(fields: &[String]) {
    let fields = fields
        .iter()
        .map(|field| field.trim().to_string())
        .filter(|field| !field.is_empty())
        .collect::<Vec<_>>();
    *FIELDS.lock_recover() = (!fields.is_empty()).then_some(fields);
}

pub(crate) fn reset_for_step() {
    LOG_LEVEL.store(3, Ordering::Relaxed);
    YES.store(false, Ordering::Relaxed);
    MODE.store(0, Ordering::Relaxed);
    STREAM.store(false, Ordering::Relaxed);
    *FIELDS.lock_recover() = None;
}

fn project_record(value: &Value, fields: &[String]) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(key, _)| fields.iter().any(|field| field == *key) || *key == "error")
                .map(|(key, inner)| (key.clone(), inner.clone()))
                .collect(),
        ),
        other => other.clone(),
    }
}

pub(crate) fn project_fields(value: &Value, fields: &[String]) -> Value {
    let Value::Object(map) = value else {
        return value.clone();
    };
    let mut out = serde_json::Map::new();
    for (key, inner) in map {
        if fields.iter().any(|field| field == key) || key == "error" {
            out.insert(key.clone(), inner.clone());
            continue;
        }
        if let Value::Array(items) = inner
            && !items.is_empty()
            && items.iter().all(Value::is_object)
        {
            let projected = items
                .iter()
                .map(|item| project_record(item, fields))
                .collect::<Vec<_>>();
            if projected
                .iter()
                .any(|item| item.as_object().is_some_and(|member| !member.is_empty()))
            {
                out.insert(key.clone(), Value::Array(projected));
            }
        }
    }
    if out.is_empty() {
        let none = map
            .iter()
            .filter(|(_, held)| **held == Value::Array(Vec::new()));
        out.extend(none.map(|(key, held)| (key.clone(), held.clone())));
    }
    if out.is_empty() && !map.is_empty() {
        let records = map.values().filter_map(Value::as_array).flatten();
        let records = records.filter_map(Value::as_object);
        let held = std::iter::once(map).chain(records);
        let held = held.flat_map(serde_json::Map::keys);
        let held = held.map(String::as_str).collect::<BTreeSet<_>>();
        let held = held.into_iter().collect::<Vec<_>>().join(", ");
        let note = format!("no {} here; the fields are {held}", fields.join(" or "));
        out.insert("note".to_string(), Value::String(note));
    }
    Value::Object(out)
}

pub(crate) fn prime_mode(mode: &str) {
    MODE.store(
        match mode {
            "json" => 1,
            "pretty" => 2,
            _ => 0,
        },
        Ordering::Relaxed,
    );
}

pub(crate) fn validate_options(cli: &Cli) -> Result<()> {
    if !matches!(
        cli.log_level.as_str(),
        "off" | "error" | "warn" | "info" | "debug" | "trace"
    ) {
        bail!(
            "Invalid --log-level '{}'; use off, error, warn, info, debug, or trace",
            cli.log_level
        );
    }
    if !matches!(cli.color.as_str(), "auto" | "always" | "never") {
        bail!(
            "Invalid --color '{}'; use auto, always, or never",
            cli.color
        );
    }
    if !matches!(cli.output_mode.as_str(), "text" | "json" | "pretty") {
        bail!(
            "Invalid --output-mode '{}'; use text, json, or pretty",
            cli.output_mode
        );
    }
    Ok(())
}

pub(crate) fn configure(cli: &Cli) {
    LOG_LEVEL.store(
        match cli.log_level.as_str() {
            "off" => 0,
            "error" => 1,
            "warn" => 2,
            "info" => 3,
            "debug" => 4,
            "trace" => 5,
            _ => unreachable!("global CLI options are validated first"),
        },
        Ordering::Relaxed,
    );
    YES.store(cli.yes, Ordering::Relaxed);
    prime_mode(&cli.output_mode);
    prime_fields(&cli.fields);
    unsafe {
        match cli.color.as_str() {
            "always" => {
                std::env::remove_var("NO_COLOR");
                std::env::set_var("CLICOLOR_FORCE", "1");
            }
            "never" => {
                std::env::set_var("NO_COLOR", "1");
                std::env::remove_var("CLICOLOR_FORCE");
            }
            _ => {}
        }
    }
}

/// For the helper in a Studio's Wine, whose log goes into that of Renium.
#[cfg(windows)]
pub(crate) fn log_everything() {
    LOG_LEVEL.store(5, Ordering::Relaxed);
}

pub(crate) fn global_log_enabled(level: u8) -> bool {
    LOG_LEVEL.load(Ordering::Relaxed) >= level
}

pub(crate) fn log_global(level: u8, message: std::fmt::Arguments<'_>) {
    if global_log_enabled(level) {
        write_stderr(message);
    }
    if level <= LOG_FILE_LEVEL || global_log_enabled(level) {
        append_log_file(message);
    }
}

/// Characters that act on a terminal or reorder what it shows instead of
/// being shown: the control characters and the bidirectional overrides.
fn acts_on_a_terminal(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        )
}

fn escaped(text: &str, kept: impl Fn(char) -> bool) -> Cow<'_, str> {
    let printed = |all, byte: u8| all & (b' '..=b'~').contains(&byte);
    if text.bytes().fold(true, printed)
        || !text.chars().any(|ch| acts_on_a_terminal(ch) && !kept(ch))
    {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if acts_on_a_terminal(ch) && !kept(ch) {
            out.extend(ch.escape_unicode());
        } else {
            out.push(ch);
        }
    }
    Cow::Owned(out)
}

/// Text from a store or a place (a name, a class, an id, a key) as one piece
/// of a printed line: an escape sequence, a line break or a direction
/// override in it is written out (`\u{1b}`) instead of taking effect.
pub(crate) fn visible(text: &str) -> Cow<'_, str> {
    escaped(text, |_| false)
}

/// What a terminal is sent: line breaks and tabs lay the output out, and
/// every other control character in it came from project data. Output that
/// goes to a pipe or a file keeps its bytes.
fn terminal_text(text: String, terminal: bool) -> String {
    if !terminal {
        return text;
    }
    match escaped(&text, |ch| matches!(ch, '\n' | '\r' | '\t')) {
        Cow::Borrowed(_) => text,
        Cow::Owned(escaped) => escaped,
    }
}

fn stdout_is_terminal() -> bool {
    static TERMINAL: OnceLock<bool> = OnceLock::new();
    *TERMINAL.get_or_init(|| io::stdout().is_terminal())
}

fn stderr_is_terminal() -> bool {
    static TERMINAL: OnceLock<bool> = OnceLock::new();
    *TERMINAL.get_or_init(|| io::stderr().is_terminal())
}

pub(crate) fn write_stdout(message: fmt::Arguments<'_>) {
    if CAPTURED_STDOUT.with_borrow_mut(|captured| {
        captured.as_mut().is_some_and(|buffer| {
            buffer.push_str(&fmt::format(message));
            buffer.push('\n');
            true
        })
    }) {
        return;
    }
    super::answers::says(&fmt::format(message));
    let _ = write_output_line(io::stdout().lock(), message, stdout_is_terminal());
}

/// Text written to stdout without a trailing newline (a rendered store, a
/// sourcemap), captured like a printed line.
pub(crate) fn write_stdout_text(message: fmt::Arguments<'_>) {
    if CAPTURED_STDOUT.with_borrow_mut(|captured| {
        captured.as_mut().is_some_and(|buffer| {
            buffer.push_str(&fmt::format(message));
            true
        })
    }) {
        return;
    }
    let mut stdout = io::stdout().lock();
    let text = terminal_text(fmt::format(message), stdout_is_terminal());
    let _ = stdout.write_all(text.as_bytes());
    let _ = stdout.flush();
}

/// Whether a program may read the answer: no agent's step and no person.
pub(crate) fn answers_a_script() -> bool {
    !crate::is_a_step() && !stdout_is_terminal()
}

/// The same for what is said beside the answer.
pub(crate) fn ends_in_a_script() -> bool {
    !crate::is_a_step() && !stderr_is_terminal()
}

pub(crate) fn write_stderr(message: fmt::Arguments<'_>) {
    let _ = write_output_line(io::stderr().lock(), message, stderr_is_terminal());
}

fn write_output_line(
    mut writer: impl Write,
    message: fmt::Arguments<'_>,
    terminal: bool,
) -> io::Result<()> {
    // Display implementations such as serde_json::Value emit many fragments.
    // Buffer the complete line so unbuffered stderr does not write each one.
    let mut line = terminal_text(fmt::format(message), terminal);
    line.push('\n');
    writer.write_all(line.as_bytes())
}

pub(crate) fn global_yes() -> bool {
    YES.load(Ordering::Relaxed)
}

pub(crate) fn global_pretty_output(local: bool) -> bool {
    local || MODE.load(Ordering::Relaxed) == 2
}

pub(crate) fn global_json_output() -> bool {
    (output_is_captured() && CAPTURE_MODE.get() == CaptureMode::Json)
        || MODE.load(Ordering::Relaxed) != 0
}

/// Text mode for a reader at a terminal or an agent: compact shapes apply.
/// Captured output (tests, the extension's in-process calls) keeps the
/// structured value, like `--output-mode json`, unless it is captured as
/// text.
pub(crate) fn compact_text_output() -> bool {
    if output_is_captured() {
        return CAPTURE_MODE.get() == CaptureMode::Text;
    }
    !global_json_output()
}

/// Text mode with nothing capturing the output: a command may print a form
/// that is not JSON, which a capturing caller could not take as a value.
pub(crate) fn prints_text() -> bool {
    !output_is_captured() && !global_json_output()
}

pub(crate) fn set_global_stream_output(enabled: bool) {
    STREAM.store(enabled, Ordering::Relaxed);
}

/// Whether a command answers in words: text mode, with no fields picked.
pub(crate) fn prints_words() -> bool {
    prints_text() && FIELDS.lock_recover().is_none()
}

pub(crate) fn emit_global_output(value: &Value, text: &str) -> Result<()> {
    if compact_text_output() {
        println!("{text}");
        Ok(())
    } else {
        print_json_output(value, false)
    }
}

/// `emit_global_output` with a warning, where there is one.
pub(crate) fn emit_with_warning(
    mut value: Value,
    mut text: String,
    warning: Option<String>,
) -> Result<()> {
    if let Some(warning) = warning {
        text = format!("{text}\n{warning}");
        value["warning"] = Value::String(warning);
    }
    emit_global_output(&value, &text)
}

pub(crate) fn ensure_plugin_api_ok(result: &Value) -> Result<()> {
    if result.get("ok").and_then(Value::as_bool) == Some(false) {
        let message = result
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("Plugin API returned ok=false");
        bail!("{}", without_plugin_line(message));
    }
    Ok(())
}

/// What the plugin refuses, without the line of its code that says so. A crash
/// of that code keeps it.
pub(crate) fn without_plugin_line(message: &str) -> &str {
    let crashes = ["attempt to ", "invalid argument", "not a valid member"];
    match message.split_once(": ") {
        Some((line, said))
            if line.contains(".Renium.Bridge") && !crashes.iter().any(|c| said.contains(c)) =>
        {
            said
        }
        _ => message,
    }
}

const RUNNER_TIMEOUT_HINT: &str =
    "pass -t SECONDS, or use --detach NAME for samplers and read them with --collect NAME";

const PROFILER_HINT: &str = "a chunk cannot use the profilers; `rbx perf --player 1 --seconds 5` (or `--server`) names the slowest scripts and frames, `rbx perf heap --server` what stays in memory";

const BOUNDS_HINT: &str = "only a Model has bounds (a part has CFrame and Size); for a Folder add up its parts: `local low, high = Vector3.one * math.huge, -Vector3.one * math.huge for _, part in FOLDER:GetDescendants() do if part:IsA('BasePart') then low, high = low:Min(part.Position - part.Size / 2), high:Max(part.Position + part.Size / 2) end end return (low + high) / 2, high - low`";

const LUAU_ERROR_HINTS: [(&str, &str); 12] = [
    (
        "cannot read 'Source'",
        "a runner cannot read Script.Source; `rbx sr PATH` reads a script and `rbx sg TEXT` searches them",
    ),
    ("cannot call 'Server", PROFILER_HINT),
    ("cannot call 'Client", PROFILER_HINT),
    (
        "lacking capability Plugin",
        "Play code cannot use members reserved for plugins; `rbx l --edit 'LUAU'` can, on the Edit window's instances",
    ),
    (
        "lacking capability LocalUser",
        "`rbx access write HttpService HttpEnabled true` sets a property that Studio protects from scripts, and `rbx access read` reads one",
    ),
    ("Luau runner timed out after", RUNNER_TIMEOUT_HINT),
    (
        "Luau execution timed out after",
        "raise the limit with `rbx l -t SECONDS`",
    ),
    (
        "lacking capability RobloxScript",
        "only Roblox's own scripts may use this member, in Edit too, so leave it out; `rbx access read PATH PROPERTY` can read a property",
    ),
    ("GetBoundingBox is not a valid member of", BOUNDS_HINT),
    ("GetExtentsSize is not a valid member of", BOUNDS_HINT),
    ("GetPivot is not a valid member of", BOUNDS_HINT),
    (
        "missing argument #",
        "often a call inside it returned no value, as GetAsync does when nothing is saved; parentheses around that call turn it into nil: `tostring((store:GetAsync(key)))`",
    ),
];

#[test]
fn runner_and_edit_timeouts_name_the_limit_flag() {
    for kind in ["runner", "execution"] {
        let message = format!("Luau {kind} timed out after 2.0s and was stopped");
        assert!(luau_error_hint(&message).unwrap().contains("-t SECONDS"));
    }
}

#[test]
fn only_profiler_calls_are_sent_to_perf() {
    let hint = |member: &str| {
        luau_error_hint(&format!(
            "The current thread cannot call '{member}' (lacking capability Plugin)"
        ))
        .unwrap()
    };
    assert!(hint("ServerStart").contains("rbx perf"));
    assert!(hint("ClientRequestDataAsync").contains("rbx perf"));
    assert!(!hint("GetDebugId").contains("perf"));
    assert!(hint("GetDebugId").contains("rbx l --edit"));
}

#[test]
fn a_member_that_cannot_be_read_says_what_to_write_instead() {
    let failure = |error: &str| {
        ensure_luau_api_ok(&serde_json::json!({ "ok": false, "error": error }))
            .unwrap_err()
            .to_string()
    };
    let bounds =
        failure("Runner:3: GetBoundingBox is not a valid member of Folder \"Workspace.Lobby\"");
    let code = bounds.split('`').nth(1).unwrap();
    mlua::chunk::Compiler::new().compile(code).unwrap();
    assert!(code.contains("FOLDER:GetDescendants()"), "{bounds}");
    let reserved = failure("cannot read 'Technology' (lacking capability RobloxScript)");
    assert!(reserved.contains("rbx access read"), "{reserved}");
    let unknown = "Runner:3: Dor is not a valid member of Folder \"Workspace.Lobby\"";
    assert!(failure(unknown).contains("instance:GetChildren()"));
    assert!(!failure(&format!("{unknown}; nearest: Door")).contains("Hint"));
}

#[test]
fn a_call_that_returned_no_value_is_named_with_what_to_type() {
    let lua = mlua::Lua::new();
    let nothing_saved = lua
        .load("return tostring((function() end)())")
        .eval::<String>()
        .unwrap_err()
        .to_string();
    let error = ensure_luau_api_ok(&serde_json::json!({ "ok": false, "error": nothing_saved }))
        .unwrap_err()
        .to_string();
    assert!(error.contains("returned no value"), "{error}");
    assert!(
        error.contains("`tostring((store:GetAsync(key)))`"),
        "{error}"
    );
    assert_eq!(
        lua.load("return tostring(((function() end)()))")
            .eval::<String>()
            .unwrap(),
        "nil"
    );
}

pub(crate) fn luau_error_hint(text: &str) -> Option<&'static str> {
    LUAU_ERROR_HINTS
        .iter()
        .find(|(pattern, _)| text.contains(pattern))
        .map(|(_, hint)| *hint)
}

const CLONED_MODULE_HINT: &str = "a cloned ModuleScript has no Parent, so `script.Parent` inside it is nil; require the module itself: `rbx l` already loads modules fresh in Edit";

/// The hint for a failure the error text alone does not explain: an Edit run
/// that requires a `:Clone()` of a module and then indexes nil.
pub(crate) fn luau_code_hint(code: &str, result: &Value) -> Option<&'static str> {
    let in_edit = matches!(
        result.get("context").and_then(Value::as_str),
        Some("edit" | "plugin")
    );
    let indexes_nil = result
        .get("error")
        .and_then(Value::as_str)
        .is_some_and(|error| error.contains("attempt to index nil with"));
    (in_edit && indexes_nil && code.contains(":Clone()") && code.contains("require"))
        .then_some(CLONED_MODULE_HINT)
}

/// The error of a failed `rbx play --result` or `--client-result` chunk with
/// its next step: rerun there when the session it ran in stays up, or in a new
/// one when the command `ends` it. A chunk that ran out of time is told what
/// raises the limit on `play`.
pub(crate) fn failed_play_result_error(error: &str, client: bool, ends: bool) -> String {
    let rerun = if client {
        "`rbx lc 'LUAU'`"
    } else {
        "`rbx l --server 'LUAU'`"
    };
    if error.contains(RUNNER_TIMEOUT_HINT) {
        let raise = if ends {
            "raise this command's -t SECONDS".to_string()
        } else {
            format!(
                "raise this command's -t SECONDS, or rerun the chunk with {rerun} -t SECONDS; the session is still running"
            )
        };
        return error.replacen(RUNNER_TIMEOUT_HINT, &raise, 1);
    }
    let separator = if error.contains("\nHint: ") {
        "; "
    } else {
        "\nHint: "
    };
    let next = if ends {
        "correct the chunk and run this again; with --keep-open the session stays for `rbx l`"
            .to_string()
    } else {
        format!("the session is still running; {rerun} reruns the chunk")
    };
    format!("{error}{separator}{next}")
}

/// A failed Luau run as the plugin reported it: the folded message, plus the
/// console lines Studio logged during the run on their own.
#[derive(Debug)]
pub(crate) struct LuauRunFailure {
    message: String,
    pub(crate) console_errors: Vec<String>,
}

/// What a chunk that ran out of time inside an event's `:Wait()` is told in
/// place of "pass -t": more time does not bring back an event that fired
/// before the chunk listened.
const EVENT_WAIT_HINT: &str = "the chunk was still waiting in `:Wait()` on an event; one fired before the chunk ran is missed, so connect in one `rbx l`/`rbx lc` (its connections live 120 s), fire it, then read; pass -t SECONDS only for an event still to come";

impl LuauRunFailure {
    /// A timeout in a line that waits on an event with `:Wait()` says so.
    pub(crate) fn with_event_wait_hint(mut self) -> Self {
        let first = self.message.lines().next().unwrap_or_default();
        if first.contains(":Wait()") {
            self.message = self
                .message
                .replacen(RUNNER_TIMEOUT_HINT, EVENT_WAIT_HINT, 1);
        }
        self
    }

    /// The same failure with a hint line, unless it already carries one.
    pub(crate) fn with_hint(mut self, hint: Option<&str>) -> Self {
        if let Some(hint) = hint
            && !self.message.contains("\nHint: ")
        {
            self.message.push_str("\nHint: ");
            self.message.push_str(hint);
        }
        self
    }

    /// The same failure named after the runtime it came from, keeping the
    /// console lines a JSON caller reads as `consoleErrors`.
    pub(crate) fn in_context(mut self, label: &str) -> Self {
        self.message = format!("[{label}] {}", self.message);
        self
    }
}

impl fmt::Display for LuauRunFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for LuauRunFailure {}

pub(crate) fn ensure_luau_api_ok(result: &Value) -> Result<()> {
    if result.get("ok").and_then(Value::as_bool) == Some(false) {
        let message = result
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("Luau command failed");
        let captured = result
            .get("output")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(crate::studio::automation::console_entry_line)
            .collect::<Vec<_>>()
            .join("\n");
        let console_errors = result
            .get("consoleErrors")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect::<Vec<_>>();
        let console = console_errors.join(
            "
",
        );
        let mut text = message.to_string();
        if !captured.is_empty() {
            text.push_str(
                "
Command output:
",
            );
            text.push_str(&captured);
        }
        // An error of another thread comes with what the chunk returned.
        if let Some(values) = result["results"].as_array().filter(|v| !v.is_empty()) {
            text.push_str("\nReturned:");
            for value in values {
                text.push('\n');
                text.push_str(&value_text(value, values.len() == 1));
            }
        }
        if !console.is_empty() {
            text.push_str(
                "
Studio logged during the run:
",
            );
            text.push_str(&console);
        }
        if let Some(hint) = luau_error_hint(&text) {
            text.push_str("\nHint: ");
            text.push_str(hint);
        } else if let Some((_, tail)) = message.split_once("is not a valid member of ")
            && let Some(class) = tail.split_whitespace().next()
            && !tail
                .lines()
                .next()
                .is_some_and(|line| line.contains("\"; "))
        {
            let command = match result["context"].as_str() {
                Some("client" | "play-client") => "rbx lc",
                Some("server" | "play-server") => "rbx l --server",
                _ => "rbx l --edit",
            };
            text.push_str(&format!("\nHint: Inspect the {class} in this runtime with `{command} 'return instance.ClassName, instance:GetChildren()'`. For optional children use FindFirstChild."));
        }
        return Err(LuauRunFailure {
            message: text,
            console_errors,
        }
        .into());
    }
    Ok(())
}

pub(crate) fn print_json_output(value: &Value, pretty: bool) -> Result<()> {
    // An output holds the payload a handle stands for.
    let resolved;
    let value = if crate::settings::held::holds_a_handle(value) {
        let mut owned = value.clone();
        crate::settings::held::resolve_all(&mut owned);
        resolved = owned;
        &resolved
    } else {
        value
    };
    let captured = CAPTURED_OUTPUT.with_borrow_mut(|output| match output {
        Ok(output) => {
            *output = Some(if CAPTURE_MODE.get() == CaptureMode::Text {
                let mut text = relativize_project_paths(value.clone());
                shorten_single_precision_floats(&mut text);
                text
            } else {
                value.clone()
            });
            true
        }
        Err(()) => false,
    });
    if captured {
        return Ok(());
    }
    let fields = FIELDS.lock_recover().clone();
    let relative;
    let value = if MODE.load(Ordering::Relaxed) == 0 {
        let mut text = relativize_project_paths(value.clone());
        shorten_single_precision_floats(&mut text);
        trim_store_edit_result(&mut text, fields.is_some());
        relative = text;
        &relative
    } else {
        value
    };
    let projected;
    let value = if let Some(fields) = fields.as_deref() {
        projected = project_fields(value, fields);
        &projected
    } else {
        value
    };
    let text = if global_pretty_output(pretty) && !STREAM.load(Ordering::Relaxed) {
        serde_json::to_string_pretty(value)?
    } else {
        serde_json::to_string(value)?
    };
    super::answers::says(&text);
    println!("{text}");
    Ok(())
}

/// Prints a result that holds long lists of records: in words, each of them is
/// a table that names its keys once.
pub(crate) fn print_tables(value: &Value) -> Result<()> {
    if !prints_words() {
        return print_json_result(value, false);
    }
    let text = value_text(&relativize_project_paths(value.clone()), true);
    super::answers::says(&text);
    println!("{text}");
    failed_result(value)
}

pub(crate) fn print_json_result(value: &Value, pretty: bool) -> Result<()> {
    print_json_output(value, pretty)?;
    failed_result(value)
}

fn failed_result(value: &Value) -> Result<()> {
    if value["ok"] == false {
        return Err(ReportedFailure.into());
    }
    Ok(())
}

/// How `print_json_output` prints a result that goes to stdout as it stands,
/// for a command that prints a large one a part at a time.
pub(crate) struct JsonParts {
    pub(crate) text_mode: bool,
    pub(crate) pretty: bool,
}

/// None where `print_json_output` needs its result whole: one that is
/// captured, projected by `--fields`, or a line of an automation process.
pub(crate) fn json_parts(pretty: bool) -> Option<JsonParts> {
    let whole = output_is_captured()
        || FIELDS.lock_recover().is_some()
        || crate::app::context::automation_stdio();
    (!whole).then(|| JsonParts {
        text_mode: MODE.load(Ordering::Relaxed) == 0,
        pretty: global_pretty_output(pretty) && !STREAM.load(Ordering::Relaxed),
    })
}

impl JsonParts {
    /// The text `print_json_output` prints for `value`, a result that is no
    /// store edit or held review, or a value within one.
    pub(crate) fn text(&self, mut value: Value) -> Result<String> {
        if self.text_mode {
            value = relativize_project_paths(value);
            shorten_single_precision_floats(&mut value);
        }
        Ok(if self.pretty {
            serde_json::to_string_pretty(&value)?
        } else {
            serde_json::to_string(&value)?
        })
    }
}

/// What the result of a store edit repeats, which its text form leaves out:
/// the store files that `changedPaths` already names, the store index and the
/// split path (printed as one dotted `path`), the files of a folder that
/// changed whole, what a copy holds below its root, the push summary's own
/// `ok` and its `persistence`, the read-back's path and class once `verified`
/// is true, and, unless `--fields` may name them, settings ids, the services
/// of a move, a store that was not removed and the script files that
/// `changedPaths` names. A result without `changedPaths` is not a
/// store edit and stays, and so does a captured result, which keeps every
/// field for its reader.
fn trim_store_edit_result(value: &mut Value, keep_ids: bool) {
    let Some(result) = value.as_object_mut() else {
        return;
    };
    if !keep_ids {
        result.remove("rootSettingsIds");
    }
    let Some(changed) = result.get("changedPaths").and_then(Value::as_array) else {
        return;
    };
    let stores = ["settingsFile", "sourceSettingsFile", "targetSettingsFile"];
    let told = stores.map(|key| {
        (result.get(key)).is_some_and(|file| changed.is_empty() || changed.contains(file))
    });
    for (key, told) in stores.into_iter().zip(told) {
        if told {
            result.remove(key);
        }
    }
    for key in ["changedPaths", "removedSourcePaths"] {
        if let Some(paths) = result.get_mut(key).and_then(Value::as_array_mut) {
            fold_whole_folders(paths);
        }
    }
    if result.contains_key("rootSettingsId") || result.contains_key("rootSettingsIds") {
        result.remove("settingsIds");
        result.remove("sourceCopies");
    }
    let segments = result
        .get("pathSegments")
        .and_then(Value::as_array)
        .and_then(|segments| {
            segments
                .iter()
                .map(|segment| segment.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()
        });
    let ordinals = result
        .get("pathOrdinals")
        .and_then(Value::as_array)
        .and_then(|ordinals| {
            ordinals
                .iter()
                .map(|ordinal| ordinal.as_u64().map(|ordinal| ordinal as usize))
                .collect::<Option<Vec<_>>>()
        });
    if !result.contains_key("path")
        && let Some(segments) = segments
        && let Some(path) =
            crate::bytecode::explorer::compact_path_string(&segments, ordinals.as_deref())
    {
        for key in ["pathSegments", "pathOrdinals", "index"] {
            result.remove(key);
        }
        result.insert("path".to_string(), Value::String(path));
    }
    if !keep_ids {
        for key in ["storeRemoved", "sourceStoreRemoved"] {
            if result.get(key) == Some(&Value::Bool(false)) {
                result.remove(key);
            }
        }
        for key in [
            "settingsId",
            "settingsIds",
            "rootSettingsId",
            "removedSettingsIds",
            "sourceWrites",
            "sourceCopies",
            "removedSourcePaths",
            "sourceService",
            "sourceSettingsFile",
            "targetService",
            "targetSettingsFile",
            "stores",
        ] {
            result.remove(key);
        }
        if result.contains_key("path") {
            for key in ["service", "name", "className"] {
                result.remove(key);
            }
        }
        let all_listed = !result.contains_key("truncated");
        if let Some(ops) = result.get_mut("ops").and_then(Value::as_array_mut) {
            let mut counts = BTreeMap::<_, u64>::new();
            ops.retain_mut(|op| {
                let Some(done) = done_as_written(op) else {
                    *op = Value::String(op_line(op.take()));
                    return true;
                };
                *counts.entry(done).or_default() += op["count"].as_u64().unwrap_or(1);
                false
            });
            let counts = counts.into_iter().filter(|_| all_listed);
            let counts = counts.map(|(done, count)| json!(format!("{count} {done}")));
            ops.splice(..0, counts.collect::<Vec<_>>());
            // `applied` counts them, and all of them did what was written.
            if ops.is_empty() && !all_listed {
                result.remove("ops");
                result.remove("truncated");
            }
        }
        if let Some(left_out) = result.remove("leftOut").and_then(|count| count.as_u64()) {
            let lists = ["instances", "removed", "renamed"];
            let list = lists.into_iter().find(|key| result.contains_key(*key));
            if let Some(list) = list.and_then(|key| result.get_mut(key)?.as_array_mut()) {
                list.push(json!(format!("+{left_out} more")));
                result.remove("truncated");
            }
        }
    }
    if let Some(push) = result.get_mut("push").and_then(Value::as_object_mut) {
        if push.get("ok") == Some(&Value::Bool(true)) {
            push.remove("ok");
        }
        push.remove("persistence");
        if push.is_empty() {
            result.remove("push");
        }
    }
    if !keep_ids && result.get("verified") == Some(&Value::Bool(true)) {
        // Studio holds what the edit wrote.
        result.remove("studioApplied");
        if result.contains_key("set") {
            result.remove("studio");
        }
    }
    if result.get("verified") == Some(&Value::Bool(true))
        && let Some(studio) = result.get_mut("studio").and_then(Value::as_object_mut)
    {
        studio.remove("path");
        studio.remove("class");
        if studio.is_empty() {
            result.remove("studio");
        }
    }
}

/// `created` or `set` for an op of a batch that did what it says and left
/// nothing to tell.
pub(crate) fn done_as_written(op: &Value) -> Option<&'static str> {
    let fields = op.as_object()?;
    let done = match (op["op"].as_str()?, op["action"].as_str()) {
        (_, Some("created")) => "created",
        ("set", None) => "set",
        ("add", None) => "created",
        _ => return None,
    };
    let clear = |(field, value): (&String, &Value)| match field.as_str() {
        "attributeTypes" => (value.as_object().into_iter().flat_map(Map::values)).all(|kind| {
            ["number", "string", "boolean"]
                .iter()
                .any(|plain| kind == plain)
        }),
        field => [
            "op", "action", "id", "ref", "path", "count", "props", "attrs",
        ]
        .contains(&field),
    };
    fields.iter().all(clear).then_some(done)
}

/// What an op of a batch did: `clone StarterGui.B from=StarterGui.A`.
fn op_line(mut op: Value) -> String {
    let mut take = |key| op.as_object_mut().and_then(|op| op.remove(key));
    take("id");
    let named = [take("op"), take("path")];
    let named = named.iter().flatten().filter_map(Value::as_str);
    let named = named.map(String::from).collect::<Vec<_>>();
    [named, field_texts(Some(&op), None, Place::Row)]
        .concat()
        .join(" ")
}

const FOLDED_FILES: usize = 4;

/// Names a folder once, with its number of files, in place of the files
/// `paths` lists below it, where it holds no other file or is gone.
fn fold_whole_folders(paths: &mut Vec<Value>) {
    let files = (paths.iter().filter_map(Value::as_str))
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    let mut below = BTreeMap::<&Path, Vec<&Path>>::new();
    for file in &files {
        for folder in file.ancestors().skip(1) {
            below.entry(folder).or_default().push(file);
        }
    }
    let changed_whole = |folder: &Path, listed: &[&Path]| {
        listed.len() >= FOLDED_FILES
            && (!folder.exists()
                || listed.iter().all(|file| file.exists())
                    && (WalkDir::new(folder).into_iter().flatten())
                        .filter(|entry| entry.file_type().is_file())
                        .take(listed.len() + 1)
                        .count()
                        == listed.len())
    };
    let mut folders = Vec::<(&Path, usize)>::new();
    for (folder, listed) in &below {
        let within = folders
            .last()
            .is_some_and(|(last, _)| folder.starts_with(last));
        if !within && !folder.as_os_str().is_empty() && changed_whole(folder, listed) {
            folders.push((folder, listed.len()));
        }
    }
    let mut named = Vec::new();
    paths.retain_mut(|path| {
        let file = Path::new(path.as_str().unwrap_or_default());
        let Some((folder, count)) = (folders.iter()).find(|(folder, _)| file.starts_with(folder))
        else {
            return true;
        };
        let first = !named.contains(folder);
        if first {
            named.push(*folder);
            *path = Value::String(format!("{}/ ({count} files)", folder.display()));
        }
        first
    });
}

static PROJECT_PREFIXES: std::sync::Mutex<Option<(std::path::PathBuf, Vec<String>)>> =
    std::sync::Mutex::new(None);

fn project_prefixes() -> Vec<String> {
    let Ok(dir) = std::env::current_dir() else {
        return Vec::new();
    };
    let mut cached = PROJECT_PREFIXES.lock_recover();
    if let Some((cached_dir, prefixes)) = cached.as_ref()
        && cached_dir == &dir
    {
        return prefixes.clone();
    }
    let text = dir
        .to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_string();
    let mut prefixes = vec![format!("{text}\\"), format!("{text}/")];
    let forward = text.replace('\\', "/");
    if forward != text {
        prefixes.push(format!("{forward}/"));
    }
    *cached = Some((dir, prefixes.clone()));
    prefixes
}

/// Text-mode output prints paths inside the working directory relative to it.
fn relativize_project_paths(mut value: Value) -> Value {
    let prefixes = project_prefixes();
    if prefixes.is_empty() {
        return value;
    }
    fn visit(value: &mut Value, prefixes: &[String]) {
        match value {
            Value::String(text) => {
                for prefix in prefixes {
                    if text.len() > prefix.len()
                        && text.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
                    {
                        text.drain(..prefix.len());
                        if text.contains('\\') {
                            *text = text.replace('\\', "/");
                        }
                        break;
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|item| visit(item, prefixes)),
            Value::Object(map) => map.values_mut().for_each(|item| visit(item, prefixes)),
            _ => {}
        }
    }
    visit(&mut value, &prefixes);
    value
}

/// Studio stores most numbers as single precision; their exact double
/// expansion (0.20000000298023224) costs tokens without adding information.
/// Text output prints the shortest decimal that round-trips the same f32.
pub(crate) fn shorten_single_precision_floats(value: &mut Value) {
    match value {
        Value::Number(number) => {
            if let Some(double) = number.as_f64()
                && number.as_i64().is_none()
                && number.as_u64().is_none()
                && double.is_finite()
            {
                let single = double as f32;
                if f64::from(single) == double
                    && let Ok(parsed) = single.to_string().parse::<f64>()
                    && let Some(shortened) = serde_json::Number::from_f64(parsed)
                {
                    *number = shortened;
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(shorten_single_precision_floats),
        Value::Object(map) => map.values_mut().for_each(shorten_single_precision_floats),
        _ => {}
    }
}

/// Removes null, empty-string, empty-array and empty-object members.
pub(crate) fn strip_empty(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.values_mut().for_each(strip_empty);
            map.retain(|_, entry| match entry {
                Value::Null => false,
                Value::String(text) => !text.is_empty(),
                Value::Array(items) => !items.is_empty(),
                Value::Object(members) => !members.is_empty(),
                _ => true,
            });
        }
        Value::Array(items) => items.iter_mut().for_each(strip_empty),
        _ => {}
    }
}

/// Removes the named members when they are empty arrays.
pub(crate) fn drop_empty(value: &mut Value, keys: &[&str]) {
    if let Some(map) = value.as_object_mut() {
        for key in keys {
            if map
                .get(*key)
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
            {
                map.remove(*key);
            }
        }
    }
}

/// Removes the named members when they are `false`.
pub(crate) fn drop_false(value: &mut Value, keys: &[&str]) {
    if let Some(map) = value.as_object_mut() {
        for key in keys {
            if map.get(*key) == Some(&Value::Bool(false)) {
                map.remove(*key);
            }
        }
    }
}

pub(crate) fn capture_json_output(run: impl FnOnce() -> Result<()>) -> Result<Value> {
    let (result, output, _) = capture_output(CaptureMode::Structured, run);
    result?;
    Ok(output.unwrap_or_else(|| serde_json::json!({})))
}

/// Runs a command with its printed result and stdout text captured instead
/// of written, shaped as `mode` would print them.
pub(crate) fn capture_output(
    mode: CaptureMode,
    run: impl FnOnce() -> Result<()>,
) -> (Result<()>, Option<Value>, String) {
    let stdout = (mode != CaptureMode::Structured).then(String::new);
    let outer = (
        CAPTURED_OUTPUT.replace(Ok(None)),
        CAPTURE_MODE.replace(mode),
        CAPTURED_STDOUT.replace(stdout),
    );
    let result = run();
    let output = CAPTURED_OUTPUT.replace(outer.0).unwrap_or_default();
    CAPTURE_MODE.set(outer.1);
    let stdout = CAPTURED_STDOUT.replace(outer.2).unwrap_or_default();
    (result, output, stdout)
}

pub(crate) fn automation_token(prefix: &str) -> String {
    let sequence = TOKEN_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!(
        "{prefix}_{:x}_{:x}_{:x}",
        std::process::id(),
        current_millis(),
        sequence
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_capture_within_another_leaves_the_outer_one_as_it_was() {
        let (ended, value, text) = capture_output(CaptureMode::Text, || {
            write_stdout(format_args!("before"));
            let (_, inner, lines) = capture_output(CaptureMode::Structured, || {
                assert!(!compact_text_output());
                write_stdout(format_args!("a line of a structured capture is printed"));
                print_json_output(&json!({ "inner": 0.1f32 }), false)
            });
            assert_eq!(
                (inner, lines.as_str()),
                (Some(json!({ "inner": 0.1f32 })), "")
            );
            assert!(compact_text_output());
            write_stdout(format_args!("after"));
            print_json_output(&json!({ "outer": 0.1f32 }), false)
        });
        ended.unwrap();
        assert_eq!(value, Some(json!({ "outer": 0.1 })));
        assert_eq!(text, "before\nafter\n");
        assert!(!output_is_captured());
    }

    #[test]
    fn a_failed_chunk_is_told_what_its_error_leaves_out() {
        let failed = |context: &str| json!({ "context": context, "error": "a:1: attempt to index nil with 'Gold'" });
        let clones = "return require(workspace.Shop:Clone())";
        for (code, context, hint) in [
            (clones, "edit", Some(CLONED_MODULE_HINT)),
            (clones, "server", None),
            ("return require(workspace.Shop)", "edit", None),
        ] {
            assert_eq!(luau_code_hint(code, &failed(context)), hint, "{code}");
        }
        let failure = |message: &str| LuauRunFailure {
            message: message.to_string(),
            console_errors: Vec::new(),
        };
        let late = format!("a:1: part.Touched:Wait()\nHint: {RUNNER_TIMEOUT_HINT}");
        let told = failure(&late).with_event_wait_hint();
        let told = told.with_hint(Some("no second")).in_context("server");
        let waits = format!("[server] a:1: part.Touched:Wait()\nHint: {EVENT_WAIT_HINT}");
        assert_eq!(told.to_string(), waits);
        let slow = format!("a:1: task.wait(99)\nHint: {RUNNER_TIMEOUT_HINT}");
        assert_eq!(failure(&slow).with_event_wait_hint().to_string(), slow);
        let told = failure("broken").with_hint(None).with_hint(Some("do this"));
        assert_eq!(told.to_string(), "broken\nHint: do this");
    }

    #[test]
    fn named_fields_are_kept_in_each_record_with_its_error() {
        let fields = ["name".to_string()];
        let answer = json!({
            "count": 2,
            "rows": [{ "name": "A", "size": 1 }, { "size": 2, "error": "gone" }],
        });
        let kept = json!({ "rows": [{ "name": "A" }, { "error": "gone" }] });
        assert_eq!(project_fields(&answer, &fields), kept);
    }

    #[test]
    fn the_log_of_stalls_starts_anew_when_it_is_full() {
        let path = crate::tests::support::temp_dir("watchdog").join("logs/stalls.jsonl");
        append_watchdog_jsonl(&path, &json!({ "incident": 1 }));
        append_watchdog_jsonl(&path, &json!({ "incident": 2 }));
        let first = std::fs::read_to_string(&path).unwrap();
        assert_eq!(first, "{\"incident\":1}\n{\"incident\":2}\n");
        let full = vec![b' '; WATCHDOG_LOG_LIMIT as usize + 1];
        std::fs::write(&path, &full).unwrap();
        append_watchdog_jsonl(&path, &json!({ "incident": 3 }));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{\"incident\":3}\n"
        );
        assert_eq!(std::fs::read(path.with_extension("jsonl.1")).unwrap(), full);
    }

    #[test]
    fn a_store_edit_names_a_folder_that_changed_whole_once() {
        let root = crate::tests::support::temp_dir("folded-paths");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = std::fs::remove_dir_all(&root);
        });
        let path = |name: &str| root.join(name).to_string_lossy().into_owned();
        let listed = |folder: &str, count: usize| {
            (0..count)
                .map(|index| path(&format!("{folder}/Kit/{index}.luau")))
                .collect::<Vec<_>>()
        };
        for file in [listed("New", 4), listed("Part", 5), listed("Few", 2)].concat() {
            std::fs::create_dir_all(std::path::Path::new(&file).parent().unwrap()).unwrap();
            std::fs::write(file, "").unwrap();
        }
        let named = |folder: &str, count: usize| {
            let folder = root.join(folder);
            vec![format!("{}/ ({count} files)", folder.display())]
        };
        for (changed, shown) in [
            (listed("New", 4), named("New", 4)),
            (listed("Old", 6), named("Old", 6)),
            (listed("Part", 4), listed("Part", 4)),
            (listed("Few", 2), listed("Few", 2)),
            (
                [listed("Old", 5), listed("New", 4), vec![path("a.renium")]].concat(),
                [named("Old", 5), named("New", 4), vec![path("a.renium")]].concat(),
            ),
        ] {
            let mut result = serde_json::json!({
                "changedPaths": changed,
                "removedSourcePaths": changed,
                "rootSettingsId": "a",
                "settingsIds": ["a", "b"],
                "sourceCopies": [{}],
            });
            super::trim_store_edit_result(&mut result, true);
            assert_eq!(
                result,
                serde_json::json!({
                    "changedPaths": shown,
                    "removedSourcePaths": shown,
                    "rootSettingsId": "a",
                })
            );
        }
    }

    #[test]
    fn a_stall_names_what_was_open_and_not_a_culprit() {
        let line = |kind: &str| {
            watchdog_line(&json!({"kind": kind, "source": "request:play", "elapsedMs": 1200}))
        };
        assert!(line("heartbeat_stall").contains(" open=request:play "));
        assert!(line("slow_slice").contains(" source=request:play "));
        assert!(line("slow_slice").contains(" elapsedMs=1200 "));
    }

    #[test]
    fn a_full_log_goes_aside_once() {
        let root = crate::tests::support::temp_dir("log-aside");
        let (log, aside) = (root.join("daemon.log"), root.join("daemon.log.1"));
        std::fs::write(&log, "new").unwrap();
        rotate_if_large(&log);
        assert!(!aside.exists());
        let file = std::fs::File::options().write(true).open(&log).unwrap();
        file.set_len(LOG_FILE_LIMIT + 1).unwrap();
        drop(file);
        std::fs::write(&aside, "old").unwrap();
        rotate_if_large(&log);
        assert!(!log.exists());
        assert_eq!(aside.metadata().unwrap().len(), LOG_FILE_LIMIT + 1);
    }

    #[test]
    fn a_terminal_is_sent_no_control_characters_from_project_data() {
        let name = "Door\u{1b}]0;title\u{7}\u{9b}2J\u{202e}txt";
        let line = format!("Workspace\n\t{name} Part\r\n");
        assert_eq!(
            terminal_text(line.clone(), true),
            "Workspace\n\tDoor\\u{1b}]0;title\\u{7}\\u{9b}2J\\u{202e}txt Part\r\n"
        );
        assert_eq!(terminal_text(line.clone(), false), line);
        assert_eq!(visible("a\nb"), "a\\u{a}b");
        assert!(matches!(visible("plain ☕"), Cow::Borrowed(_)));
    }

    #[test]
    fn a_batch_counts_the_plain_ops_and_a_refusal_leaves_out_the_plugins_line() {
        let mut batch = serde_json::json!({
            "ok": true, "stores": 1, "changedPaths": ["instances/StarterGui.renium"],
            "ops": [
                { "id": "1", "op": "set", "path": "StarterGui.Shop", "props": ["Size", "Position"] },
                { "op": "upsert", "path": "StarterGui.Shop.Buy", "action": "created", "count": 3 },
                {
                    "op": "upsert", "path": "StarterGui.Shop.Pad", "action": "created",
                    "attributeTypes": { "Price": "number" },
                },
                {
                    "op": "upsert", "path": "StarterGui.Shop.At", "action": "created",
                    "attributeTypes": { "Spot": "Vector3" },
                },
                { "op": "clone", "from": "StarterGui.A", "path": "StarterGui.B", "count": 2 },
            ],
        });
        super::trim_store_edit_result(&mut batch, false);
        assert_eq!(
            batch,
            serde_json::json!({
                "ok": true, "changedPaths": ["instances/StarterGui.renium"],
                "ops": [
                    "4 created",
                    "1 set",
                    "upsert StarterGui.Shop.At action=created attributeTypes={\"Spot\":\"Vector3\"}",
                    "clone StarterGui.B count=2 from=StarterGui.A",
                ],
            })
        );
        let mut long = serde_json::json!({
            "ok": true, "changedPaths": ["instances/Workspace.renium"], "applied": 120, "truncated": true,
            "ops": [{ "op": "upsert", "path": "Workspace.A", "action": "created" }],
        });
        super::trim_store_edit_result(&mut long, false);
        assert_eq!(
            long,
            serde_json::json!({
                "ok": true, "changedPaths": ["instances/Workspace.renium"], "applied": 120,
            })
        );
        let mut set = serde_json::json!({
            "ok": true, "changedPaths": ["instances/Workspace.renium"], "set": ["Anchored"],
            "instances": ["Workspace.A"], "leftOut": 4, "truncated": true,
            "studio": { "Anchored": true }, "studioApplied": { "missing": [], "renamed": 1 },
            "verified": true,
        });
        super::trim_store_edit_result(&mut set, false);
        assert_eq!(
            set,
            serde_json::json!({
                "ok": true, "changedPaths": ["instances/Workspace.renium"], "set": ["Anchored"],
                "instances": ["Workspace.A", "+4 more"], "verified": true,
            })
        );
        for verified in [true, false] {
            let studio = serde_json::json!({ "path": "A", "class": "Part", "kept": 1 });
            let mut one = serde_json::json!({
                "pathSegments": ["Workspace", "Pad"], "pathOrdinals": [1, 2], "index": 4,
                "studio": studio, "verified": verified, "changedPaths": [],
            });
            super::trim_store_edit_result(&mut one, true);
            let left = if verified {
                serde_json::json!({ "kept": 1 })
            } else {
                studio
            };
            let told = serde_json::json!({
                "path": "Workspace.Pad[2]", "studio": left, "verified": verified, "changedPaths": [],
            });
            assert_eq!(one, told);
        }

        let line = "user_Renium.rbxm.Renium.Renium.BridgeView:264: ";
        for (said, kept) in [("Use rbx sc", false), ("attempt to index nil", true)] {
            let message = format!("{line}{said}");
            let told = if kept { &message } else { said };
            assert_eq!(without_plugin_line(&message), told);
        }
    }
}
