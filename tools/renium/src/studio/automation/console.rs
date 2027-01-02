use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::{Value, json};

use super::pushed::awaited_child;
use super::{console_entry_level, explain_all_missing, play_news, wait_for_player_bridge};
use crate::app::output::{ensure_plugin_api_ok, print_json_output};
use crate::automation::tools::{ScriptMapping, relative};
use crate::automation::{DaemonFailure, op};
use crate::cli::PluginConsoleOutputArgs;
use crate::daemon::{daemon_control_request, try_daemon_control_request};
use crate::project::config;
use crate::studio::bridge::{
    BridgeServer, BridgeTarget, PlayRuntime, for_request, request_edit_runtime,
};

/// How Studio's warning about a `WaitForChild` that may never return begins.
pub(super) const INFINITE_YIELD: &str = "Infinite yield possible on ";

fn is_infinite_yield(entry: &Value) -> bool {
    let message = entry["message"].as_str();
    message.is_some_and(|message| message.starts_with(INFINITE_YIELD))
}

pub(crate) fn get_console_output_command(mut args: PluginConsoleOutputArgs) -> Result<()> {
    if args.errors {
        args.level = vec!["error".into()];
        args.all = !args.follow && !args.server && !args.client && args.player.is_none();
    }
    if args.follow {
        anyhow::ensure!(
            !crate::is_mcp_child(),
            "`co --follow` prints until it is stopped, so this call would never be answered. `rbx co` names the last line as `nextSeq`, and `rbx co --since NEXTSEQ` reads on from there"
        );
        return follow_console_via_daemon(&args);
    }
    let mut result = daemon_control_request(
        op::CONSOLE,
        None,
        console_daemon_parameters(&args, args.since_seq, args.clear, args.from_oldest),
        false,
    )?;
    if args.all {
        compact_all_console_result(&mut result);
        if crate::app::output::compact_text_output() {
            let text = format_all_console_text(&result, Rest::Asked);
            crate::app::output::write_stdout(format_args!("{text}\n"));
            return Ok(());
        }
        return print_json_output(&result, false);
    }
    if let Some(map) = result.as_object_mut() {
        map.remove("count");
    }
    crate::app::output::drop_false(&mut result, &["hasMore", "truncated"]);
    compact_console_entries(&mut result);
    if crate::app::output::compact_text_output() {
        return print_console_text(&result, args.since_seq);
    }
    print_json_output(&result, false)
}

fn compact_all_console_result(result: &mut Value) {
    if let Some(server) = result.get_mut("server") {
        compact_side_console(server);
    }
    if let Some(clients) = result.get_mut("clients").and_then(Value::as_array_mut) {
        for client in clients {
            compact_side_console(client);
        }
    }
}

fn compact_side_console(side: &mut Value) {
    if let Some(map) = side.as_object_mut() {
        map.remove("count");
        map.remove("ok");
    }
    crate::app::output::drop_false(side, &["hasMore", "truncated"]);
    compact_console_entries(side);
}

/// Where the lines and names are that a console text leaves out.
#[derive(Clone, Copy)]
pub(super) enum Rest {
    /// In the console the call asked for.
    Asked,
    /// In the console of a running session, for a reply that reports its errors.
    Listed,
    /// Nowhere: the session ended with the call.
    Gone,
}

impl Rest {
    /// How many similar messages a line names.
    fn names(self) -> usize {
        match self {
            Self::Listed => REPORTED_NAMES,
            Self::Asked | Self::Gone => usize::MAX,
        }
    }

    fn note(self) -> &'static str {
        match self {
            Self::Asked => "Older lines are left out; a larger -n shows them",
            Self::Listed => "`rbx co --all --level error -n 1000` lists all of them",
            Self::Gone => {
                "Older errors are left out; while Play runs, `rbx co --all --level error -n 1000` lists them"
            }
        }
    }
}

/// The consoles of a session as text.
pub(super) fn format_all_console_text(result: &Value, rest: Rest) -> String {
    let names = rest.names();
    let mut lines = ConsoleLines::default();
    if let Some(server) = result.get("server") {
        append_side(&mut lines, "server console:", server, names);
    }
    let servers = lines.text.len();
    if let Some(clients) = result.get("clients").and_then(Value::as_array) {
        for (index, client) in clients.iter().enumerate() {
            let player = client
                .get("player")
                .and_then(Value::as_u64)
                .unwrap_or((index + 1) as u64);
            let label = format!("client {player} console:");
            let own = lines.text.len();
            append_side(&mut lines, &label, client, names);
            if own > 1 && lines.text[own + 1..] == lines.text[1..servers] {
                lines.text.truncate(own);
                lines.text.push(format!("{label} the same as the server's"));
            }
        }
    }
    if lines.cut {
        lines.text.push(rest.note().to_string());
    }
    lines.text.join("\n")
}

pub(super) fn append_side(lines: &mut ConsoleLines, label: &str, side: &Value, names: usize) {
    if let Some(error) = side.get("error").and_then(Value::as_str) {
        lines.text.push(format!("{label} error: {error}"));
        return;
    }
    let entries = side
        .get("entries")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if entries.is_empty() {
        lines.text.push(format!("{label} empty"));
    } else {
        lines.text.push(label.to_string());
        let root = current_project_root();
        let own = lines_with_source(entries, root.as_deref(), names);
        lines.text.extend(own.text);
        lines.cut |= own.cut || side["leftOut"].is_u64();
    }
}

fn current_project_root() -> Option<PathBuf> {
    let cwd = std::env::current_dir().ok()?;
    crate::project::config::try_load_project(None, Some(&cwd))
        .ok()
        .flatten()
        .map(|loaded| loaded.root)
}

pub(super) fn lines_with_source(
    entries: &[Value],
    project_root: Option<&Path>,
    names: usize,
) -> ConsoleLines {
    let mut lines = play_console_lines(entries, names);
    let Some(root) = project_root else {
        return lines;
    };
    let source = config::source_root(root);
    let scripts = ScriptMapping::new(root, &source);
    for line in &mut lines.text {
        if (line.starts_with("[error] ") || line.contains(INFINITE_YIELD))
            && let Some(snippet) = source_snippet(line, root, &scripts)
        {
            line.push_str("\n  -> ");
            line.push_str(&snippet);
        }
    }
    lines
}

/// The scripts a message or a stack names with a line, as far as its shape
/// tells: `Script 'PATH', Line N` or `PATH:N`.
fn script_lines(text: &str) -> impl Iterator<Item = (String, usize)> {
    static FRAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"Script '([^']+)', Line (\d+)").expect("valid frame"));
    static PLACE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^(?:\[error\] )?([^:]+\.[^:]+):(\d+)|([^\s"'(),:]+\.[^\s"'(),:]+):(\d+)"#)
            .expect("valid place")
    });
    text.lines().flat_map(|line| {
        let named = if line.contains("Script '") {
            &FRAME
        } else {
            &PLACE
        };
        let captured = named.captures_iter(line).filter_map(|captured| {
            let path = captured.get(1).or_else(|| captured.get(3))?;
            let line = captured.get(2).or_else(|| captured.get(4))?;
            Some((path.as_str().to_owned(), line.as_str().parse().ok()?))
        });
        captured.collect::<Vec<_>>()
    })
}

/// The files and lines of the project that an entry names, from where it
/// happened out to what called it.
pub(super) fn script_places(entry: &Value, project_root: &Path) -> Vec<(PathBuf, usize)> {
    let source = config::source_root(project_root);
    let scripts = ScriptMapping::new(project_root, &source);
    let place = |(path, line): (String, usize)| {
        let file = scripts.first_file(&normalize_play_script_path(&path))?;
        Some((project_root.join(file), line))
    };
    let named = ["message", "where"].map(|part| entry[part].as_str().unwrap_or_default());
    let lines = named.into_iter().flat_map(script_lines);
    lines.filter_map(place).collect()
}

/// An entry on one line, with the line of source it comes from.
pub(super) fn entry_with_source(entry: &Value, project_root: &Path) -> String {
    let message = entry["message"].as_str().unwrap_or_default().trim_end();
    let stack = entry["where"].as_str().unwrap_or_default();
    let source = config::source_root(project_root);
    let scripts = ScriptMapping::new(project_root, &source);
    match source_snippet(&format!("{message}\n{stack}"), project_root, &scripts) {
        Some(snippet) => format!("{message} -> {snippet}"),
        None => message.to_string(),
    }
}

fn normalize_play_script_path(path: &str) -> String {
    let path = path.strip_prefix("game.").unwrap_or(path);
    if let Some(rest) = path.strip_prefix("Players.") {
        if let Some((_, tail)) = rest.split_once(".PlayerScripts.") {
            return format!("StarterPlayer.StarterPlayerScripts.{tail}");
        }
        if let Some((_, tail)) = rest.split_once(".PlayerGui.") {
            return format!("StarterGui.{tail}");
        }
    }
    path.to_string()
}

fn source_snippet(text: &str, project_root: &Path, scripts: &ScriptMapping) -> Option<String> {
    let (rel_file, line_no) = script_lines(text).find_map(|(path, line)| {
        let file = scripts.first_file(&normalize_play_script_path(&path))?;
        Some((file, line))
    })?;
    let tried = super::trial::files(project_root).remove(&rel_file);
    let rel_file = tried.map_or(rel_file, |file| relative(project_root, &file));
    let full = project_root.join(&rel_file);
    let content = std::fs::read_to_string(&full).ok()?;
    let source_line = content.lines().nth(line_no.checked_sub(1)?)?.trim();
    if source_line.is_empty() {
        return None;
    }
    let clipped: String = source_line.chars().take(160).collect();
    Some(format!("{rel_file}:{line_no} | {clipped}"))
}

/// Text mode prints one header line (`nextSeq`, which `--since-seq` continues
/// from, and the filter counts) and then a line per distinct message as
/// `[level] message`, repeats collapsed as a Play start prints them; json
/// mode keeps the entry objects with `seq` and `time`.
fn print_console_text(result: &Value, since_seq: u64) -> Result<()> {
    print_json_output(&console_text_header(result, since_seq), false)?;
    let entries = result
        .get("entries")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let root = current_project_root();
    for line in lines_with_source(entries, root.as_deref(), usize::MAX).text {
        println!("{line}");
    }
    io::stdout().flush()?;
    Ok(())
}

/// The header of a text-mode read. `ok` is always true there and the lines
/// carry their own repeat counts, so both go, as does an `epoch` the caller
/// did not continue from.
fn console_text_header(result: &Value, since_seq: u64) -> Value {
    let mut header = result.clone();
    if let Some(map) = header.as_object_mut() {
        map.remove("entries");
        map.remove("ok");
        map.remove("folded");
        if since_seq == 0 {
            map.remove("epoch");
        }
    }
    header
}

/// `[level] message`, with a repeat count when consecutive lines were folded
/// and continuation lines indented so one entry stays one block.
pub(crate) fn console_entry_line(entry: &Value) -> String {
    let mut line = console_line_start(entry);
    if let Some(repeat) = entry.get("repeat").and_then(Value::as_u64)
        && repeat > 1
    {
        line.push_str(&format!(" (x{repeat})"));
    }
    add_stack(&mut line, entry);
    line
}

fn add_stack(line: &mut String, entry: &Value) {
    if let Some(stack) = entry["where"].as_str() {
        line.push_str("\n  ");
        line.push_str(&stack.replace('\n', "\n  "));
    }
}

fn console_line_start(entry: &Value) -> String {
    let level = console_level(entry);
    let message = match entry["values"].as_array() {
        Some(values) => values
            .iter()
            .map(|value| match value.as_str() {
                Some(text) => text.to_string(),
                None => super::result_text::value_text(value, values.len() == 1),
            })
            .collect::<Vec<_>>()
            .join("\t"),
        None => entry["message"].as_str().unwrap_or_default().to_string(),
    };
    format!("[{level}] {}", message.trim_end().replace('\n', "\n  "))
}

/// The text a Play start prints for one console: a line per distinct message
/// in the `rbx co` shape, without times. Identical messages collapse into the
/// first with ` (xN)`, messages that differ only in a long number (an asset
/// or user id) or, for what the engine could not load, in an instance path into
/// the first with ` (+N similar: IDS OR PATHS)`, at most `names` of them, and
/// the stack follows its error as indented lines; the same message from another
/// location keeps its own line. Counts, coordinates and line numbers are short
/// and keep their lines apart. Of the errors in Roblox's own scripts, where one
/// brings the next, only the first is told, with the number of the others.
pub(super) fn play_console_lines(entries: &[Value], names: usize) -> ConsoleLines {
    struct Group<'a> {
        entry: &'a Value,
        same: u64,
        similar: u64,
        names: Vec<&'a str>,
    }
    let mut groups: Vec<Group> = Vec::new();
    let mut positions: HashMap<(&str, String, &str), usize> = HashMap::new();
    for entry in entries {
        let message = entry
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let repeat = entry
            .get("repeat")
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .max(1);
        let place = entry
            .get("where")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let (pattern, place) = if message.starts_with(ROBLOX_SCRIPT) {
            (ROBLOX_SCRIPT.to_string(), "")
        } else if console_level(entry) == "error" && !names_script(entry) {
            (without_paths(message), place)
        } else {
            (digit_pattern(message), place)
        };
        let key = (console_entry_level(entry), pattern, place);
        match positions.get(&key) {
            Some(&position) => {
                let group = &mut groups[position];
                if group.entry.get("message").and_then(Value::as_str) == Some(message) {
                    group.same += repeat;
                } else {
                    group.similar += repeat;
                    if message.starts_with(ROBLOX_SCRIPT) {
                        continue;
                    }
                    let first = group.entry["message"].as_str().unwrap_or_default();
                    for name in differing_names(first, message) {
                        if !group.names.contains(&name) {
                            group.names.push(name);
                        }
                    }
                }
            }
            None => {
                positions.insert(key, groups.len());
                groups.push(Group {
                    entry,
                    same: repeat,
                    similar: 0,
                    names: Vec::new(),
                });
            }
        }
    }
    let cut = groups.iter().any(|group| group.names.len() > names);
    let text = groups
        .iter()
        .map(|group| {
            let mut line = console_line_start(group.entry);
            if line.contains(CHAT_START) {
                return format!("[error] {CHAT_START} (Roblox's own chat, not the game)");
            }
            if group.same > 1 {
                line.push_str(&format!(" (x{})", group.same));
            }
            if group.similar > 0 {
                let message = group.entry["message"].as_str().unwrap_or_default();
                let what = match message.starts_with(ROBLOX_SCRIPT) {
                    true => "more in Roblox's own scripts",
                    false => "similar",
                };
                line.push_str(&format!(" (+{} {what}", group.similar));
                let (shown, more) = group.names.split_at(group.names.len().min(names));
                if !shown.is_empty() {
                    line.push_str(&format!(": {}", shown.join(", ")));
                }
                if !more.is_empty() {
                    line.push_str(&format!(" and {} more", more.len()));
                }
                line.push(')');
            }
            add_stack(&mut line, group.entry);
            if line.contains(NO_STORES) {
                line.push_str("\n  `rbx play -r --saves copy` gives this place empty stores");
            }
            super::own_lines::console_line(&line)
        })
        .collect();
    ConsoleLines { text, cut }
}

/// How Studio refuses DataStoreService in a place that was never published.
const NO_STORES: &str = "You must publish this place to the web to access DataStore";
/// What the chat that Roblox adds to a game says where its start came first.
const CHAT_START: &str = "SetCore: CoreGuiChatConnections has not been registered";
/// Whether an error is of a script of Roblox's own, which no game can change.
pub(crate) fn is_of_roblox(message: &str) -> bool {
    message.starts_with(ROBLOX_SCRIPT) || message.contains(CHAT_START)
}
/// Leaves out of the errors of a start what the chat that Roblox adds says,
/// which no game can change.
pub(super) fn drop_chat_start(errors: &mut Value) {
    let sides = errors.as_object_mut().into_iter();
    let sides = sides
        .flat_map(|sides| sides.values_mut())
        .flat_map(|side| match side {
            Value::Array(clients) => clients.iter_mut().collect(),
            side => vec![side],
        });
    for entries in sides.filter_map(|side| side.get_mut("entries")?.as_array_mut()) {
        entries.retain(|entry| {
            let message = entry["message"].as_str().unwrap_or_default();
            !message.contains(CHAT_START)
        });
    }
}

/// How the engine begins a message of a script of its own.
const ROBLOX_SCRIPT: &str = "[Roblox][";

/// Console entries as text, and whether some names are left out.
#[derive(Default)]
pub(super) struct ConsoleLines {
    pub(super) text: Vec<String>,
    cut: bool,
}

/// How many similar errors a reply names that was not asked for them.
pub(super) const REPORTED_NAMES: usize = 8;

/// The shortest run of digits that reads as an id rather than a value.
const ID_DIGITS: usize = 6;

/// The ids and paths in `message` that a `first` one like it does not have.
fn differing_names<'a>(first: &str, message: &'a str) -> Vec<&'a str> {
    let words = first.split(' ').zip(message.split(' '));
    let differing = words.filter(|(own, word)| own != word);
    let names = differing.flat_map(|(_, word)| {
        let numbers = word.split(|character: char| !character.is_ascii_digit());
        let ids = numbers.filter(|digits| digits.len() >= ID_DIGITS);
        let ids = ids.collect::<Vec<_>>();
        match ids.is_empty() {
            true => vec![word.trim_end_matches(['.', ':', ','])],
            false => ids,
        }
    });
    names.filter(|name| !first.contains(name)).collect()
}

/// A message with every run of `ID_DIGITS` or more digits replaced by one
/// `0`, so two messages that differ only in an id compare equal while a
/// counter or a coordinate keeps them apart.
pub(super) fn digit_pattern(message: &str) -> String {
    let mut pattern = String::with_capacity(message.len());
    let mut run = String::new();
    let flush = |run: &mut String, pattern: &mut String| {
        if run.len() >= ID_DIGITS {
            pattern.push('0');
        } else {
            pattern.push_str(run);
        }
        run.clear();
    };
    for character in message.chars() {
        if character.is_ascii_digit() {
            run.push(character);
        } else {
            flush(&mut run, &mut pattern);
            pattern.push(character);
        }
    }
    flush(&mut run, &mut pattern);
    pattern
}

fn without_paths(message: &str) -> String {
    let words = message.split(' ');
    let kept = words.map(|word| if word.contains('.') { "." } else { word });
    digit_pattern(&kept.collect::<Vec<_>>().join(" "))
}

/// Whether a script had to do with an entry, as with no failed asset.
fn names_script(entry: &Value) -> bool {
    entry["where"].is_string()
        || script_lines(entry["message"].as_str().unwrap_or_default())
            .next()
            .is_some()
}

/// Studio's MessageType names and a wall-clock stamp repeat on every line;
/// the level word is what a reader filters on and `time` already orders them.
pub(crate) fn compact_console_entries(result: &mut Value) {
    if crate::app::output::global_json_output() {
        return;
    }
    if let Some(map) = result.as_object_mut() {
        map.remove("epoch");
    }
    let Some(entries) = result.get_mut("entries").and_then(Value::as_array_mut) else {
        return;
    };
    for entry in entries {
        let level = console_level(entry).to_string();
        if let Some(map) = entry.as_object_mut() {
            map.remove("unix");
            map.insert("type".to_string(), Value::String(level));
        }
    }
}

pub(super) fn console_level(entry: &Value) -> &str {
    short_console_level(console_entry_level(entry))
}

/// Studio's MessageType names shortened to the level words `rbx l` prints.
fn short_console_level(raw: &str) -> &str {
    match raw {
        "MessageOutput" => "print",
        "MessageInfo" => "info",
        "MessageWarning" => "warn",
        "MessageError" => "error",
        other => other,
    }
}

fn console_daemon_parameters(
    args: &PluginConsoleOutputArgs,
    since_seq: u64,
    clear: bool,
    from_oldest: bool,
) -> Value {
    json!({
        "limit": args.limit,
        "sinceSeq": since_seq,
        "fromOldest": from_oldest,
        "clear": clear,
        "client": args.client,
        "server": args.server,
        "all": args.all,
        "player": args.player,
        "grep": args.grep,
        "fixed": args.fixed,
        "level": args.level,
        "bridgeWaitSeconds": args.bridge.wait_seconds,
        "bridgePorts": args.bridge.ports,
    })
}

pub(crate) fn get_console_output_result(
    args: &PluginConsoleOutputArgs,
    bridge: &BridgeServer,
) -> Result<Value> {
    if args.all {
        return get_all_console_outputs(args, bridge);
    }
    let target = if args.server {
        BridgeTarget::Server
    } else {
        BridgeTarget::main_or_client(args.client || args.player.is_some())
    };
    fetch_single_console(args, bridge, target, args.player.as_deref())
}

fn fetch_single_console(
    args: &PluginConsoleOutputArgs,
    bridge: &BridgeServer,
    target: BridgeTarget,
    player: Option<&str>,
) -> Result<Value> {
    if let Some(player) = player {
        wait_for_player_bridge(bridge, player, args.bridge.wait_seconds)?;
    }
    // A filter reads the whole retained buffer and applies the limit to the
    // matches; otherwise the limit would be spent on lines the filter drops.
    let filtering = args.grep.is_some() || !args.level.is_empty();
    let result = bridge.call_for_selector(
        "getConsoleOutput",
        json!({
            "limit": if filtering { CONSOLE_FILTER_SCAN_LIMIT } else { args.limit },
            "sinceSeq": args.since_seq,
            "fromOldest": args.from_oldest,
            "clear": args.clear,
        }),
        target,
        player,
    )?;
    ensure_plugin_api_ok(&result)?;
    let mut result = filtered_console_result(args, result)?;
    let asks = |wanted: &str| args.level.iter().any(|level| level == wanted);
    if let Some(entries) = result["entries"].as_array_mut()
        && (asks(STALLS) || asks(STUCK))
    {
        let awaited = |entry: &Value| awaited_child(entry["message"].as_str()?);
        let awaited = entries.iter().filter_map(awaited).collect::<Vec<_>>();
        let reasons = explain_all_missing(bridge, target, player, &awaited, STALL_SECONDS, true);
        let mut reasons = reasons.into_iter();
        entries.retain_mut(|entry| still_waits(entry, asks(STUCK), |_, _| reasons.next()?));
        result["count"] = json!(entries.len());
    }
    Ok(result)
}

/// Whether an entry is no warning about a wait for a child, or one for a child
/// that `explain` finds missing still, with `stuck` only where none can come.
/// The entry then tells why.
fn still_waits(
    entry: &mut Value,
    stuck: bool,
    explain: impl FnOnce(&str, &str) -> Option<(String, bool)>,
) -> bool {
    let message = entry["message"].as_str().unwrap_or_default();
    let Some((parent, name)) = awaited_child(message) else {
        return true;
    };
    let Some((reason, lasting)) = explain(&parent, &name) else {
        return false;
    };
    entry["message"] = json!(format!("{message}; {reason}"));
    lasting || !stuck
}

fn get_all_console_outputs(args: &PluginConsoleOutputArgs, bridge: &BridgeServer) -> Result<Value> {
    let console_of_client = |client: PlayRuntime| {
        let selector = client.number.to_string();
        let console = fetch_single_console(args, bridge, BridgeTarget::Client, Some(&selector));
        let mut entry = console.unwrap_or_else(|error| json!({ "error": format!("{error:#}") }));
        entry["player"] = json!(client.number);
        entry
    };
    let owner = request_edit_runtime();
    let find_clients = || bridge.play_runtimes(BridgeTarget::Client, owner.as_deref());
    let (server, clients) = std::thread::scope(|scope| {
        let ask = |client| scope.spawn(for_request(move || console_of_client(client)));
        let mut asked = find_clients().into_iter().map(ask).collect::<Vec<_>>();
        let server = fetch_single_console(args, bridge, BridgeTarget::Server, None)?;
        // A test that was still starting has its players only now.
        if asked.is_empty() {
            asked = find_clients().into_iter().map(ask).collect();
        }
        let clients = (asked.into_iter())
            .map(|client| client.join().expect("a console read does not panic"))
            .collect::<Vec<_>>();
        anyhow::Ok((server, clients))
    })?;
    let mut consoles = json!({
        "ok": true,
        "server": server,
        "clients": clients,
    });
    if args.untold
        && let Some(window) = &owner
    {
        let earlier = play_news::split_told(window, &mut consoles, |id| bridge.is_connected(id));
        if !earlier.is_empty() {
            consoles["earlier"] = json!(earlier);
        }
    }
    Ok(consoles)
}

const CONSOLE_FILTER_SCAN_LIMIT: usize = 1000;
/// The level that a failed start adds to `error`: the warnings about waits for
/// a child that is missing still.
pub(super) const STALLS: &str = "stalls";
/// The one any other start adds: of those the waits that can never end.
pub(super) const STUCK: &str = "stuck";
/// How long a script has waited when Studio warns about it.
const STALL_SECONDS: f64 = 5.0;

fn update_console_follow_epoch(
    result: &Value,
    epoch: &mut Option<String>,
    since_seq: &mut u64,
    from_oldest: &mut bool,
) -> bool {
    let next_epoch = result.get("epoch").and_then(Value::as_str);
    let changed = epoch.is_some() && epoch.as_deref() != next_epoch;
    if changed {
        *since_seq = 0;
        *from_oldest = true;
    }
    if changed || epoch.is_none() {
        *epoch = next_epoch.map(str::to_string);
    }
    changed
}

fn follow_console_via_daemon(args: &PluginConsoleOutputArgs) -> Result<()> {
    let mut since_seq = args.since_seq;
    let mut from_oldest = false;
    let mut connected = false;
    let mut epoch = None;
    loop {
        let parameters = console_daemon_parameters(
            args,
            since_seq,
            args.clear && !connected,
            args.from_oldest || from_oldest,
        );
        let result = match try_daemon_control_request(op::CONSOLE, parameters) {
            Ok(Some(result)) => result,
            Ok(None) if connected => {
                thread::sleep(console_follow_interval(args));
                continue;
            }
            Ok(None) => bail!("Renium daemon did not accept the command"),
            Err(error) if connected && may_pass(&error) => {
                thread::sleep(console_follow_interval(args));
                continue;
            }
            Err(error) => return Err(error),
        };
        connected = true;
        handle_console_follow_result(args, &result, &mut epoch, &mut since_seq, &mut from_oldest)?;
    }
}

fn console_follow_interval(args: &PluginConsoleOutputArgs) -> Duration {
    Duration::from_millis(args.interval_ms.clamp(25, 10_000))
}

fn handle_console_follow_result(
    args: &PluginConsoleOutputArgs,
    result: &Value,
    epoch: &mut Option<String>,
    since_seq: &mut u64,
    from_oldest: &mut bool,
) -> Result<()> {
    if update_console_follow_epoch(result, epoch, since_seq, from_oldest) {
        return Ok(());
    }
    print_followed_console_entries(args, result)?;
    *from_oldest = false;
    *since_seq = result
        .get("nextSeq")
        .and_then(Value::as_u64)
        .unwrap_or(*since_seq);
    if result.get("hasMore").and_then(Value::as_bool) != Some(true) {
        thread::sleep(console_follow_interval(args));
    }
    Ok(())
}

/// Whether Studio may answer the same question again after this.
fn may_pass(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<DaemonFailure>()
        .is_some_and(|failure| {
            matches!(&*failure.code, "busy" | "bridge_off" | "timeout")
                || BridgeServer::is_transport_error_text(&failure.message)
        })
}

fn filtered_console_result(args: &PluginConsoleOutputArgs, mut result: Value) -> Result<Value> {
    let matcher = ConsoleMatcher::new(args)?;
    let Some(entries) = result.get_mut("entries").and_then(Value::as_array_mut) else {
        return Ok(result);
    };
    let scanned = entries.len();
    entries.retain(|entry| matcher.matches(entry));
    let matched = entries.len();
    let left_out = matched.saturating_sub(args.limit);
    let mut excess = left_out;
    if !args.level.is_empty() {
        entries.retain(|entry| {
            let kept = excess == 0 || names_script(entry);
            excess -= usize::from(!kept);
            kept
        });
    }
    entries.drain(..excess);
    let folded = fold_repeated_entries(entries);
    let count = entries.len();
    if let Some(object) = result.as_object_mut() {
        object.insert("count".to_string(), json!(count));
        if matcher.active() {
            object.insert("scanned".to_string(), json!(scanned));
            object.insert("matched".to_string(), json!(matched));
        }
        if folded > 0 {
            object.insert("folded".to_string(), json!(folded));
        }
        if left_out > 0 {
            object.insert("leftOut".to_string(), json!(left_out));
        }
    }
    Ok(result)
}

/// The console a Play start returns: consecutive repeats collapse into
/// `repeat`, and the sequence numbers go; `time` keeps the order.
pub(crate) fn fold_play_console(entries: &mut Vec<Value>) {
    for map in entries.iter_mut().filter_map(Value::as_object_mut) {
        map.remove("seq");
        map.remove("unix");
    }
    fold_repeated_entries(entries);
}

/// Consecutive identical messages collapse into one entry with `repeat`.
fn fold_repeated_entries(entries: &mut Vec<Value>) -> usize {
    let mut folded = Vec::with_capacity(entries.len());
    let mut removed = 0;
    for entry in entries.drain(..) {
        let same = folded.last().is_some_and(|previous: &Value| {
            ["message", "type", "where"]
                .iter()
                .all(|part| previous.get(part) == entry.get(part))
        });
        if same {
            let last = folded.last_mut().unwrap();
            let repeat = last.get("repeat").and_then(Value::as_u64).unwrap_or(1) + 1;
            last["repeat"] = json!(repeat);
            if let Some(seq) = entry.get("seq").cloned() {
                last["seq"] = seq;
            }
            removed += 1;
        } else {
            folded.push(entry);
        }
    }
    *entries = folded;
    removed
}

struct ConsoleMatcher {
    levels: Vec<String>,
    pattern: Option<regex::Regex>,
}

impl ConsoleMatcher {
    fn new(args: &PluginConsoleOutputArgs) -> Result<Self> {
        let pattern = match args.grep.as_deref() {
            None => None,
            Some(text) if args.fixed => Some(
                regex::RegexBuilder::new(&regex::escape(text))
                    .case_insensitive(true)
                    .build()?,
            ),
            Some(text) => Some(
                regex::RegexBuilder::new(text)
                    .case_insensitive(true)
                    .build()
                    .with_context(|| {
                        format!("--grep takes a regex; pass -F for the plain text '{text}'")
                    })?,
            ),
        };
        Ok(Self {
            levels: args.level.clone(),
            pattern,
        })
    }

    fn active(&self) -> bool {
        !self.levels.is_empty() || self.pattern.is_some()
    }

    fn matches(&self, entry: &Value) -> bool {
        let entry_level = entry
            .get("type")
            .or_else(|| entry.get("level"))
            .and_then(Value::as_str)
            .unwrap_or("output");
        let shows = |level: &String| {
            // `output` is the level word the help lists for ordinary prints.
            let wanted = if level.eq_ignore_ascii_case("output") {
                "print"
            } else if level == STALLS || level == STUCK {
                return is_infinite_yield(entry);
            } else if level.eq_ignore_ascii_case("warning") {
                "warn"
            } else {
                level.as_str()
            };
            entry_level.eq_ignore_ascii_case(wanted)
                || short_console_level(entry_level).eq_ignore_ascii_case(wanted)
        };
        if !self.levels.is_empty() && !self.levels.iter().any(shows) {
            return false;
        }
        if let Some(pattern) = &self.pattern {
            let message = entry
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !pattern.is_match(message) {
                return false;
            }
        }
        true
    }
}

fn print_followed_console_entries(args: &PluginConsoleOutputArgs, result: &Value) -> Result<()> {
    if result.get("truncated").and_then(Value::as_bool) == Some(true) {
        eprintln!(
            "[renium] console history was truncated; continuing from the oldest retained line"
        );
    }
    let matcher = ConsoleMatcher::new(args)?;
    if let Some(entries) = result.get("entries").and_then(Value::as_array) {
        for entry in entries.iter().filter(|entry| matcher.matches(entry)) {
            println!("{}", console_entry_line(entry));
        }
    }
    io::stdout().flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    fn asked(args: &[&str]) -> PluginConsoleOutputArgs {
        PluginConsoleOutputArgs::parse_from(["co"].iter().chain(args))
    }

    #[test]
    fn the_consoles_of_a_test_read_as_one_text() {
        let error =
            |message: &str| json!({ "type": "MessageError", "message": message, "unix": 7 });
        let print = json!({ "type": "MessageOutput", "message": "hi" });
        let own = json!({ "ok": true, "count": 1, "hasMore": false, "truncated": true, "entries": [error("no")] });
        let mut all = json!({
            "server": own,
            "clients": [
                own,
                { "player": 2, "entries": [] },
                { "player": 3, "error": "it closed" },
                { "entries": [print] },
            ],
        });
        compact_all_console_result(&mut all);
        let short = json!({ "truncated": true, "entries": [{ "type": "error", "message": "no" }] });
        assert_eq!([&all["server"], &all["clients"][0]], [&short, &short]);
        let text = "server console:\n[error] no\nclient 1 console: the same as the server's\nclient 2 console: empty\nclient 3 console: error: it closed\nclient 4 console:\n[print] hi";
        assert_eq!(format_all_console_text(&all, Rest::Asked), text);

        let failed = |id: u32| error(&format!("No sound rbxassetid://{id}"));
        let many =
            json!({ "server": { "entries": (100_001..=100_010).map(failed).collect::<Value>() } });
        let listed = format_all_console_text(&many, Rest::Listed);
        assert!(listed.contains("100009 and 1 more)\n`rbx co --all --level error -n 1000` lists"));
        for rest in [Rest::Asked, Rest::Gone] {
            let told = format_all_console_text(&many, rest);
            assert!(told.ends_with("100009, 100010)"), "{told}");
        }
        all["server"]["leftOut"] = json!(3);
        for (rest, note) in [
            (
                Rest::Asked,
                "Older lines are left out; a larger -n shows them",
            ),
            (Rest::Gone, "-n 1000` lists them"),
        ] {
            let told = format_all_console_text(&all, rest);
            assert!(told.ends_with(note), "{told}");
        }
    }

    #[test]
    fn a_console_text_begins_with_what_goes_on_from_it() {
        let read = json!({ "ok": true, "entries": [], "folded": 2, "epoch": "a", "nextSeq": 4, "matched": 1 });
        let header = console_text_header(&read, 0);
        assert_eq!(header, json!({ "nextSeq": 4, "matched": 1 }));
        assert_eq!(console_text_header(&read, 3)["epoch"], "a");
    }

    #[test]
    fn a_followed_console_goes_on_after_its_last_line_and_anew_in_another_play() {
        let args = asked(&["-f", "--interval-ms", "1"]);
        let (mut epoch, mut since, mut from_oldest) = (None, 5, false);
        let mut next = |answer: Value| {
            handle_console_follow_result(&args, &answer, &mut epoch, &mut since, &mut from_oldest)
                .unwrap();
            (since, from_oldest)
        };
        let first = json!({ "epoch": "a", "nextSeq": 9, "hasMore": true });
        assert_eq!(next(first), (9, false));
        assert_eq!(next(json!({ "epoch": "a" })), (9, false));
        let other = json!({ "epoch": "b", "nextSeq": 3 });
        assert_eq!(next(other.clone()), (0, true), "its first lines are read");
        assert_eq!(next(other), (3, false));

        for (given, wanted) in [("1", 25), ("300", 300), ("99999", 10_000)] {
            let interval = console_follow_interval(&asked(&["--interval-ms", given]));
            assert_eq!(interval, Duration::from_millis(wanted));
        }
    }

    #[test]
    fn the_console_of_a_start_counts_what_repeats_and_numbers_nothing() {
        let entry = |message: &str, seq: u64| {
            json!({
                "type": "MessageError", "message": message, "where": "Main:3", "seq": seq,
                "unix": 7, "time": seq,
            })
        };
        let mut elsewhere = entry("no", 4);
        elsewhere["where"] = json!("Main:9");
        let mut entries = vec![entry("no", 1), entry("no", 2), entry("no", 3), elsewhere];
        entries.extend([entry("yes", 5), entry("no", 6)]);
        fold_play_console(&mut entries);
        let told = |message: &str, line: &str, time: u64| json!({ "type": "MessageError", "message": message, "where": line, "time": time });
        let mut thrice = told("no", "Main:3", 1);
        thrice["repeat"] = json!(3);
        assert_eq!(
            entries,
            [
                thrice,
                told("no", "Main:9", 4),
                told("yes", "Main:3", 5),
                told("no", "Main:3", 6),
            ]
        );
    }

    #[test]
    fn a_limit_keeps_the_errors_of_scripts_before_others() {
        let entry = |kind: &str, message: &str| json!({ "type": kind, "message": message });
        let mut own = entry("MessageError", "attempt to index nil");
        own["where"] = json!("Script 'Workspace.Main', Line 3");
        let waits = format!("{INFINITE_YIELD}'Workspace:WaitForChild(\"Chest\")'");
        let console = json!({ "entries": [
            own,
            entry("MessageError", "Failed to load sound"),
            entry("MessageError", "Failed to load mesh"),
            entry("MessageWarning", &waits),
            entry("MessageWarning", "slow"),
            entry("MessageOutput", "a.b"),
            entry("MessageOutput", "a.b"),
            entry("MessageOutput", "aXb"),
        ] });
        let read = |args: &[&str], level: Option<&str>| {
            let mut args = asked(args);
            args.level.extend(level.map(str::to_string));
            let read = filtered_console_result(&args, console.clone()).unwrap();
            let entries = read["entries"].as_array().unwrap().iter();
            let messages = entries.map(|entry| entry["message"].as_str().unwrap().to_string());
            (messages.collect::<Vec<_>>(), read)
        };
        let (shown, told) = read(&["--level", "error", "-n", "2"], None);
        assert_eq!(shown, ["attempt to index nil", "Failed to load mesh"]);
        assert_eq!(
            [&told["scanned"], &told["matched"], &told["leftOut"]],
            [8, 3, 1]
        );
        assert_eq!(read(&["--level", "warning"], None).0, [&waits, "slow"]);
        assert_eq!(read(&["--level", "error"], Some(STALLS)).0.len(), 4);
        let (shown, told) = read(&["--level", "output", "-F", "--grep", "A.B"], None);
        assert_eq!((shown, &told["folded"]), (vec!["a.b".into()], &json!(1)));
        assert_eq!(told["count"], 1);
        assert_eq!(read(&["--grep", "^a.b$"], None).0, ["a.b", "aXb"]);
        let (shown, told) = read(&["-n", "1"], None);
        assert_eq!(shown, ["aXb"]);
        assert!(told["scanned"].is_null() && told["leftOut"] == 7);
    }

    #[test]
    fn all_consoles_are_read_at_once_and_one_that_fails_says_so() {
        use crate::studio::automation::play_state_tests::data_model;
        use crate::studio::bridge::routing_tests::{edit_info, fixture, play_info};
        use crate::studio::bridge::{BRIDGE_ROLE_PLAY_CLIENT, BRIDGE_ROLE_PLAY_SERVER};
        let bridge = fixture();
        data_model(
            &bridge,
            edit_info("edit", 20),
            |_: &Value| json!({ "ok": true }),
        );
        for (runtime, player) in [("server", ""), ("bob", "Bob"), ("ann", "Ann")] {
            let role = match player {
                "" => BRIDGE_ROLE_PLAY_SERVER,
                _ => BRIDGE_ROLE_PLAY_CLIENT,
            };
            let info = play_info(runtime, "edit", role, player, 20);
            data_model(&bridge, info, move |asked: &Value| match runtime {
                "bob" => json!({ "ok": false, "error": "it is leaving" }),
                _ => json!({ "ok": true, "entries": [{
                    "type": "MessageOutput",
                    "message": format!("{runtime} {} {}", asked["limit"], asked["sinceSeq"]),
                }] }),
            });
        }
        let args = asked(&["--all", "-n", "7", "--since-seq", "2"]);
        let all = get_console_output_result(&args, &bridge).unwrap();
        let said = |side: &Value| side["entries"][0]["message"].clone();
        assert_eq!(said(&all["server"]), "server 7 2");
        let clients = all["clients"].as_array().unwrap();
        assert_eq!(clients.len(), 2);
        let of = |player: u64| clients.iter().find(|client| client["player"] == player);
        assert_eq!(said(of(1).unwrap()), "ann 7 2");
        assert_eq!(
            of(2).unwrap(),
            &json!({ "player": 2, "error": "it is leaving" })
        );
        let one = get_console_output_result(&asked(&["-p", "1"]), &bridge).unwrap();
        assert_eq!(said(&one), "ann 50 0");
        let filtered = get_console_output_result(&asked(&["--server", "--grep", "s"]), &bridge);
        assert_eq!(
            said(&filtered.unwrap()),
            "server 1000 0",
            "-n counts the matches"
        );
    }

    #[test]
    fn a_start_tells_the_waits_whose_child_is_missing_still() {
        let warning = "Infinite yield possible on 'Workspace:WaitForChild(\"Chest\")'";
        let missing = |lasting| Some(("Workspace has Shop, no Chest".to_string(), lasting));
        for (message, stuck, found, kept) in [
            (warning, true, missing(true), true),
            (warning, true, missing(false), false),
            (warning, false, missing(false), true),
            (warning, false, None, false),
            ("attempt to index nil", true, None, true),
        ] {
            let mut entry = json!({ "message": message });
            let told = still_waits(&mut entry, stuck, |parent, name| {
                assert_eq!((parent, name), ("Workspace", "Chest"));
                found
            });
            assert_eq!(told, kept, "{message}");
            let tells = entry["message"].as_str().unwrap().ends_with("no Chest");
            assert!(!kept || tells == (message == warning), "{entry}");
        }
    }

    #[test]
    fn a_followed_console_outlasts_only_what_passes() {
        use crate::studio::bridge::{BUSY, NOT_YET};
        for (message, passes) in [
            (BUSY.to_string(), true),
            (format!("The server of this Play {NOT_YET}"), true),
            (
                "Bridge closed while waiting for getConsoleOutput: the plugin was reloaded".into(),
                true,
            ),
            ("No player matched 3".into(), false),
            ("Multiple Studios match this command".into(), false),
        ] {
            let failure =
                crate::automation::runtime::classify_failure(&anyhow::anyhow!(message.clone()));
            let error = DaemonFailure::from(failure.0).into();
            assert_eq!(may_pass(&error), passes, "{message}");
        }
    }

    #[test]
    fn a_followed_console_ends_with_what_its_first_look_meets_and_waits_later() {
        use crate::studio::bridge::BUSY;
        type Asked = (Vec<Value>, Vec<Value>);
        static DAEMON: std::sync::Mutex<Asked> = std::sync::Mutex::new((Vec::new(), Vec::new()));
        let follow = |answers: &[Value]| {
            let answers = answers.iter().rev().cloned().collect();
            *DAEMON.lock().unwrap() = (answers, Vec::new());
            crate::daemon::TEST_DAEMON.set(Some(|_, parameters| {
                let (answers, asked) = &mut *DAEMON.lock().unwrap();
                asked.push(json!([parameters["sinceSeq"], parameters["clear"]]));
                let none = json!({ "daemonRefuses": "It was asked once more" });
                answers.pop().unwrap_or(none)
            }));
            let args = asked(&["-f", "--clear", "--interval-ms", "25"]);
            let error = follow_console_via_daemon(&args).unwrap_err();
            crate::daemon::TEST_DAEMON.set(None);
            (format!("{error:#}"), DAEMON.lock().unwrap().1.clone())
        };
        let busy = json!({ "daemonRefuses": BUSY });
        let (error, asked) = follow(std::slice::from_ref(&busy));
        assert!(error.contains(BUSY), "{error}");
        assert_eq!(asked, [json!([0, true])]);
        let (error, _) = follow(&[Value::Null]);
        assert!(error.contains("did not accept"), "{error}");
        let first = json!({ "epoch": "a", "nextSeq": 9, "hasMore": true });
        let gone = json!({ "daemonRefuses": "No player matched 3" });
        let (error, asked) = follow(&[first, Value::Null, busy, gone]);
        assert!(error.contains("No player matched 3"), "{error}");
        let [first, later] = [json!([0, true]), json!([9, false])];
        assert_eq!(asked, [first, later.clone(), later.clone(), later]);
    }

    #[test]
    fn similar_messages_become_one_line_that_names_what_differs() {
        let failed = |id: usize| json!({ "type": "MessageError", "message": format!("Failed to load sound rbxassetid://{id}: no permission") });
        let lines = |ids: &[usize]| {
            let entries = ids.iter().copied().map(failed).collect::<Vec<_>>();
            let lines = play_console_lines(&entries, 3);
            (lines.text.join("\n"), lines.cut)
        };
        let first = "[error] Failed to load sound rbxassetid://100001: no permission";
        for (ids, similar, cut) in [
            (
                &[100_001, 100_002, 100_001, 100_003, 100_002][..],
                " (x2) (+3 similar: 100002, 100003)",
                false,
            ),
            (
                &[100_001, 100_002, 100_003, 100_004, 100_005, 100_006],
                " (+5 similar: 100002, 100003, 100004 and 2 more)",
                true,
            ),
        ] {
            assert_eq!(lines(ids), (format!("{first}{similar}"), cut));
        }
        let moved = ["Workspace.A.Mesh", "Workspace.B.Mesh"].map(|path| {
            json!({ "type": "MessageError", "message": format!("Failed to fetch {path}. (0)") })
        });
        assert_eq!(
            play_console_lines(&moved, 3).text,
            ["[error] Failed to fetch Workspace.A.Mesh. (0) (+1 similar: Workspace.B.Mesh)"]
        );
        assert_eq!(digit_pattern("Asset 1234567 of 12"), "Asset 0 of 12");
        assert_eq!(digit_pattern("Asset 1234567"), "Asset 0");
        let waves = [12, 13]
            .map(|wave| json!({ "type": "MessageOutput", "message": format!("Wave {wave}") }));
        assert_eq!(
            play_console_lines(&waves, 3).text,
            ["[print] Wave 12", "[print] Wave 13"]
        );
        let unpublished = [json!({ "type": "MessageError", "message": NO_STORES })];
        let line = play_console_lines(&unpublished, 3).text.concat();
        assert!(line.contains("--saves copy"), "{line}");
        let chat = [json!({
            "type": "MessageError",
            "message": format!("Players.Player1.PlayerScripts.ChatScript:116: {CHAT_START}"),
            "where": "Script 'Players.Player1.PlayerScripts.ChatScript', Line 104",
        })];
        let line = play_console_lines(&chat, 3).text.concat();
        assert!(line.starts_with(&format!("[error] {CHAT_START}")) && !line.contains("Line"));
        let own = json!({ "type": "MessageError", "message": "Main:3: no" });
        let mut errors = json!({
            "server": { "entries": [] },
            "clients": [{ "player": 1, "entries": chat }, { "player": 2, "entries": [chat[0], own] }],
        });
        drop_chat_start(&mut errors);
        assert_eq!(
            errors["clients"],
            json!([{ "player": 1, "entries": [] }, { "player": 2, "entries": [own] }])
        );
        let own = [("PlayerList", 5), ("TopBar", 48), ("TopBar", 48)].map(|(name, line)| {
            json!({
                "type": "MessageError",
                "message": format!("[Roblox][CoreGui.{name}] Requested module failed"),
                "where": format!("Script 'CoreGui.{name}', Line {line}"),
            })
        });
        assert_eq!(
            play_console_lines(&own, 3).text,
            [
                "[error] [Roblox][CoreGui.PlayerList] Requested module failed (+2 more in Roblox's own scripts)\n  Script 'CoreGui.PlayerList', Line 5"
            ]
        );
    }
}
