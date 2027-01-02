use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow, bail, ensure};
use full_moon::ast;
use serde_json::{Map, Value, json};

use crate::app::output::{
    ReportedFailure, ensure_luau_api_ok, ensure_plugin_api_ok, log_global, print_json_output,
    print_json_result, print_tables,
};
use crate::app::timing::current_millis;
use crate::automation::reconcile::{BASELINE_IDLE, SHOWN_CONFLICTS, conflict_line};
use crate::automation::turn::for_this_command;
use crate::automation::{commands::daemon_result, op, presence};
use crate::bytecode::{explorer::UI_PROPERTIES, stored_ui_command, tree_text::live_ui_text};
use crate::cli::{
    BridgeConnectionArgs, CameraArgs, Chunk, EditorReviewDecisionArgs, ExecuteLuauArgs, GotoArgs,
    ListClientsArgs, LiveStartArgs, PackageActionArgs, PressArgs, RecordEndArgs, RecordStartArgs,
    SavesMode, ScreenReadArgs, ShotArgs, StartStopPlayArgs, StudioChangeStateArgs, TypeArgs,
    UiArgs, WaitUntilArgs,
};
use crate::daemon::{can_ask_daemon, daemon_control_request, shortage, try_daemon_control_request};
use crate::editor::sync::keeps_out_of_undo;
use crate::snapshot::import::parse_services;
use crate::studio::bridge::{
    BRIDGE_ROLE_EDIT, BRIDGE_ROLE_PLAY_CLIENT, BRIDGE_ROLE_PLAY_SERVER, BridgeServer, BridgeTarget,
    OLDER_PLUGIN, RuntimeGateGuard, TestClock, for_request, is_response_timeout,
    request_edit_runtime,
};
use crate::studio::fps;
use crate::studio::input as input_inject;
use crate::system::captures;
use crate::system::cores;
use crate::system::picture_diff::{Comparison, LOOKS_AGAIN, Picture, still_view};

#[cfg(test)]
mod command_tests;
mod console;
pub(crate) use console::is_of_roblox;
pub(crate) mod device;
mod frames;
mod gui_capture;
mod heap;
mod input;
mod likeness;
mod looks;
mod microprofiler;
pub(crate) mod monitor;
mod movers;
pub(crate) mod network;
mod own_lines;
mod own_tools;
mod own_windows;
pub(crate) mod play_edits;
pub(crate) mod play_names;
pub(crate) mod play_news;
pub(crate) mod plugins;
pub(crate) mod property_access;
mod pushed;
pub(crate) mod recording;
#[cfg(target_os = "macos")]
mod recording_apple;
mod recording_audio;
mod recording_event;
mod recording_jerks;
mod recording_jumps;
#[cfg(windows)]
mod recording_media;
mod recording_notes;
#[cfg(not(target_os = "macos"))]
mod recording_nvidia;
mod recording_picture;
pub(crate) mod recording_review;
pub(crate) mod render_quality;
pub(crate) mod result_text;
pub(crate) mod roblox_tools;
mod samples;
pub(crate) mod saves;
pub(crate) mod sessions;
mod shape;
mod start_memory;
pub(crate) mod studio_login;
pub(crate) mod test_processes;
pub(crate) mod trial;
mod visits;
mod wait_parts;
mod watched_value;
mod weak;
#[cfg(test)]
mod window_tests;

pub(crate) use console::{
    console_entry_line, get_console_output_command, get_console_output_result,
};
pub(crate) use input::input_result;
pub(crate) use microprofiler::named_scope;
pub(crate) use movers::attach_script_notes;
use network::Every;
pub(crate) use own_lines::nil_at;
pub(crate) use pushed::PushedScripts;
pub(crate) use recording::{end as record_end_result, start as record_start_result};
pub(crate) use recording_review::command as record_review_command;
use start_memory::LastStart;
pub(crate) use start_memory::{
    DEFAULT_UNTIL_SECONDS, START_CONDITION_FILE, one_line, start_condition,
};
use trial::Trial;
pub(crate) use wait_parts::{WAITS, condition_client, screen_condition};

fn console_entry_level(entry: &Value) -> &str {
    entry
        .get("type")
        .or_else(|| entry.get("level"))
        .and_then(Value::as_str)
        .unwrap_or("output")
}

pub(crate) fn take_inline_luau(args: &mut ExecuteLuauArgs) -> Result<()> {
    if args.code.is_none() {
        args.code = args.inline_code.take();
    }
    if args.runner.collect.is_some() && (args.code.is_some() || args.file.is_some()) {
        bail!("--collect reads a detached runner and takes no code");
    }
    if args.code.as_deref() == Some("-") || args.file.as_deref() == Some(Path::new("-")) {
        let code = crate::app::context::read_stdin_to_string()?;
        crate::app::answers::reads(&code);
        args.code = Some(code.trim_start_matches('\u{feff}').to_string());
        args.file = None;
    }
    anyhow::ensure!(
        args.code.is_some()
            || args.file.is_some()
            || args.runner.collect.is_some()
            || args.read_output.is_some(),
        "Add the code, as in `rbx l 'return 1'`; -f FILE reads it from a file and - from stdin"
    );
    if let Some(code) = &mut args.code
        && validate_luau_syntax(code).is_err()
    {
        let returned = format!("return {code}");
        if validate_luau_syntax(&returned).is_ok() {
            *code = returned;
        }
    }
    Ok(())
}

pub(crate) fn check_luau(mut args: ExecuteLuauArgs) -> Result<()> {
    take_inline_luau(&mut args)?;
    if let Some(code) = &args.code {
        validate_luau_syntax(code)?;
    }
    args.arg
        .iter()
        .try_for_each(|value| luau_argument(value).map(drop))
}

pub(crate) fn execute_luau_command(mut args: ExecuteLuauArgs) -> Result<()> {
    if let Some(path) = args.read_output {
        let file = fs::canonicalize(&path).with_context(|| {
            format!(
                "Cached result {} is unavailable. Rerun `rbx l`",
                path.display()
            )
        })?;
        let cache = luau_cache().and_then(|path| fs::canonicalize(path).ok());
        anyhow::ensure!(
            cache.is_some()
                && file.parent() == cache.as_deref()
                && file
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|n| n.starts_with("luau-output-") && n.ends_with(".txt")),
            "Use `rbx l --read-output FILE` with a cached result from this project"
        );
        let text = fs::read_to_string(&file)?;
        let filtered = args.grep.as_deref().map(|term| {
            text.lines()
                .filter(|l| l.contains(term))
                .collect::<Vec<_>>()
                .join("\n")
        });
        let mut chars = filtered
            .as_deref()
            .unwrap_or(&text)
            .chars()
            .skip(args.offset);
        let page = chars.by_ref().take(12000).collect::<String>();
        return print_json_output(
            &json!({"text":page,"nextOffset":chars.next().map(|_|args.offset.saturating_add(12000))}),
            false,
        );
    }
    take_inline_luau(&mut args)?;
    // Read before any Studio is waited for, so a missing file is said at once.
    let file = args.file.as_deref().map(read_luau_file).transpose()?;
    let timeout = args.timeout.unwrap_or_else(|| {
        let code = args.code.as_deref().or(file.as_deref());
        default_luau_run_timeout(code.unwrap_or(""))
    });
    let mut parameters = luau_command_parameters(&args, timeout);
    parameters[presence::OPENS_STUDIO] = json!(true);
    let compact = crate::app::output::compact_text_output();
    let text = args.runner.detach.is_none() && args.runner.collect.is_none() && compact;
    let watched = args.watched.as_deref();
    let watched = watched
        .map(|value| watched_value::Watched::before(value, &args))
        .transpose()?;
    let ran = daemon_result(op::LUAU, None, parameters, false, Some(&args.bridge));
    let watched = watched.map(|value| value.after());
    let mut result = match ran {
        Err(error) if text => {
            let error = format!("{error:#}");
            let server = watched.iter().flatten().map(watched_value::line);
            let server = server.collect::<Vec<_>>();
            let shown = shown_luau_text(&error, &server, save_luau_overflow);
            let ends = shown.lines().count() > 1 && crate::app::output::ends_in_a_script();
            crate::app::output::write_stderr(format_args!("error: {shown}"));
            // A child a script removed, or one not replicated, is still saved.
            if let Some(holds) = crate::bytecode::saved_children_line(&error) {
                crate::app::output::write_stderr(format_args!("{holds}"));
            }
            // A script often keeps the last line alone.
            if ends && let Some(first) = error.lines().next() {
                crate::app::output::write_stderr(format_args!("error: {first}"));
            }
            return Err(ReportedFailure.into());
        }
        result => result?,
    };
    if compact
        && args.edit
        && args.code.as_ref().is_some_and(|code| code.len() >= 8192)
        && result.get("hint").is_none()
    {
        result["hint"] = json!(
            "Edited scripts? Use `rbx test --push FILE... --until EXPR` or `rbx ps FILE...` to send just those files. For reusable code use `l --edit -f FILE`."
        );
    }
    if let Some(watched) = watched {
        result["server"] = watched?;
    }
    if args.timeout.is_none()
        && timeout > DEFAULT_LUAU_TIMEOUT_SECONDS
        && let Some(map) = result.as_object_mut()
    {
        map.insert("timeoutSeconds".to_string(), json!(timeout));
    }
    if let Some(map) = result.as_object_mut() {
        if map.get("background") == Some(&Value::Bool(false)) {
            map.remove("background");
        }
        if map.get("ok") == Some(&Value::Bool(true)) {
            map.remove("path");
            map.remove("runner");
            if args.edit || args.server || args.client {
                map.remove("context");
            }
        }
        for key in ["output", "results"] {
            if map
                .get(key)
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
            {
                map.remove(key);
            }
        }
    }
    if text {
        for note in luau_notes(&result) {
            crate::app::output::write_stderr(format_args!("{note}"));
        }
        let server = result.get("server").map(watched_value::line);
        let (printed, body) = match &args.out {
            Some(_) => luau_file(&result),
            None => (Vec::new(), luau_body(&result)),
        };
        return print_luau_text(&printed, &body, server.as_slice(), args.out.as_deref());
    }
    if let Some(out) = args.out.as_deref().filter(|_| !compact) {
        let kept = match args.runner.collect {
            Some(_) => result.clone(),
            None => exact_values(
                result
                    .as_object_mut()
                    .and_then(|told| told.remove("results")),
            ),
        };
        write_luau_file(out, &kept.to_string())?;
        result["written"] = json!(out);
    }
    if compact && args.runner.collect.is_some() {
        let short = result_text::compact_value(&result);
        // A runner's state is the caller's own data, often a long log: one
        // that passes the limit prints as lines, so the cut falls between two.
        if args.out.is_some() || short.to_string().chars().count() > LUAU_TEXT_LIMIT {
            return print_luau_text(&[], &collected_text(&result), &[], args.out.as_deref());
        }
        return print_json_output(&short, false);
    }
    print_json_output(&result, false)
}

/// The daemon request of `rbx l` and `rbx lc`. `keepAliveSeconds` marks the run as
/// the user's own, which no chunk Renium composes itself carries.
fn luau_command_parameters(args: &ExecuteLuauArgs, timeout: f64) -> Value {
    json!({
        "code": args.code,
        "file": args.file.clone().map(absolute_from_cwd),
        "client": args.client,
        "player": args.player,
        "server": args.server,
        "edit": args.edit,
        "timeout": timeout,
        "args": args.arg,
        "times": args.at_once.times,
        "detach": args.runner.detach,
        "collect": args.runner.collect,
        "stop": args.runner.stop,
        "lifetime": args.runner.lifetime,
        "keepAliveSeconds": LUAU_KEEP_ALIVE_SECONDS,
        "bridgeWaitSeconds": args.bridge.wait_seconds,
        "bridgePorts": args.bridge.ports,
    })
}

/// What `--out FILE` writes: a returned string as it is and any other value as
/// one line of JSON, however long it is, for a program to read. The lines the
/// code printed come beside it, unless it returned nothing.
fn luau_file(result: &Value) -> (Vec<String>, String) {
    let values = result["results"].as_array().map_or(&[][..], Vec::as_slice);
    if values.is_empty() {
        return (Vec::new(), luau_body(result));
    }
    let printed = result["output"].as_array().into_iter().flatten();
    let values = values.iter().map(|value| match value {
        Value::String(text) => text.clone(),
        value => result_text::value_text(value, false),
    });
    (
        printed.map(console::console_entry_line).collect(),
        values.collect::<Vec<_>>().join("\n"),
    )
}

/// The one value a run returned, or the list of several.
fn exact_values(results: Option<Value>) -> Value {
    match results {
        Some(Value::Array(mut values)) if values.len() == 1 => values.remove(0),
        results => results.unwrap_or_default(),
    }
}

/// What a plain `rbx l` or `rbx lc` run prints in text mode: the lines the code printed as `[level] message`, then each
/// returned value (`result_text::value_text`), or `ok` when it returned
/// nothing. Where the run landed and how it persists stay in json mode.
fn luau_body(result: &Value) -> String {
    let mut lines = result
        .get("output")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(console::console_entry_line)
        .collect::<Vec<_>>();
    let values = result
        .get("results")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let alone = values.len() == 1;
    lines.extend(
        values
            .iter()
            .map(|value| result_text::value_text(value, alone)),
    );
    if values.is_empty() {
        lines.push("ok".to_string());
    }
    lines.join("\n")
}

/// What there is to say about a plain run: its `note`, whatever else the result
/// carries for the reader to act on (`syncReview`, `listeners`) as one more
/// `note:` line, and the daemon's advice on spending fewer tokens as a `hint:`
/// line. They go to stderr before the result, whose last line stays the last.
fn luau_notes(result: &Value) -> Vec<String> {
    let notes = result
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| {
            !matches!(
                key.as_str(),
                "ok" | "context"
                    | "persistence"
                    | "results"
                    | "output"
                    | "timeoutSeconds"
                    | "note"
                    | "hint"
                    | "watchdog"
                    | "server"
            )
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect::<Map<String, Value>>();
    let mut lines = Vec::new();
    if let Some(note) = result["note"].as_str() {
        lines.push(format!("note: {note}"));
    }
    if !notes.is_empty() {
        lines.push(format!("note: {}", Value::Object(notes)));
    }
    if let Some(hint) = result["hint"].as_str() {
        lines.push(format!("hint: {hint}"));
    }
    lines
}

/// A collected runner in lines: its status as one JSON line, what it printed,
/// then `state:` and `results:` with their values in the text form.
fn collected_text(result: &Value) -> String {
    let status = result
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| !matches!(key.as_str(), "state" | "results" | "output"))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect::<Map<String, Value>>();
    let mut lines = vec![Value::Object(status).to_string()];
    lines.extend(
        result
            .get("output")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(console::console_entry_line),
    );
    if let Some(state) = result.get("state") {
        lines.push(format!("state:\n{}", result_text::value_text(state, true)));
    }
    if let Some(values) = result.get("results").and_then(Value::as_array) {
        lines.push("results:".to_string());
        lines.extend(
            values
                .iter()
                .map(|value| result_text::value_text(value, values.len() == 1)),
        );
    }
    lines.join("\n")
}

/// The most characters a Luau run prints in text mode. Results past it are
/// rare (2 of 735 measured agent calls) and cost a reader thousands of
/// tokens each.
const LUAU_TEXT_LIMIT: usize = 12_000;

/// The start and the end of a text past the limit, two thirds and one third of
/// what is shown, cut on line ends when they are near; None for text within
/// the limit.
fn cut_luau_text(text: &str) -> Option<(&str, &str)> {
    let total = text.chars().count();
    if total <= LUAU_TEXT_LIMIT {
        return None;
    }
    let byte_at = |at: usize| text.char_indices().nth(at).map_or(0, |(byte, _)| byte);
    let end = LUAU_TEXT_LIMIT / 3;
    let first = &text[..byte_at(LUAU_TEXT_LIMIT - end)];
    let last = &text[byte_at(total - end)..];
    let first = match first.rfind('\n') {
        Some(line_end) if line_end >= first.len() - first.len() / 4 => &first[..line_end],
        _ => first,
    };
    let last = match last.find('\n') {
        Some(line_end) if line_end <= last.len() / 4 => &last[line_end + 1..],
        _ => last,
    };
    Some((first, last))
}

/// What a run's text prints as: the body, its middle left out past the limit
/// for a line that says how much that is and where `saved` put all of it,
/// then the closing lines.
pub(crate) fn shown_luau_text(
    body: &str,
    trailer: &[String],
    saved: impl FnOnce(&str) -> Option<String>,
) -> String {
    let mut lines = match cut_luau_text(body) {
        None => vec![body.to_string()],
        Some((first, last)) => {
            let from = first.chars().count();
            let left = body[first.len()..body.len() - last.len()].trim_matches('\n');
            let rest = match saved(body) {
                Some(file) => format!(
                    "all of it is in {file}. Read with `rbx l --read-output \"{file}\" --offset {from}`"
                ),
                None => "return less, or write all of it with --out FILE".to_string(),
            };
            vec![
                first.to_string(),
                format!(
                    "... ({} lines, {} characters left out here; {rest})",
                    left.lines().count(),
                    left.chars().count()
                ),
                last.to_string(),
            ]
        }
    };
    lines.extend(trailer.iter().cloned());
    lines.join("\n")
}

fn luau_cache() -> Option<PathBuf> {
    std::env::current_dir()
        .ok()?
        .ancestors()
        .find(|p| {
            p.join(".renium").is_dir()
                || p.join(crate::project::config::PROJECT_FILE_NAME).is_file()
        })
        .map(|p| p.join(".renium/cache"))
}

/// The files of cut results a project keeps; older ones are removed.
const LUAU_OVERFLOW_FILES: usize = 8;
const MODEL_CHUNK_BYTES: usize = 4 * 1024 * 1024;

/// Saves a cut result in the cache of the project the command runs in (the
/// nearest folder up from the current one that holds a project) and names the
/// file as the caller can open it; None outside a project. Each run gets a
/// file of its own, so runs side by side do not point at each other's text.
fn save_luau_overflow(text: &str) -> Option<String> {
    save_long_text(&luau_cache()?, text)
}

#[test]
fn only_the_newest_long_answers_are_kept() {
    let cache = crate::tests::support::temp_dir("long-answers");
    fs::create_dir_all(&cache).unwrap();
    for old in 0..LUAU_OVERFLOW_FILES + 3 {
        fs::write(cache.join(format!("luau-output-{old:03}-1.txt")), "old").unwrap();
    }
    fs::write(cache.join("other.txt"), "mine").unwrap();
    assert!(save_long_text(&cache, "new").is_some());
    let names = fs::read_dir(&cache).unwrap();
    let names = names.map(|entry| entry.unwrap().file_name().into_string().unwrap());
    let (kept, others) = names.partition::<Vec<_>, _>(|name| name.starts_with("luau-output-"));
    assert_eq!(others, ["other.txt"]);
    assert_eq!(kept.len(), LUAU_OVERFLOW_FILES);
    let newest = |name: &String| fs::read_to_string(cache.join(name)).unwrap() == "new\n";
    assert!(kept.iter().any(newest), "{kept:?}");
    assert!(!kept.iter().any(|name| name.contains("-000-")), "{kept:?}");
}

pub(crate) fn save_long_text(cache: &Path, text: &str) -> Option<String> {
    let current = std::env::current_dir().ok()?;
    fs::create_dir_all(cache).ok()?;
    let file = cache.join(format!(
        "luau-output-{}-{}.txt",
        current_millis(),
        std::process::id()
    ));
    fs::write(&file, format!("{text}\n")).ok()?;
    let mut kept = fs::read_dir(cache)
        .ok()?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("luau-output-") && name.ends_with(".txt"))
        })
        .collect::<Vec<_>>();
    kept.sort();
    for old in kept.iter().rev().skip(LUAU_OVERFLOW_FILES) {
        let _ = fs::remove_file(old);
    }
    let shown = file.strip_prefix(&current).unwrap_or(&file);
    Some(shown.to_string_lossy().replace('\\', "/"))
}

/// Writes an instance of a running test as a model file.
pub(crate) fn play_model(parameters: &Value, bridge: &BridgeServer) -> Result<Value> {
    let output = parameters["output"].as_str().context("No file is named")?;
    let target = match parameters["client"] == true {
        true => BridgeTarget::Client,
        false => BridgeTarget::Server,
    };
    let runtime = bridge.runtime_pin_for_selector(target, None)?.runtime_id;
    let (text, _) =
        crate::snapshot::export::fetch_text_chunks(MODEL_CHUNK_BYTES, |start, most| {
            let asked = json!({ "path": parameters["path"], "chunkStart": start, "maxLen": most });
            bridge.call_chunk_for_runtime("packModel", asked, target, &runtime)
        })?;
    let model = base64::decode(&text)?;
    fs::write(output, &model).with_context(|| format!("Failed to write {output}"))?;
    let held = rbx_binary::from_reader(model.as_slice())?;
    Ok(json!({ "ok": true, "output": output, "instances": held.instance_count() - 1 }))
}

pub(crate) fn written_line(body: &str, out: &Path) -> String {
    let lines = match body.lines().count() {
        1 => "1 line".to_owned(),
        lines => format!("{lines} lines"),
    };
    format!(
        "{lines} ({} characters) written to {}",
        body.chars().count(),
        out.display()
    )
}

fn write_luau_file(out: &Path, body: &str) -> Result<()> {
    crate::app::answers::writes(out, body);
    fs::write(out, format!("{body}\n"))
        .with_context(|| format!("Failed to write {}", out.display()))
}

/// Prints a run's text. With `--out FILE` the body goes to the file and one
/// line says so, after what the code `printed`; otherwise a body past the limit
/// is cut and kept whole in the project's cache, so one oversized return does
/// not fill a reader's context.
fn print_luau_text(
    printed: &[String],
    body: &str,
    trailer: &[String],
    out: Option<&Path>,
) -> Result<()> {
    let text = match out {
        Some(out) => {
            write_luau_file(out, body)?;
            let mut lines = Vec::new();
            if !printed.is_empty() {
                lines.push(shown_luau_text(
                    &printed.join("\n"),
                    &[],
                    save_luau_overflow,
                ));
            }
            lines.push(written_line(body, out));
            lines.extend(trailer.iter().cloned());
            lines.join("\n")
        }
        None => shown_luau_text(body, trailer, save_luau_overflow),
    };
    crate::app::output::write_stdout(format_args!("{text}"));
    Ok(())
}

pub(crate) fn validate_luau_syntax(code: &str) -> Result<()> {
    if code.starts_with('\u{feff}') {
        bail!(
            "The source starts with a UTF-8 byte order mark; strip it (the rest was not checked)"
        );
    }
    // Use Studio's actual language compiler, without loading or executing code.
    // Its recursion limit also rejects excessive nesting before AST traversal.
    mlua::chunk::Compiler::new()
        .compile(code)
        .context("Invalid Luau syntax")?;
    Ok(())
}

/// Parses code the Luau compiler has accepted. Luau takes a type suffix after
/// a parenthesized return list that ends in a variadic, as in
/// `(boolean, ...any)?`, and full_moon does not. Code it refuses is parsed
/// once more with each `?` after a closing parenthesis blanked, which moves no
/// byte and takes nothing but an optional mark from a type.
pub(crate) fn parse_compiled_luau(code: &str) -> ast::AstResult {
    let luau = full_moon::LuaVersion::luau();
    let parsed = full_moon::parse_fallible(code, luau);
    if parsed.errors().is_empty() {
        return parsed;
    }
    without_optional_marks_after_parentheses(code)
        .map(|blanked| full_moon::parse_fallible(&blanked, luau))
        .filter(|retried| retried.errors().is_empty())
        .unwrap_or(parsed)
}

fn without_optional_marks_after_parentheses(code: &str) -> Option<String> {
    use full_moon::tokenizer::{Lexer, LexerResult, Symbol, TokenType};
    let LexerResult::Ok(tokens) = Lexer::new(code, full_moon::LuaVersion::luau()).collect() else {
        return None;
    };
    let mut blanked = code.as_bytes().to_vec();
    let mut after_parenthesis = false;
    for token in &tokens {
        let is = |symbol| *token.token_type() == TokenType::Symbol { symbol };
        if token.token_type().is_trivia() {
            continue;
        }
        if after_parenthesis && is(Symbol::QuestionMark) {
            blanked[token.start_position().bytes()] = b' ';
        } else {
            after_parenthesis = is(Symbol::RightParen);
        }
    }
    String::from_utf8(blanked).ok().filter(|text| text != code)
}

pub(crate) const LUAU_PARSER_STACK: usize = 64 * 1024 * 1024;

thread_local! {
    static HAS_LUAU_PARSER_STACK: Cell<bool> = const { Cell::new(false) };
}

/// For a thread that starts with a stack of `LUAU_PARSER_STACK`.
pub(crate) fn note_luau_parser_stack() {
    HAS_LUAU_PARSER_STACK.set(true);
}

/// Runs `work` on this thread where it is a worker of the shared pool, whose
/// stacks are large, and otherwise on one joined thread with such a stack.
/// full_moon's recursive parser can exhaust an ordinary daemon request thread
/// even with a few nested loops in a debug build, so parsing, traversal and
/// AST destruction all belong inside `work`.
pub(crate) fn on_luau_parser_stack<T: Send>(work: impl FnOnce() -> T + Send) -> Result<T> {
    if HAS_LUAU_PARSER_STACK.get() {
        return std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
            .map_err(|_| anyhow::anyhow!("The Luau parser failed"));
    }
    thread::scope(|scope| {
        thread::Builder::new()
            .name("renium-luau-parser".into())
            .stack_size(LUAU_PARSER_STACK)
            .spawn_scoped(scope, work)
            .context("Could not start the Luau parser")?
            .join()
            .map_err(|_| anyhow::anyhow!("The Luau parser failed"))
    })
}

/// The `executeLuau` request of a chunk of Renium's own in the Edit window.
pub(crate) fn edit_luau_request(code: &str) -> Value {
    checked_luau_request(
        code,
        "Renium",
        BridgeTarget::Edit,
        DEFAULT_LUAU_TIMEOUT_SECONDS,
    )
}

fn luau_request(code: &str, chunk_name: &str, target: BridgeTarget, timeout: f64) -> Result<Value> {
    validate_luau_syntax(code)?;
    Ok(checked_luau_request(code, chunk_name, target, timeout))
}

fn checked_luau_request(code: &str, chunk_name: &str, target: BridgeTarget, timeout: f64) -> Value {
    json!({
        "code": code,
        "chunkName": chunk_name,
        "context": if target == BridgeTarget::Client { "client" } else { "plugin" },
        "timeoutSeconds": timeout,
    })
}

fn call_execute_luau(
    bridge: &BridgeServer,
    target: BridgeTarget,
    player: Option<&str>,
    code: &str,
    chunk_name: &str,
    timeout: f64,
    response_padding: f64,
) -> Result<Value> {
    let request = luau_request(code, chunk_name, target, timeout)?;
    let limit = timeout + response_padding;
    send_luau(bridge, target, player, request, None, limit).map(|(result, _)| result)
}

/// Runs a chunk. `written` is its code when it is the caller's own and may
/// time frames: Studio is then measured until what is returned goes.
fn send_luau(
    bridge: &BridgeServer,
    target: BridgeTarget,
    player: Option<&str>,
    mut request: Value,
    written: Option<&str>,
    limit: f64,
) -> Result<(Value, Option<frames::Measured>)> {
    play_names::add_play_names(&mut request, bridge, target, player);
    request["by"] = json!(crate::daemon::request_caller().unwrap_or_default().agent);
    let mut lift = None;
    let timed = written.is_some_and(frames::times_frames);
    if timed {
        let kept = request["keepAliveSeconds"].as_f64();
        let after = kept.filter(|_| written.is_some_and(frames::goes_on));
        request["realSeconds"] = json!(after.unwrap_or_default());
    }
    let timed = timed && !runs_on_server(bridge, target);
    if timed {
        request["timesFrames"] = json!(true);
        lift = frames::lift(bridge, target, player);
    }
    let given = request["timeoutSeconds"].as_f64().unwrap_or_default();
    let limit = Some(Duration::from_secs_f64(limit));
    let result =
        bridge.call_for_selector_with_timeout("executeLuau", request, target, player, limit);
    if matches!(&result, Err(error) if is_response_timeout(error))
        && target != BridgeTarget::Client
        && !runs_on_server(bridge, target)
        && let Ok(pid) = bridge.studio_pid_for_selector(target, player)
    {
        crate::studio::hang_box::end_chunk(pid, Duration::from_secs_f64(given));
    }
    let mut result = result?;
    frames::say_held(&mut result, player);
    if timed {
        frames::say_undrawn(&mut result, bridge, target, player);
    }
    let held = lift.as_ref().and_then(|lift| lift.held.as_ref());
    if let Some(said) = held.and_then(cores::Held::said) {
        result["processors"] = json!(said);
    }
    Ok((result, lift))
}

fn runs_on_server(bridge: &BridgeServer, target: BridgeTarget) -> bool {
    let server = || bridge.play_runtime_for_selector(BridgeTarget::Server, None);
    target == BridgeTarget::Server || target == BridgeTarget::Main && server().is_some()
}

fn runner_name(name: &str) -> Result<&str> {
    if name.trim().is_empty() || name.chars().count() > 64 || name.contains(char::is_control) {
        bail!("A runner's name is one line of up to 64 characters");
    }
    Ok(name)
}

/// The frame rate a runner holds, by where it runs: a player has several names.
pub(crate) fn runner_lift(
    bridge: &BridgeServer,
    target: BridgeTarget,
    player: Option<&str>,
    name: &str,
) -> String {
    let runtime = bridge.runtime_pin_for_selector(target, player);
    let runtime = runtime.map(|pin| pin.runtime_id).unwrap_or_default();
    format!("runner {runtime} {name}")
}

pub(crate) const EDIT_WINDOW: &str = "Edit window";

/// Where a Luau run landed, for error messages: an error from the Edit window
/// reads differently from one on the play server or a client.
fn luau_context_label(result: &Value, player: Option<&str>) -> String {
    match result.get("context").and_then(Value::as_str) {
        Some("client") => match player {
            Some(player) => format!("client {player}"),
            None => "play client".to_string(),
        },
        Some("server") => "play server".to_string(),
        Some("edit") | Some("plugin") => EDIT_WINDOW.to_string(),
        _ => "Studio".to_string(),
    }
}

/// Fails for a run the plugin reported as failed, named after the runtime it
/// ran in. `code` is the chunk the user wrote, when its text can explain the
/// failure.
fn ensure_luau_ok_in_context(
    result: &Value,
    player: Option<&str>,
    code: Option<&str>,
) -> Result<()> {
    ensure_luau_api_ok(result).map_err(|error| {
        let label = luau_context_label(result, player);
        match error.downcast::<crate::app::output::LuauRunFailure>() {
            Ok(run) => run
                .with_event_wait_hint()
                .with_hint(code.and_then(|code| crate::app::output::luau_code_hint(code, result)))
                .in_context(&label)
                .into(),
            Err(error) => anyhow::anyhow!("[{label}] {error:#}"),
        }
    })
}

/// How long a Play runner of a user-issued chunk stays after the chunk
/// returns, so a connection or `task.delay` made in one call is still there
/// for the next.
const LUAU_KEEP_ALIVE_SECONDS: f64 = 120.0;

/// The same for the setup of a test, which stays as long as the test runs.
const SETUP_KEEP_ALIVE_SECONDS: f64 = 86_400.0;

/// The `executeLuau` request of a user's chunk. A detached runner carries its
/// own lifetime; any other run that may land in a Play runtime asks the
/// plugin to keep its runner under `keepAliveSeconds`, a parameter the Edit
/// window's path and older plugins do not read.
fn user_luau_request(
    code: &str,
    target: BridgeTarget,
    timeout: f64,
    runner: &crate::cli::LuauRunnerArgs,
) -> Result<Value> {
    let mut request = luau_request(code, "Renium", target, timeout)?;
    if let Some(name) = runner.detach.as_deref() {
        request["detach"] = json!(runner_name(name)?);
        request["lifetimeSeconds"] = json!(runner.lifetime.max(1.0));
    } else if let Some(seconds) = runner.keep_alive
        && target != BridgeTarget::Edit
    {
        request["keepAliveSeconds"] = json!(seconds);
        request["goesOn"] = json!(frames::goes_on(code));
    }
    Ok(request)
}

/// The run limit `rbx l` and `rbx lc` use when `-t` is not given.
pub(crate) const DEFAULT_LUAU_TIMEOUT_SECONDS: f64 = 10.0;

/// The longest limit a run, a wait, a walk or a detached runner may ask for.
pub(crate) const MAX_RUN_SECONDS: f64 = 3600.0;

pub(crate) fn run_limit(seconds: f64) -> Result<f64> {
    anyhow::ensure!(
        (0.0..=MAX_RUN_SECONDS).contains(&seconds),
        "the limit must be from 0 to {MAX_RUN_SECONDS} seconds"
    );
    Ok(seconds)
}

/// How long one `stand`, `change` or `char` of a Play chunk may take when it
/// waits for a respawn or for a value that does not change.
const PLAY_STEP_SECONDS: f64 = 7.0;

/// How long `saved(who)` may take: it asks a published place's stores for
/// each key and its history, and Roblox paces the lists.
const SAVED_SECONDS: f64 = 60.0;

/// The run limit when `-t` is not given: it grows to cover the waits written
/// into the code, so a probe with `task.wait(25)`, `WaitForChild(name, 15)`
/// or a loop bounded by `os.clock() - started < 40` is not stopped at 10 s.
fn default_luau_run_timeout(code: &str) -> f64 {
    static STEP: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?:^|[^\w.:])(?:char|root|hum|stand|dummy|crowd|change|till)\s*\(")
            .expect("valid step pattern")
    });
    static SAVES: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?:^|[^\w.:])saved\s*\(").expect("valid saves pattern")
    });
    let code = luau_without_strings_and_comments(code);
    let code = code.as_str();
    if SAVES.is_match(code) {
        return SAVED_SECONDS;
    }
    let sleeps =
        literal_sleep_seconds(code) + STEP.find_iter(code).count() as f64 * PLAY_STEP_SECONDS;
    if waits_in_a_loop(code) {
        return (sleeps + DEFAULT_LUAU_TIMEOUT_SECONDS)
            .clamp(LUAU_LOOP_TIMEOUT_SECONDS, MAX_RUN_SECONDS);
    }
    if sleeps + LUAU_SLEEP_MARGIN_SECONDS <= DEFAULT_LUAU_TIMEOUT_SECONDS {
        return DEFAULT_LUAU_TIMEOUT_SECONDS;
    }
    (sleeps + DEFAULT_LUAU_TIMEOUT_SECONDS).min(MAX_RUN_SECONDS)
}

/// The code with every string and comment blanked, so a `wait(90)` quoted in
/// a message or left in a comment is not read as a call. Text the tokenizer
/// cannot read is scanned as it is.
fn luau_without_strings_and_comments(code: &str) -> String {
    use full_moon::tokenizer::{Lexer, LexerResult, TokenType};
    let tokens = match Lexer::new(code, full_moon::LuaVersion::luau()).collect() {
        LexerResult::Ok(tokens) | LexerResult::Recovered(tokens, _) => tokens,
        LexerResult::Fatal(_) => return code.to_string(),
    };
    let mut text = String::with_capacity(code.len());
    for token in &tokens {
        match token.token_type() {
            TokenType::StringLiteral { .. }
            | TokenType::InterpolatedString { .. }
            | TokenType::SingleLineComment { .. }
            | TokenType::MultiLineComment { .. } => text.push(' '),
            _ => text.push_str(&token.to_string()),
        }
    }
    text
}

/// The default limit of code that waits inside a loop: a polling or
/// step-by-step probe runs for the loop's count, which its literal sleeps
/// do not show.
const LUAU_LOOP_TIMEOUT_SECONDS: f64 = 30.0;

fn waits_in_a_loop(code: &str) -> bool {
    static LOOP: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\b(?:for|while|repeat)\b").expect("valid loop pattern")
    });
    static WAIT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)\bwait\s*\(").expect("valid wait pattern")
    });
    LOOP.is_match(code) && WAIT.is_match(code)
}

/// Room the default limit leaves after the code's literal sleeps before it
/// grows; shorter sleeps fit the limit as it is.
const LUAU_SLEEP_MARGIN_SECONDS: f64 = 5.0;

/// Seconds the code may wait by its own number literals: `wait(N)` and
/// `task.wait(N)`, the timeout of `WaitForChild(name, N)` (the name is a
/// blanked string here), the limit of `till(function() ... end, N)` and
/// `change`, and a deadline against a clock, `os.clock() - t < N` or
/// `os.clock() + N`. A literal no run can last, as in
/// `WaitForChild(name, 9e9)`, means no deadline and adds nothing.
fn literal_sleep_seconds(code: &str) -> f64 {
    const NUMBER: &str = r"((?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?)";
    const CLOCK: &str = r"\b(?:os\.clock|os\.time|tick|time)\s*\(\s*\)";
    static WAITS: std::sync::LazyLock<[regex::Regex; 5]> = std::sync::LazyLock::new(|| {
        [
            format!(r"\bend\s*,\s*{NUMBER}\s*\)"),
            format!(r"\bwait\s*\(\s*{NUMBER}\s*\)"),
            format!(r"\bWaitForChild\s*\([^(),]*,\s*{NUMBER}\s*\)"),
            format!(r"{CLOCK}\s*-\s*[\w.]+\s*<=?\s*{NUMBER}"),
            format!(r"{CLOCK}\s*\+\s*{NUMBER}"),
        ]
        .map(|pattern| regex::Regex::new(&pattern).expect("valid wait pattern"))
    });
    WAITS
        .iter()
        .flat_map(|pattern| pattern.captures_iter(code))
        .filter_map(|capture| capture[1].parse::<f64>().ok())
        .filter(|seconds| *seconds <= MAX_RUN_SECONDS)
        .sum()
}

/// The text of a Luau file to run. A file saved with a UTF-8 byte order mark
/// loses it, as code read from stdin does; Luau takes the mark for a syntax
/// error.
pub(crate) fn read_luau_file(path: &Path) -> Result<String> {
    let code =
        fs::read_to_string(path).with_context(|| format!("Failed to read {}", path.display()))?;
    Ok(code.trim_start_matches('\u{feff}').to_string())
}

fn is_missing_detached_runner(result: &Value) -> bool {
    result.get("ok") == Some(&Value::Bool(false))
        && result
            .get("error")
            .and_then(Value::as_str)
            .is_some_and(|error| error.contains("No detached runner named "))
}

/// Shows the line of a file an error is on under the error that names it.
fn quote_own_line(result: &mut Value, written: &str) {
    let Some(error) = result["error"].as_str() else {
        return;
    };
    let end = error.find('\n').unwrap_or(error.len());
    let (first, rest) = error.split_at(end);
    let source = own_lines::first_own_line(first)
        .and_then(|line| Some((line, written.lines().nth(line.checked_sub(1)?)?)));
    if let Some((line, source)) = source {
        let source = source.trim().chars().take(200).collect::<String>();
        result["error"] = json!(format!("{first}\n  {line} | {source}{rest}"));
    }
}

#[test]
fn an_error_in_a_file_shows_its_line() {
    let written = "local shop = {}\n\tshop.open.door = 1\n";
    for (error, shown) in [
        (
            "[string \"Renium\"]:2: attempt to index nil\nStack Begin",
            "[string \"Renium\"]:2: attempt to index nil\n  2 | shop.open.door = 1\nStack Begin",
        ),
        ("[string \"Renium\"]:9: gone", "[string \"Renium\"]:9: gone"),
        ("no line at all", "no line at all"),
    ] {
        let mut result = json!({ "error": error });
        quote_own_line(&mut result, written);
        assert_eq!(result["error"], shown);
    }
}

pub(crate) fn execute_luau_result(args: ExecuteLuauArgs, bridge: &BridgeServer) -> Result<Value> {
    let client = args.client || args.player.is_some();
    let explicit_context = args.server || args.edit || client;
    let target = if args.server {
        BridgeTarget::Server
    } else if args.edit {
        BridgeTarget::Edit
    } else {
        BridgeTarget::main_or_client(client)
    };
    let player = args.player.as_deref();
    if let Some(player) = player {
        wait_for_player_bridge(bridge, player, args.bridge.wait_seconds)?;
    }
    if let Some(name) = args.runner.collect.as_deref() {
        let payload = json!({ "name": runner_name(name)?, "stop": args.runner.stop });
        let mut ran_on = target;
        let mut result = bridge.call_for_selector_with_timeout(
            "collectLuauRunner",
            payload.clone(),
            target,
            player,
            Some(Duration::from_secs(30)),
        )?;
        if !explicit_context
            && is_missing_detached_runner(&result)
            && let Ok(client_result) = bridge.call_for_selector_with_timeout(
                "collectLuauRunner",
                payload,
                BridgeTarget::Client,
                None,
                Some(Duration::from_secs(30)),
            )
            && !is_missing_detached_runner(&client_result)
        {
            result = client_result;
            ran_on = BridgeTarget::Client;
        }
        if args.runner.stop {
            fps::put_back(&runner_lift(bridge, ran_on, player, name));
        }
        if let Some(results) = result.get_mut("results") {
            play_names::Explainer::new(bridge, target, player).explain_fields("", results);
        }
        ensure_luau_ok_in_context(&result, player, None)?;
        return Ok(result);
    }
    let (written, sent_whole) = if let Some(code) = args.code.or(args.inline_code) {
        (code, true)
    } else if let Some(path) = args.file.as_deref() {
        (read_luau_file(path)?, false)
    } else {
        bail!("Missing Luau code. Use -e <code> or -f <file>.");
    };
    // Checked as written, so a syntax error names the caller's own lines.
    validate_luau_syntax(&written)?;
    let mut code = play_names::keeps_good_values(written.clone());
    if !args.arg.is_empty() || args.at_once.times.is_some() {
        code = luau_with_arguments(&code, &args.arg, args.at_once.times)?;
    }
    let timeout = args
        .timeout
        .unwrap_or(DEFAULT_LUAU_TIMEOUT_SECONDS)
        .max(0.1);
    let mut request = user_luau_request(&code, target, timeout, &args.runner)?;
    if !sent_whole {
        let file = args.file.as_deref().and_then(Path::file_name);
        request["file"] = json!(file.map(|name| name.to_string_lossy()));
    }
    if args.own_edit {
        request["nativeHistorySuppress"] = json!(keeps_out_of_undo(bridge));
        request["tracking"] = json!(args.tracking);
    }
    let kept = request["keepAliveSeconds"].as_f64();
    let limit = timeout + 10.0;
    let (mut result, lift) = send_luau(bridge, target, player, request, Some(&written), limit)?;
    if result["timedOut"] == true
        && let Some(error) = result["error"].as_str()
        && !error.contains(&format!("after {timeout:.1}s"))
    {
        result["error"] = json!(format!(
            "{error} before its {timeout} s: this Studio runs an older Renium plugin; restart Studio to load the installed one"
        ));
    }
    play_names::Explainer::new(bridge, target, player).explain_run(&written, &mut result);
    if target == BridgeTarget::Edit
        && let Some(note) = render_quality::chunk_note(bridge, &written)
    {
        result["note"] = json!(note);
    }
    if args.at_once.times.is_some() {
        count_answers(&mut result);
    }
    if !sent_whole {
        quote_own_line(&mut result, &written);
    }
    own_lines::name_own_lines(&mut result);
    ensure_luau_ok_in_context(&result, player, Some(&code))?;
    // That its runner stays for a while is nothing the caller has to act on.
    if kept.is_some()
        && let Some(map) = result.as_object_mut()
    {
        map.remove("background");
    }
    if args.runner.detach.is_some()
        && let Ok(pin) = bridge.runtime_pin_for_selector(target, player)
        && let Ok(pid) = bridge.studio_pid_for_runtime(target, &pin.runtime_id)
    {
        let time = Duration::from_secs_f64(args.runner.lifetime);
        crate::studio::headless::stays_in_use(pid, time);
    }
    if let Some(lift) = lift {
        match args.runner.detach.as_deref() {
            Some(name) => fps::leave_on(
                lift,
                runner_lift(bridge, target, player, name),
                args.runner.lifetime,
            ),
            None => {
                if let Some(seconds) = kept.filter(|_| frames::goes_on(&written)) {
                    fps::leave_on(lift, runner_lift(bridge, target, player, ""), seconds);
                }
            }
        }
    }
    // Advice goes to the runs a caller wrote, not to chunks Renium composes.
    if args.runner.keep_alive.is_some() && args.runner.detach.is_none() {
        let resent = sent_whole
            .then(|| lock_token_advice().resent(&written))
            .flatten()
            .map(|runs| resent_chunk_hint(runs, client));
        let hint = resent.or_else(|| {
            lock_token_advice()
                .long_floats(&result)
                .then(|| LONG_FLOATS_HINT.to_string())
        });
        let has_it = own_tools::advice(&written, kept.is_some() && result["runner"] == true);
        let hint = has_it.map(ToString::to_string).or(hint);
        if let Some(hint) = hint {
            result["hint"] = json!(hint);
        }
    }
    Ok(result)
}

/// A `-a` value: JSON when it is JSON, any other text as a string. Text that
/// opens like a JSON table or string and is neither is an error, since a
/// shell that ate the quotes would otherwise hand the chunk a string where it
/// expects a table.
fn luau_argument(value: &str) -> Result<Value> {
    match serde_json::from_str(value) {
        Ok(parsed) => Ok(parsed),
        Err(error) if value.starts_with(['{', '[', '"']) => bail!(
            "-a {value}: not valid JSON ({error}); a table is written as {{\"key\":1}} or [1,2], and text that starts with {{, [ or a quote as a JSON string"
        ),
        Err(_) => Ok(Value::String(value.to_string())),
    }
}

/// The chunk with `values` as its `...`, run `times` at once when that is
/// given. The wrapper opens on the chunk's first line and closes on a line of
/// its own, so error lines keep their numbers and a comment on the last line
/// ends before `end`.
fn luau_with_arguments(code: &str, values: &[String], times: Option<u32>) -> Result<String> {
    let mut literals = values
        .iter()
        .map(|value| Ok(luau_literal(&luau_argument(value)?)))
        .collect::<Result<Vec<_>>>()?;
    let Some(times) = times else {
        let literals = literals.join(",");
        return Ok(format!("return (function(...) {code}\nend)({literals})"));
    };
    literals.insert(0, times.to_string());
    let at_once = include_str!("at_once.luau")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace("SHOWN", &play_names::shown_in_luau("problem"));
    let literals = literals.join(",");
    Ok(format!(
        "return ({at_once})(function(...) {code}\nend,{literals})"
    ))
}

/// The answers of a chunk that ran several times at once, as `at_once.luau`
/// returns them, with equal ones counted.
fn count_answers(result: &mut Value) {
    let Some(values) = result["results"].as_array_mut().map(std::mem::take) else {
        return;
    };
    let mut values = values.into_iter();
    let sizes = values.next().unwrap_or_default();
    let mut answers: Vec<(Value, u64)> = Vec::new();
    for size in sizes.as_array().into_iter().flatten() {
        let size = size.as_u64().unwrap_or(0) as usize;
        let mut answer = values.by_ref().take(size).collect::<Vec<_>>();
        let answer = match answer.len() {
            1 => answer.remove(0),
            _ => json!(answer),
        };
        match answers.iter_mut().find(|(known, _)| *known == answer) {
            Some((_, times)) => *times += 1,
            None => answers.push((answer, 1)),
        }
    }
    answers.sort_by_key(|(_, times)| std::cmp::Reverse(*times));
    result["results"] = match answers.as_slice() {
        [(Value::Array(nothing), _)] if nothing.is_empty() => json!([]),
        [] => json!([]),
        _ => json!([answers
            .iter()
            .map(|(answer, times)| json!({"answer": answer, "times": times}))
            .collect::<Vec<_>>()]),
    };
}

/// A JSON value written as Luau.
fn luau_literal(value: &Value) -> String {
    match value {
        Value::Null => "nil".to_string(),
        Value::Bool(_) | Value::Number(_) => value.to_string(),
        Value::String(text) => {
            let mut literal = String::with_capacity(text.len() + 2);
            literal.push('"');
            for character in text.chars() {
                match character {
                    '"' | '\\' => {
                        literal.push('\\');
                        literal.push(character);
                    }
                    '\n' => literal.push_str("\\n"),
                    '\r' => literal.push_str("\\r"),
                    control if control.is_control() => {
                        literal.push_str(&format!("\\u{{{:X}}}", control as u32));
                    }
                    other => literal.push(other),
                }
            }
            literal.push('"');
            literal
        }
        Value::Array(items) => format!(
            "{{{}}}",
            items.iter().map(luau_literal).collect::<Vec<_>>().join(",")
        ),
        Value::Object(fields) => format!(
            "{{{}}}",
            fields
                .iter()
                .map(|(key, item)| format!(
                    "[{}]={}",
                    luau_literal(&Value::String(key.clone())),
                    luau_literal(item)
                ))
                .collect::<Vec<_>>()
                .join(",")
        ),
    }
}

/// The chunk with every string, number, comment and space taken out: what
/// two runs share when only their values differ.
fn luau_skeleton(code: &str) -> String {
    use full_moon::tokenizer::{Lexer, LexerResult, TokenType};
    let tokens = match Lexer::new(code, full_moon::LuaVersion::luau()).collect() {
        LexerResult::Ok(tokens) | LexerResult::Recovered(tokens, _) => tokens,
        LexerResult::Fatal(_) => return code.to_string(),
    };
    let mut skeleton = String::with_capacity(code.len());
    for token in &tokens {
        match token.token_type() {
            TokenType::StringLiteral { .. }
            | TokenType::InterpolatedString { .. }
            | TokenType::Number { .. } => skeleton.push('0'),
            TokenType::SingleLineComment { .. }
            | TokenType::MultiLineComment { .. }
            | TokenType::Whitespace { .. } => {}
            _ => {
                skeleton.push_str(&token.to_string());
                skeleton.push(' ');
            }
        }
    }
    skeleton
}

/// A chunk shorter than this costs about as much as the call that would
/// replace it.
const RESENT_CHUNK_MIN_LENGTH: usize = 200;

/// How many chunk shapes the daemon remembers before it starts over.
const RESENT_CHUNK_SHAPES: usize = 1024;

/// Unrounded numbers in the text a run built before the run counts as one
/// that spends tokens on digits.
const LONG_FLOATS_PER_RUN: usize = 4;

const LONG_FLOATS_HINT: &str = "the text this code builds carries every digit of its numbers; return the values themselves (a table for several) and they print to 3 decimals";

/// What the daemon has seen callers spend tokens on, for the `hint:` line of
/// a Luau run. Agents resend one probe a dozen times with other values and
/// format numbers into text digit by digit; a hint now and then costs less
/// than either habit.
#[derive(Default)]
struct TokenAdvice {
    chunk_runs: std::collections::HashMap<u64, u32>,
    long_float_runs: u32,
}

impl TokenAdvice {
    /// How often this chunk has been sent whole with only its values
    /// changed, when that is worth saying: the third time, and again each
    /// time the count doubles.
    fn resent(&mut self, code: &str) -> Option<u32> {
        use std::hash::{Hash, Hasher};
        let skeleton = luau_skeleton(code);
        if skeleton.len() < RESENT_CHUNK_MIN_LENGTH {
            return None;
        }
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        skeleton.hash(&mut hasher);
        if self.chunk_runs.len() >= RESENT_CHUNK_SHAPES {
            self.chunk_runs.clear();
        }
        let runs = self.chunk_runs.entry(hasher.finish()).or_insert(0);
        *runs += 1;
        (runs.is_multiple_of(3) && (*runs / 3).is_power_of_two()).then_some(*runs)
    }

    /// Whether to say that this run's own text is full of unrounded numbers:
    /// the second run that is, and again each time their count doubles.
    fn long_floats(&mut self, result: &Value) -> bool {
        static LONG: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"\d\.\d{6,}").expect("valid float pattern")
        });
        let texts = result
            .get("results")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            // A JSON table in a string prints as the table, rounded.
            .filter(|text| !text.starts_with(['{', '[']))
            .chain(
                result
                    .get("output")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|entry| entry.get("message").and_then(Value::as_str)),
            );
        let found = texts
            .map(|text| LONG.find_iter(text).count())
            .sum::<usize>();
        if found < LONG_FLOATS_PER_RUN {
            return false;
        }
        self.long_float_runs += 1;
        self.long_float_runs >= 2 && self.long_float_runs.is_power_of_two()
    }
}

fn lock_token_advice() -> std::sync::MutexGuard<'static, TokenAdvice> {
    static ADVICE: std::sync::LazyLock<std::sync::Mutex<TokenAdvice>> =
        std::sync::LazyLock::new(Default::default);
    ADVICE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn resent_chunk_hint(runs: u32, client: bool) -> String {
    let command = if client {
        "rbx lc -f FILE PLAYER -a VALUE"
    } else {
        "rbx l -f FILE -a VALUE"
    };
    format!(
        "this chunk has now been sent {runs} times with only its values changed; put it in a file once and send the values: `{command}`"
    )
}

#[test]
fn what_costs_tokens_is_said_now_and_then() {
    let mut advice = TokenAdvice::default();
    let probe = |run: u32| {
        format!(
            "local door = workspace.Lobby.Door -- {run}\nlocal shop = game.Players.LocalPlayer.PlayerGui.Shop\n\
             if door.Position.X > {run} then shop.Title.Text = 'run {run}' shop.Enabled = not shop.Enabled end\n\
             return door.Name, shop.Title.Text, shop.Enabled, door.Transparency + {run}"
        )
    };
    let told = (1..=24).filter(|run| advice.resent(&probe(*run)) == Some(*run));
    assert_eq!(told.collect::<Vec<_>>(), [3, 6, 12, 24]);
    // Another chunk, and the same words in other places, count anew.
    let others = ["Title", "Text", "Lobby"].map(|word| probe(1).replace(word, "Name"));
    let mut advice = TokenAdvice::default();
    assert!(others.iter().all(|chunk| advice.resent(chunk).is_none()));
    let [one, two] = ["local a = b\nc()", "local a = bc()"].map(luau_skeleton);
    assert_ne!(one, two);
    assert!((0..9).all(|_| advice.resent("return 1").is_none()));

    let digits = "1.2345678 2.3456789 3.4567891 4.5678912";
    for (result, told) in [
        (json!({ "results": ["1.5", 1.234_567_8] }), [false; 3]),
        (json!({ "results": [format!("[{digits}]")] }), [false; 3]),
        (json!({ "results": [digits] }), [false, true, false]),
        (
            json!({ "output": [{ "message": digits }] }),
            [true, false, false],
        ),
    ] {
        assert_eq!([(); 3].map(|()| advice.long_floats(&result)), told);
    }
}

pub(crate) fn package_action_command(
    args: PackageActionArgs,
    project: Option<&Path>,
    operation: u16,
) -> Result<()> {
    if !args.timeout.is_finite() || args.timeout <= 0.0 || args.timeout > 600.0 {
        bail!("Package timeout must be >0 and <=600s");
    }
    let result = daemon_result(
        operation,
        project,
        json!({
            "target": args.target,
            "ords": args.ords,
            "pid": args.pid,
            "timeout": args.timeout,
        }),
        false,
        Some(&args.bridge),
    )?;
    print_json_output(&result, false)
}

/// Waits for the client `player` names while one may still join. Without a Play
/// session, or when every client there is known and none is it, says so at once.
fn wait_for_player_bridge(bridge: &BridgeServer, player: &str, wait_seconds: f64) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs_f64(wait_seconds.max(1.0));
    loop {
        let clients = bridge.play_runtimes(BridgeTarget::Client, None);
        if BridgeServer::pick_client(&clients, Some(player)).is_some() {
            return Ok(());
        }
        let plays =
            !clients.is_empty() || !bridge.play_runtimes(BridgeTarget::Server, None).is_empty();
        if !plays || !BridgeServer::client_may_join(&clients) || Instant::now() >= deadline {
            bail!(bridge.no_client(&clients, Some(player)));
        }
        thread::sleep(PLAY_POLL);
    }
}

#[derive(Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlayFixture {
    ready: Option<String>,
    setup: Option<String>,
    teardown: Option<String>,
    verify: Option<String>,
}

impl PlayFixture {
    /// Its Luau, each with its name.
    pub(crate) fn chunks(&self) -> impl Iterator<Item = (&'static str, &str)> {
        let chunks = [
            ("setup", &self.setup),
            ("ready", &self.ready),
            ("verify", &self.verify),
            ("teardown", &self.teardown),
        ];
        let chunks = chunks.into_iter();
        chunks.filter_map(|(name, text)| Some((name, text.as_deref()?)))
    }

    fn load(args: &StartStopPlayArgs) -> Result<Option<Self>> {
        let opt = &args.fixture;
        let fixture = if let Some(file) = &opt.fixture {
            serde_json::from_slice::<Self>(
                &fs::read(file).with_context(|| format!("Read fixture {}", file.display()))?,
            )
            .context(
                "Use `rbx test --fixture FILE` with ready, setup, teardown and verify Luau strings",
            )?
        } else if opt.setup.is_some() || opt.teardown.is_some() {
            Self {
                setup: opt.setup.clone(),
                teardown: opt.teardown.clone(),
                ..Self::default()
            }
        } else {
            return Ok(None);
        };
        anyhow::ensure!(
            !args.leave && args.add_players.is_none() && !args.no_ready,
            "Use `rbx test --fixture FILE` on a fresh Play session"
        );
        if let Some(ready) = &fixture.ready {
            wait_condition_body(ready)?;
        }
        for code in [&fixture.setup, &fixture.teardown, &fixture.verify]
            .into_iter()
            .flatten()
        {
            validate_luau_syntax(code)?;
        }
        Ok(Some(fixture))
    }

    fn run(&self, args: &StartStopPlayArgs, result: &mut Value, after: bool) -> Result<()> {
        if !args.stop {
            if result["alreadyRunning"] == true {
                bail!(
                    "A fixture requires a fresh Play session. Use `rbx test -r --fixture FILE` only for a session you own"
                );
            }
            anyhow::ensure!(
                result["editRuntimeId"].is_string(),
                "Cannot identify this Play session. Check `rbx cs` before using a fixture"
            );
        }
        if !after && let Some(condition) = &self.ready {
            let ready = play_wait(
                json!({ "condition": condition, "server": true }),
                result,
                args,
            )?;
            if ready["ok"] != true {
                bail!(
                    "Fixture ready: {}",
                    ready["error"].as_str().unwrap_or("it did not hold")
                );
            }
        }
        if !after {
            result["fixtureStarted"] = json!(true);
        }
        let phases = if after {
            [("teardown", &self.teardown), ("verify", &self.verify)]
        } else {
            [("setup", &self.setup), ("", &None)]
        };
        let mut errors = Vec::new();
        for (name, code) in phases {
            let Some(code) = code else { continue };
            let mut params =
                result_chunk_parameters(code, "server", args.until_timeout.max(1.), args);
            params["editRuntimeId"] = result["editRuntimeId"].clone();
            if name == "setup" {
                params["keepAliveSeconds"] = json!(SETUP_KEEP_ALIVE_SECONDS);
            }
            params["ownedLaunch"] = json!(
                args.owned_launch
                    .as_deref()
                    .or_else(|| result["launchNonce"].as_str())
            );
            match daemon_control_request(op::LUAU, None, params, false) {
                Ok(response) => {
                    let value = &response["results"][0];
                    result["fixture"][name] = value.clone();
                    if value == false || (name == "verify" && value != true) {
                        errors.push(format!("Fixture {name} failed: {value}"));
                    }
                }
                Err(error) => errors.push(format!("Fixture {name} failed: {error:#}")),
            }
        }
        anyhow::ensure!(errors.is_empty(), "{}", errors.join(". "));
        Ok(())
    }
}

fn finish_fixture(fixture: Option<&PlayFixture>, args: &StartStopPlayArgs, result: &mut Value) {
    if let Some(fixture) = fixture
        && let Err(error) = fixture.run(args, result, true)
    {
        fail(result, &format!("{error:#}"));
    }
}

/// Notes a part of a start that did not come out: `ok` is false and `error`
/// has a line for each.
fn fail(result: &mut Value, error: &str) {
    let error = match result["error"].as_str() {
        Some(earlier) => format!("{earlier}\n{error}"),
        None => error.to_string(),
    };
    result["error"] = json!(error);
    result["ok"] = json!(false);
}

pub(crate) fn check_play(args: &StartStopPlayArgs) -> Result<Option<PlayFixture>> {
    let fixture = PlayFixture::load(args)?;
    validate_play_args(args)?;
    validate_play_waits(args)?;
    Ok(fixture)
}

/// How long a start waits for the end of a loading screen: not at all when it
/// waits for something on the screen itself, which may be that one.
fn cover_seconds(args: &StartStopPlayArgs, kept: Option<&str>) -> u64 {
    let on_screen = |condition: &str| condition_client(condition).is_some();
    let conditions = [args.until.as_deref(), kept];
    if args.client_until.is_some() || conditions.into_iter().flatten().any(on_screen) {
        0
    } else if conditions == [None, None] && args.until_console.is_none() {
        30
    } else {
        PLAYERS_USABLE_TIMEOUT.as_secs()
    }
}

/// The state of the Play session, without a start.
fn probe(args: &StartStopPlayArgs) -> Result<Value> {
    let parameters = json!({
        "probe": true,
        "bridgeWaitSeconds": args.bridge.wait_seconds,
        "bridgePorts": args.bridge.ports,
    });
    daemon_control_request(op::PLAY_START, None, parameters, false)
}

pub(crate) fn start_stop_play_command(mut args: StartStopPlayArgs) -> Result<()> {
    // The answer reports the errors itself, once all its requests are through.
    let _unheard = crate::daemon::hears(false);
    let starts = !args.stop && !args.leave && args.add_players.is_none() && !args.kill_orphans;
    let place = start_memory::place_root().filter(|_| starts);
    let last = place
        .as_deref()
        .filter(|_| {
            args.restart && !args.start && !args.plain && !args.no_ready && args.mode.is_none()
        })
        .map(LastStart::read);
    // One given anew is for every client, also those `rbx net set` changed.
    let forget_connections = args.plain || args.net.is_some() || args.pf.is_some();
    let repeated = last.as_ref().and_then(|last| last.repeat_in(&mut args));
    let fixture = check_play(&args)?;
    if !args.seed.is_empty() {
        args.saves.get_or_insert(SavesMode::Copy);
    }
    let condition = place.as_deref().filter(|_| !args.plain);
    args.cover_seconds = cover_seconds(&args, condition.and_then(start_condition).as_deref());
    if args.push.is_some() {
        let mut named = push_arguments(&args);
        crate::editor::sync::name_script_paths(&mut named, &std::env::current_dir()?)?;
        args.push = Some(named.paths.into_iter().map(absolute_from_cwd).collect());
    }
    if args.kill_orphans {
        return kill_orphans_command(&args);
    }
    if args.probe {
        let session = probe(&args)?;
        let session =
            ["running", "launchNonce", "outdated", "saves"].map(|key| (key, session[key].clone()));
        return print_json_output(&session.into_iter().collect::<Value>(), false);
    }
    let operation = if args.stop {
        op::PLAY_STOP
    } else {
        op::PLAY_START
    };
    if starts {
        let cwd = std::env::current_dir()?;
        let copy = crate::automation::turn::tried_copy();
        // What is named beside the copy goes before it.
        let own = place.iter().filter(|_| copy.is_some());
        let own = own.map(|place| place.display().to_string());
        let with = own.chain(args.with.iter().cloned()).collect::<Vec<_>>();
        let project = copy
            .zip(place.as_ref())
            .and_then(|(copy, place)| copy.in_project(place));
        let project = project.as_deref().or(place.as_deref());
        args.trial = Trial::of(&with, args.random, project, &cwd)?;
    }
    let mut parameters = json!({
        "trial": args.trial,
        "players": args.players,
        "addPlayers": args.add_players,
        "leave": args.leave,
        "ownedLaunch":args.owned_launch,
        "usersPlay": args.users_play,
        "mode": args.mode,
        "saves": args.saves,
        "seed": args.seed,
        "coverSeconds": args.cover_seconds,
        "blockHttp": args.block_http,
        "failOnErrors": args.fail_on_errors,
        "net": args.net,
        "pf": args.pf,
        "device": args.device,
        "orientation": args.orientation,
        "scalingMode": args.scaling_mode,
        "restart": args.restart,
        "shot": args.shot.is_some(),
        "untilTimeout": args.until_timeout,
        "plain": forget_connections,
        // The game's own condition says when a recorded join is over.
        "noReady": args.no_ready || args.join && (args.until.is_some() || args.client_until.is_some()),
        "bridgeWaitSeconds": args.bridge.wait_seconds,
        "bridgePorts": args.bridge.ports,
    });
    // A stop names no players, so a session started with -p N stops too.
    let stop_parameters = json!({
        "usersPlay": args.users_play,
        "mode": args.mode,
        "restart": args.restart,
        "bridgeWaitSeconds": args.bridge.wait_seconds,
        "bridgePorts": args.bridge.ports,
    });
    if args.saves.is_some_and(|saves| saves != SavesMode::Real) {
        let daemon = daemon_control_request(op::CAP, None, stop_parameters.clone(), false)?;
        anyhow::ensure!(
            daemon["separateSaves"] == true,
            "Play did not start: the running Renium daemon is older than this rbx and would use the real saves. Run rbx dm stop, then repeat this"
        );
    }
    let mut before_stop = json!({});
    let pre_stop_errors = args
        .stop
        .then(|| play_errors_to_report(&args, &mut before_stop))
        .flatten();
    let push_summary;
    let _turn;
    if args.stop {
        finish_fixture(fixture.as_ref(), &args, &mut before_stop);
    }
    let fixture = fixture.filter(|_| !args.stop);
    let launch = |parameters| {
        if args.join {
            monitor::record_join(&args.bridge).context("--join")?;
        }
        let answer = match args.stop {
            true => stop_play(parameters),
            false => daemon_control_request(operation, None, parameters, false),
        };
        if args.join
            && answer
                .as_ref()
                .map_or(true, |result| result["alreadyRunning"] == true)
        {
            let _ = monitor::drop_join(&args.bridge);
        }
        answer
    };
    let mut result = if args.restart {
        // A running session keeps its scripts; stopping first and letting
        // Live Sync settle makes the restarted one run the edited ones.
        // A stop with nothing running answers with the Edit window's status;
        // only a session that was stopped counts as restarted.
        let answer = stop_play(stop_parameters.clone())?;
        let stopped = answer["ok"] == true && answer["action"] == "stop";
        if args.plain {
            parameters["saves"] = json!(args.saves.unwrap_or(SavesMode::Real));
        } else if stopped {
            parameters["sessionDevice"] = answer["sessionDevice"].clone();
        } else if args.start && args.players.is_none() && args.mode.is_none() {
            // With nothing to restart it is a start like any other.
            parameters["mode"] = json!("play");
        } else if args.device.is_none()
            && let Some(last) = &last
        {
            last.give_device(&mut parameters);
        }
        push_summary = push_before_play(&args)?;
        let settled = settle_live_sync_before_restart(&args);
        let mut result = launch(parameters)?;
        if result.get("ok") != Some(&Value::Bool(false)) {
            result["restarted"] = json!(stopped);
            take_closing(&mut result, &answer);
            if let Some(settled) = settled {
                result["appliedPending"] = settled;
            }
        }
        result
    } else {
        _turn = (starts && args.bridge.waits_for_turn())
            .then(|| for_this_command(None, args.bridge.wait_seconds))
            .transpose()?;
        push_summary = push_before_play(&args)?;
        launch(parameters)?
    };
    if args.trial.is_some() && result["trial"].is_null() {
        stop_play(stop_parameters)?;
        bail!(
            "The session was ended: the running Renium daemon is older than this rbx and started the project's scripts. Run rbx dm stop, then repeat this"
        );
    }
    if let Some(push) = push_summary {
        result["push"] = push;
    }
    if let Some(errors) = pre_stop_errors {
        result["consoleErrors"] = errors;
    }
    if let (Some(report), Some(result)) = (before_stop.as_object_mut(), result.as_object_mut()) {
        result.append(report);
    }
    if let Some(repeated) = repeated {
        result["repeated"] = json!(repeated);
    }
    if result["alreadyRunning"] == true {
        // The scripts it runs are older than this push.
        args.push = None;
    } else if let Some(place) = place.as_deref()
        && !args.stop
    {
        if !args.stop_after {
            let _ = LastStart::of(&args).save(place);
        }
        let _ = Trial::note_files(args.trial.as_ref(), place);
    }
    check_play_start(args, result, fixture, stop_parameters, place.as_deref())
}

/// What kept a start from its checks, and for a wait that ended unmet when the
/// checks read the game all the same.
struct Unmet {
    error: String,
    read_at: Option<&'static str>,
}

impl From<anyhow::Error> for Unmet {
    fn from(error: anyhow::Error) -> Self {
        Self {
            error: format!("{error:#}"),
            read_at: None,
        }
    }
}

/// Runs what comes before the checks of a start: the project's start
/// condition, `--at`, the setup and the waits, up to the first that does not
/// come out.
fn await_play(
    args: &StartStopPlayArgs,
    result: &mut Value,
    fixture: Option<&PlayFixture>,
    place: Option<&Path>,
    has_client: bool,
) -> std::result::Result<(), Unmet> {
    if let Some(error) = result
        .as_object_mut()
        .and_then(|result| result.remove("readyError"))
    {
        return Err(anyhow!("{}", error.as_str().unwrap_or_default()).into());
    }
    let without_client = matches!(result["mode"].as_str(), Some("run" | "server"));
    if let Some(condition) = place
        .filter(|_| !args.plain && !args.no_ready && !args.remember)
        .and_then(start_condition)
        .filter(|condition| !without_client || condition_client(condition).is_none())
    {
        let request = json!({ "condition": condition, "server": true });
        let mut wait = play_wait(request, result, args).context(START_CONDITION_FILE)?;
        // One that held leaves nothing behind.
        if wait["ok"] != true {
            wait["note"] = json!(format!(
                "this is the project's start condition, `{}`; --plain starts without it, and deleting {START_CONDITION_FILE} drops it",
                one_line(&condition)
            ));
            attach_play_wait(result, "startCondition", START_CONDITION_FILE, wait)?;
        }
    }
    if let Some(target) = args.at.as_deref() {
        result["at"] =
            stand_player_at(target, result, args).with_context(|| format!("--at {target}"))?;
    }
    if let Some(fixture) = fixture {
        fixture.run(args, result, false)?;
    }
    await_play_conditions(result, args)?;
    if let Some(text) = args.until_console.as_deref() {
        await_console_text(text, result, place, has_client, args)?;
    }
    Ok(())
}

/// One wait of a play start, in the session it started.
fn play_wait(mut parameters: Value, result: &Value, args: &StartStopPlayArgs) -> Result<Value> {
    parameters["timeout"] = json!(args.until_timeout);
    parameters["interval"] = json!(0.1);
    parameters["editRuntimeId"] = result["editRuntimeId"].clone();
    parameters["bridgeWaitSeconds"] = json!(args.bridge.wait_seconds);
    parameters["bridgePorts"] = json!(args.bridge.ports);
    parameters["pushed"] = json!(args.push.as_deref().unwrap_or_default());
    daemon_control_request(op::WAIT, None, parameters, false)
}

fn read_consoles(args: &StartStopPlayArgs, has_client: bool, result: &mut Value) {
    let Some(limit) = args.console else {
        return;
    };
    let _heard = crate::daemon::hears(true);
    result["console"] = play_console_entries("server", limit, args);
    if has_client {
        result["clientConsole"] = play_console_entries("client", limit, args);
    }
}

/// Whether `--result` was read by the wait itself: with --until alone in that
/// one's own runner, as it ended. A client condition or chunk before it moves
/// the reading behind that one.
fn is_read_in_wait(args: &StartStopPlayArgs) -> bool {
    args.until.is_some()
        && args.client_until.is_none()
        && !until_runs_on_client(args)
        && !client_acts_first(args)
}

fn client_acts_first(args: &StartStopPlayArgs) -> bool {
    let result = args.result.as_ref();
    result.is_some_and(|result| {
        let client = args.client_result.as_ref();
        client.is_some_and(|client| client.runs_before(result))
    })
}

fn reads_after_waits(args: &StartStopPlayArgs) -> bool {
    args.result.is_some()
        || args.client_result.is_some()
        || !args.screen.read.is_empty()
        || args.shot.is_some()
        || args.console.is_some()
}

fn remember_condition(place: &Path, args: &StartStopPlayArgs, held: bool) -> Value {
    let condition = args.until.as_deref().filter(|_| held);
    let kept = condition
        .context("--until did not hold")
        .and_then(|condition| start_memory::keep_start_condition(place, condition));
    json!(match kept {
        Ok(()) => format!(
            "{START_CONDITION_FILE}: every start and test waits for it first; --plain starts without"
        ),
        Err(error) => format!("nothing: {error:#}"),
    })
}

/// Ends the session, so the game saves, starts it again as it was and answers
/// the --rejoin chunk there. `args` keep only what that second visit needs.
fn rejoin(
    code: Chunk,
    args: &mut StartStopPlayArgs,
    result: &mut Value,
    stop_parameters: &Value,
    place: Option<&Path>,
    has_client: bool,
) -> Result<()> {
    anyhow::ensure!(
        result["alreadyRunning"] != true,
        "this session ran before, so it was not ended; `rbx test -r` with the same options starts its own"
    );
    if let Some(errors) = play_errors_to_report(args, result) {
        result["consoleErrors"] = errors;
    }
    let mut stop = stop_parameters.clone();
    stop["restart"] = json!(true);
    stop["ownedLaunch"] = result["launchNonce"].clone();
    let stopped = stop_play(stop)?;
    let start = json!({
        "restart": true,
        "blockHttp": args.block_http,
        "net": args.net,
        "pf": args.pf,
        "trial": args.trial,
        "coverSeconds": args.cover_seconds,
        "sessionDevice": stopped["sessionDevice"],
        "bridgeWaitSeconds": args.bridge.wait_seconds,
        "bridgePorts": args.bridge.ports,
    });
    let mut again = daemon_control_request(op::PLAY_START, None, start, false)?;
    for key in ["launchNonce", "editRuntimeId"] {
        result[key] = again[key].clone();
    }
    args.push = None;
    args.client_result = None;
    args.shot = None;
    args.screen = Default::default();
    args.result = Some(code);
    let unmet = await_play(args, &mut again, None, place, has_client).err();
    if unmet.is_none() {
        run_checks(args, &mut again, has_client, args.until_timeout);
    }
    if again.get("result").is_some() {
        result["rejoined"] = again["result"].take();
    }
    let error = unmet.map(|unmet| unmet.error);
    match error.or_else(|| again["error"].as_str().map(str::to_string)) {
        Some(error) => bail!("{error}"),
        None => Ok(()),
    }
}

fn check_play_start(
    mut args: StartStopPlayArgs,
    mut result: Value,
    fixture: Option<PlayFixture>,
    stop_parameters: Value,
    place: Option<&Path>,
) -> Result<()> {
    let waits_began = Instant::now();
    // Ordinary Play has one client; its console answers the client-side
    // half of the same check without a second session.
    let has_client = result
        .get("clients")
        .and_then(Value::as_array)
        .is_some_and(|clients| !clients.is_empty())
        && !matches!(
            result["mode"].as_str().or(args.mode.as_deref()),
            Some("run" | "server")
        );
    let fixture = fixture.as_ref();
    let unmet = await_play(&args, &mut result, fixture, place, has_client).err();
    if let Some(unmet) = &unmet {
        fail(&mut result, &unmet.error);
    }
    if args.join {
        let join = monitor::end_join(&args.bridge, unmet.is_none());
        result["join"] = match join {
            _ if result["alreadyRunning"] == true => {
                json!("This Play ran before, so nobody joined: `rbx play -r --join`")
            }
            _ if !matches!(result["mode"].as_str(), None | Some("play")) => {
                json!(JOINS_ORDINARY_PLAY)
            }
            Ok(join) => join,
            Err(error) => json!(format!("not measured: {error:#}")),
        };
    }
    if !args.no_ready
        && result["device"].is_object()
        && !matches!(result["mode"].as_str(), Some("run" | "server"))
    {
        let device = device::running(&args, &result["device"]);
        result["device"] = device;
    }
    let read_at = unmet.as_ref().map(|unmet| unmet.read_at);
    if read_at != Some(None) {
        let left = result_run_seconds(args.until_timeout, waits_began.elapsed().as_secs_f64());
        run_checks(&args, &mut result, has_client, left);
        if let Some(read_at) = read_at.flatten().filter(|_| reads_after_waits(&args)) {
            result["readAt"] = json!(read_at);
        }
    }
    read_consoles(&args, has_client, &mut result);
    let describes =
        has_client && !args.stop && !args.no_ready && (unmet.is_some() || !args.stop_after);
    let ends_later = args.rejoin.is_some() || args.stop_after || args.stop_on_failure;
    let started = result.clone();
    // Each question takes a frame of the game, so both go out together.
    let (ended, errors) = thread::scope(|scope| {
        let errors = (describes && !ends_later && reports_errors(&args, &started))
            .then(|| scope.spawn(for_request(|| collect_play_console_errors(&args, &started))));
        let ended = describes.then(|| describe_players(&mut result, &args));
        let errors = errors.map(|errors| errors.join().expect("a question does not panic"));
        (ended.flatten(), errors)
    });
    let errors = errors.filter(|_| ended.is_none());
    if let Some(ended) = ended {
        if result["alreadyRunning"] == true {
            return start_stop_play_command(args);
        }
        if unmet.is_none() {
            result["clients"] = json!([]);
            fail(&mut result, &ended);
        }
    }
    let mut fixture = fixture;
    if let Some(code) = args.rejoin.take().filter(|_| result["ok"] != false) {
        finish_fixture(fixture.take(), &args, &mut result);
        let visit = rejoin(
            code,
            &mut args,
            &mut result,
            &stop_parameters,
            place,
            has_client,
        );
        if let Err(error) = visit {
            fail(&mut result, &format!("--rejoin: {error:#}"));
        }
    }
    if args.remember
        && let Some(place) = place
    {
        result["remembered"] = remember_condition(place, &args, unmet.is_none());
    }
    if result["ok"] == false {
        if result["alreadyRunning"] != true && result["fixtureStarted"] == true {
            finish_fixture(fixture, &args, &mut result);
        }
        if args.stop_on_failure {
            stop_play_with_errors(&mut result, &args, stop_parameters);
        } else if args.stop_after {
            // A check that failed leaves the session up for a look at it, so
            // a requested stop is reported as not done.
            result["stopped"] = json!(false);
        }
    } else if args.stop_after {
        finish_fixture(fixture, &args, &mut result);
        stop_play_with_errors(&mut result, &args, stop_parameters);
    } else if fixture.is_some_and(|fixture| fixture.teardown.is_some() || fixture.verify.is_some())
    {
        result["fixture"]["pending"] = json!(true);
        result["fixture"]["teardown"] = json!(
            "pending: the setup stays while the session runs; `rbx play -x --fixture FILE` (or `--teardown LUAU`) runs teardown and verify, then stops"
        );
    }
    let failed = result["ok"] == false;
    print_play_result(result, &args, errors)?;
    if failed {
        return Err(ReportedFailure.into());
    }
    Ok(())
}

/// When the readings of an unmet wait were taken.
fn unmet_read_at(wait: &Value) -> &'static str {
    if wait["timedOut"] == true {
        "timeout"
    } else {
        "error"
    }
}

/// What a client did in its chunk gets this long to reach the server and be
/// handled there before the server's chunk reads.
const CLIENT_ACT_TIME: Duration = Duration::from_millis(300);

/// Runs the checks a start was given and adds what they read; each chunk may
/// run for `seconds`.
fn run_checks(args: &StartStopPlayArgs, result: &mut Value, has_client: bool, seconds: f64) {
    let look = |asked: &ScreenReadArgs, result: &mut Value| {
        let mut request = asked.request(json!(1));
        request["bridgeWaitSeconds"] = json!(args.bridge.wait_seconds);
        request["bridgePorts"] = json!(args.bridge.ports);
        match daemon_control_request(op::UI, None, request, false) {
            Err(error) if !asked.read.is_empty() => fail(result, &format!("--read: {error:#}")),
            screen => add_screen(result, screen, asked),
        }
    };
    let server = args.result.as_deref().filter(|_| !is_read_in_wait(args));
    let mut chunks = [
        ("server", server),
        ("client", args.client_result.as_deref()),
    ];
    if client_acts_first(args) {
        chunks.reverse();
    }
    for (index, (side, code)) in chunks.into_iter().enumerate() {
        let Some(code) = code else { continue };
        if side == "client" && has_client && !args.screen.no_settle {
            look(&ScreenReadArgs::default(), result);
        } else if index > 0 {
            thread::sleep(CLIENT_ACT_TIME);
        }
        evaluate_after_wait(code, side, seconds, result, args);
    }
    if has_client && !args.screen.read.is_empty() {
        look(&args.screen, result);
    }
    if let Some(path) = &args.shot {
        match capture_play_shot(path.clone(), has_client, args) {
            Ok(shot) => result["shot"] = shot,
            Err(error) => fail(result, &format!("--shot: {error:#}")),
        }
    }
}

/// How the session of a player who no longer answers ended, if it did.
fn ended_meanwhile(args: &StartStopPlayArgs) -> Option<String> {
    let gone = Instant::now();
    loop {
        let session = probe(args).ok()?;
        if let Some(ended) = session["ended"].as_str() {
            return Some(ended.to_string());
        }
        if gone.elapsed() >= PLAY_END {
            return None;
        }
        thread::sleep(PLAY_POLL);
    }
}

/// Adds a line per player of where he stands and what he has (`ready`), and
/// `screen`: the menu or cover between the first one and the game, or a hidden
/// HUD, unless `notReady` names the cover. Another player's line says so when
/// his differs. Of a session that is over by then it returns how it ended.
fn describe_players(result: &mut Value, args: &StartStopPlayArgs) -> Option<String> {
    let clients = result["clients"].as_array().into_iter().flatten();
    let mut players = clients
        .filter(|client| client["role"] == BRIDGE_ROLE_PLAY_CLIENT)
        .map(|client| client["playerName"].as_str().unwrap_or("1").to_string())
        .collect::<Vec<_>>();
    players.sort();
    if players.is_empty() {
        players.push("1".to_string());
    }
    let mut lines = Vec::new();
    for (index, player) in players.iter().enumerate() {
        let listing = daemon_control_request(
            op::UI,
            None,
            json!({
                "player": player,
                "limit": 1,
                "includeOffscreen": true,
                "include": ["screen", "player"],
                "bridgeWaitSeconds": 1.0,
                "bridgePorts": args.bridge.ports,
            }),
            false,
        );
        let mut listing = match listing {
            Ok(listing) => listing,
            Err(error) => match ended_meanwhile(args) {
                Some(ended) => return Some(ended),
                None => json!({ "player": format!("{player} does not answer: {error:#}") }),
            },
        };
        let screen = listing["screen"].take();
        let named = result["notReady"].as_str();
        let named = named.is_some_and(|reason| reason.contains("covers the screen"));
        if index == 0 && !named && result["screen"].is_null() && screen.is_string() {
            result["screen"] = screen;
        } else if index > 0
            && screen != result["screen"]
            && let (Some(line), Some(screen)) = (listing["player"].as_str(), screen.as_str())
        {
            listing["player"] = json!(format!("{line}; {screen}"));
        }
        if listing["player"].is_string() {
            lines.push(listing["player"].take());
        }
    }
    if !lines.is_empty() {
        result["ready"] = json!(lines);
    }
    None
}

fn push_arguments(args: &StartStopPlayArgs) -> crate::cli::PushEditorChangesArgs {
    let mut push = crate::cli::PushEditorChangesArgs::new(
        crate::cli::ProjectSourceArgs::current(),
        args.bridge.clone(),
    );
    push.paths = args.push.clone().unwrap_or_default();
    push.yes = push.paths.is_empty() || crate::app::output::global_yes();
    push.verify_sources = true;
    push
}

fn push_before_play(args: &StartStopPlayArgs) -> Result<Option<Value>> {
    if args.push.is_none() {
        return Ok(None);
    }
    let push = crate::editor::sync::push_checked_result(push_arguments(args))?;
    if let Some(refusal) = play_push_refusal(&push) {
        print_json_result(&refusal, false)?;
    }
    Ok(Some(push))
}

fn play_push_refusal(push: &Value) -> Option<Value> {
    let error = if push["heldForReview"] == true {
        "The push was not applied and waits for approval. Play did not start."
    } else if push["ok"] == false || push["verified"] == false {
        "Push incomplete. Play did not start."
    } else {
        return None;
    };
    Some(json!({ "ok": false, "error": error, "push": push }))
}

fn capture_play_shot(
    path: Option<PathBuf>,
    has_client: bool,
    args: &StartStopPlayArgs,
) -> Result<Value> {
    daemon_control_request(
        op::SHOT,
        None,
        json!({
            "output": path.map(absolute_from_cwd),
            "client": has_client,
            "noSettle": args.screen.no_settle,
            "bridgeWaitSeconds": args.bridge.wait_seconds,
            "bridgePorts": args.bridge.ports,
        }),
        false,
    )
}

/// The console errors of a session that the caller has not heard of yet, with
/// the most frequent of the others under `earlierErrors`.
/// They also tell which scripts wait for a child that can never come, or in a
/// start that failed for any that is missing.
fn play_errors_to_report(args: &StartStopPlayArgs, result: &mut Value) -> Option<Value> {
    let errors = collect_play_console_errors(args, result);
    errors_to_report(args, result, errors)
}

fn errors_to_report(
    args: &StartStopPlayArgs,
    result: &mut Value,
    mut errors: Value,
) -> Option<Value> {
    let take = |side: &mut Value| {
        let earlier = side.as_object_mut()?.remove("earlierErrors")?;
        earlier.as_u64()
    };
    if !args.errors {
        console::drop_chat_start(&mut errors);
    }
    let sides = errors.as_object_mut().into_iter();
    let earlier = sides
        .flat_map(|sides| sides.values_mut())
        .map(|side| match side {
            Value::Array(clients) => clients.iter_mut().filter_map(take).sum(),
            side => take(side).unwrap_or_default(),
        })
        .sum::<u64>();
    if earlier > 0 {
        result["earlierErrors"] = json!(earlier);
    }
    (args.errors || console_errors_has_entries(&errors)).then_some(errors)
}

fn stop_play(parameters: Value) -> Result<Value> {
    let _heard = crate::daemon::hears(true);
    daemon_control_request(op::PLAY_STOP, None, parameters, false)
}

/// Puts how the session of `stop` closed into the `result` of what stopped it.
fn take_closing(result: &mut Value, stop: &Value) {
    for field in ["waitedFor", "closeErrors"] {
        if let Some(value) = stop.get(field) {
            result[field] = value.clone();
        }
    }
}

fn stop_play_with_errors(result: &mut Value, args: &StartStopPlayArgs, mut stop_parameters: Value) {
    if result["alreadyRunning"] == true {
        result["stopped"] = json!(false);
        return;
    }
    stop_parameters["ownedLaunch"] = result["launchNonce"].clone();
    if let Some(mut errors) = play_errors_to_report(args, result) {
        // The first visit of --rejoin had errors of its own.
        for entries in ["/server/entries", "/clients/0/entries"] {
            let earlier = result["consoleErrors"].pointer_mut(entries);
            if let (Some(Value::Array(earlier)), Some(Value::Array(later))) =
                (earlier, errors.pointer_mut(entries))
            {
                earlier.append(later);
                std::mem::swap(earlier, later);
            }
        }
        result["consoleErrors"] = errors;
    }
    result["stopped"] = match stop_play(stop_parameters) {
        Ok(stop) => {
            for field in ["deviceError", "saves"] {
                if let Some(value) = stop.get(field).filter(|value| !value.is_null()) {
                    result[field] = value.clone();
                }
            }
            take_closing(result, &stop);
            json!(stop.get("ok") == Some(&Value::Bool(true)))
        }
        Err(error) => json!({ "error": format!("{error:#}") }),
    };
}

fn console_errors_has_entries(errors: &Value) -> bool {
    let side_has = |side: &Value| {
        side.get("entries")
            .and_then(Value::as_array)
            .is_some_and(|entries| !entries.is_empty())
    };
    if errors.get("server").is_some_and(side_has) {
        return true;
    }
    errors
        .get("clients")
        .and_then(Value::as_array)
        .is_some_and(|clients| clients.iter().any(side_has))
}

fn collect_play_console_errors(args: &StartStopPlayArgs, result: &Value) -> Value {
    let _heard = crate::daemon::hears(true);
    let waits = match result["ok"] == false {
        true => console::STALLS,
        false => console::STUCK,
    };
    match daemon_control_request(
        op::CONSOLE,
        None,
        json!({
            "limit": 50,
            "sinceSeq": 0,
            "fromOldest": false,
            "clear": false,
            "client": false,
            "server": false,
            "all": true,
            "untold": true,
            "level": ["error", waits],
            "bridgeWaitSeconds": args.bridge.wait_seconds,
            "bridgePorts": args.bridge.ports,
        }),
        false,
    ) {
        Ok(value) => value,
        Err(error) => json!({ "error": format!("{error:#}") }),
    }
}

/// Checks the wait and result options of a play start before anything runs:
/// each is a Luau expression or chunk, a result has a wait to follow, and a
/// client condition has a client to run on.
fn validate_play_waits(args: &StartStopPlayArgs) -> Result<()> {
    for condition in [args.until.as_deref(), args.client_until.as_deref()]
        .into_iter()
        .flatten()
    {
        check_condition(condition)?;
    }
    for result in [args.result.as_deref(), args.client_result.as_deref()]
        .into_iter()
        .flatten()
    {
        wait_result_body(result)?;
    }
    if args.client_until.is_some() && matches!(args.mode.as_deref(), Some("run" | "server")) {
        bail!("--client-until waits on a client, and --mode run and server have none");
    }
    if args
        .until
        .as_deref()
        .is_some_and(|until| !screen_condition(until) && condition_client(until).is_some())
        && matches!(args.mode.as_deref(), Some("run" | "server"))
    {
        bail!("--until reads what a client shows, and --mode run and server have none");
    }
    if (args.client_result.is_some() || !args.screen.read.is_empty())
        && matches!(args.mode.as_deref(), Some("run" | "server"))
    {
        bail!("--client and --read run on a client, and --mode run and server have none");
    }
    Ok(())
}

fn until_runs_on_client(args: &StartStopPlayArgs) -> bool {
    args.until.as_deref().and_then(condition_client).is_some()
}

/// Runs the `--until` wait on the server, or on the client its condition
/// belongs to, then the `--client-until` wait on the first client, each for
/// up to `-t` seconds, and records them on the start result as `until` and
/// `clientUntil`.
fn await_play_conditions(
    result: &mut Value,
    args: &StartStopPlayArgs,
) -> std::result::Result<(), Unmet> {
    if let Some(condition) = args.until.as_deref() {
        // Without a client there is no screen a path could be on.
        let condition = match result["mode"].as_str().or(args.mode.as_deref()) {
            Some("run" | "server") if screen_condition(condition) => format!("({condition})"),
            _ => condition.to_string(),
        };
        let result_in_wait = args.result.as_deref().filter(|_| is_read_in_wait(args));
        let request = json!({
            "condition": condition,
            "result": result_in_wait,
            "server": true,
        });
        let mut wait = play_wait(request, result, args).map_err(|error| {
            // The chunk runs in the wait's runner, whose time it used up.
            let error = format!("{error:#}");
            let in_chunk =
                result_in_wait.is_some() && error.contains("Luau runner timed out after");
            anyhow!(if in_chunk {
                format!("--server: {}", failed_chunk(&error, false, result, args))
            } else {
                format!("--until: {error}")
            })
        })?;
        if wait["conditionMet"] == true {
            let error = wait["error"].as_str().unwrap_or_default();
            let error = failed_chunk(error, false, result, args);
            fail(result, &format!("--server: {error}"));
            wait["ok"] = json!(true);
        }
        attach_play_wait(result, "until", "--until", wait)?;
    }
    if let Some(condition) = args.client_until.as_deref() {
        let request = json!({
            "condition": condition,
            "client": true,
            "player": 1,
        });
        let wait = play_wait(request, result, args).context("--client-until")?;
        attach_play_wait(result, "clientUntil", "--client-until", wait)?;
    }
    Ok(())
}

/// The error of a failed `--result` or `--client-result` chunk, with how to
/// run it again: in the session it ran in, unless the command ends that.
fn failed_chunk(error: &str, client: bool, result: &Value, args: &StartStopPlayArgs) -> String {
    let ends = args.stop_on_failure && result["alreadyRunning"] != true;
    crate::app::output::failed_play_result_error(error, client, ends)
}

/// Seconds a `--result` or `--client-result` chunk may run: what the waits
/// left of `-t`, never less than a plain Luau run gets.
fn result_run_seconds(budget: f64, waited: f64) -> f64 {
    (budget - waited).max(DEFAULT_LUAU_TIMEOUT_SECONDS)
}

/// The last `limit` entries of the play server's or the first client's
/// console, folded; `{ "error" }` when the console could not be read.
fn play_console_entries(side: &str, limit: u64, args: &StartStopPlayArgs) -> Value {
    let console = daemon_control_request(
        op::CONSOLE,
        None,
        json!({
            "limit": limit,
            "sinceSeq": 0,
            "fromOldest": false,
            "clear": false,
            side: true,
            "bridgeWaitSeconds": args.bridge.wait_seconds,
            "bridgePorts": args.bridge.ports,
        }),
        false,
    );
    match console {
        Ok(mut console) => {
            console::compact_console_entries(&mut console);
            let mut entries = console
                .get("entries")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            console::fold_play_console(&mut entries);
            Value::Array(entries)
        }
        Err(error) => json!({ "error": format!("{error:#}") }),
    }
}

/// Polls the server console, and the client's when the session has one,
/// until a line contains `text` or `-t` seconds pass; the `untilConsole`
/// record of the start result.
fn await_console_text(
    text: &str,
    result: &mut Value,
    place: Option<&Path>,
    has_client: bool,
    args: &StartStopPlayArgs,
) -> std::result::Result<(), Unmet> {
    let started = Instant::now();
    let mut skipped = 0.0;
    let sides = if has_client {
        &["server", "client"][..]
    } else {
        &["server"]
    };
    let pushed = args.push.iter().flatten().cloned();
    let pushed = PushedScripts::new(place.unwrap_or(Path::new("")), pushed);
    let mut watch = pushed::Watch::default();
    let matched = loop {
        let mut found = None;
        for (index, side) in sides.iter().enumerate() {
            let entries = play_console_entries(side, 200, args);
            let entries = entries.as_array().map_or(&[][..], Vec::as_slice);
            watch.read(&pushed, index, entries);
            let has_text = |entry: &&Value| {
                entry["message"]
                    .as_str()
                    .is_some_and(|line| line.contains(text))
            };
            let entry = entries.iter().find(has_text);
            found = found.or_else(|| Some((*side, entry?.clone())));
        }
        let waited = started.elapsed().as_secs_f64() + skipped;
        if found.is_some() || watch.ended() || waited >= args.until_timeout {
            break found;
        }
        let asked = Instant::now();
        let passed = fixed_wait_result("100ms", 0.1, &args.bridge)["waitedSeconds"].as_f64();
        skipped += (passed.unwrap_or_default() - asked.elapsed().as_secs_f64()).max(0.0);
    };
    let seconds = ((started.elapsed().as_secs_f64() + skipped) * 10.0).round() / 10.0;
    if let Some((side, entry)) = matched {
        result["untilConsole"] = json!({
            "text": text,
            "matched": true,
            "side": side,
            "seconds": seconds,
            "entry": entry,
        });
        return Ok(());
    }
    let ended = watch.ended();
    result["untilConsole"] =
        json!({ "text": text, "matched": false, "timedOut": !ended, "seconds": seconds });
    let mut error = format!("--until-console: no console line contained {text:?} in {seconds} s");
    if let Some(said) = watch.said() {
        error = format!("{error}; {said}");
    }
    Err(Unmet {
        error,
        read_at: Some(if ended { "error" } else { "timeout" }),
    })
}

fn reports_errors(args: &StartStopPlayArgs, result: &Value) -> bool {
    !args.stop
        && result["stopped"] != true
        && result.get("console").is_none()
        && (result["launchNonce"].is_string() || result["alreadyRunning"] == true)
}

/// Prints a Play result with its console `errors`, which it asks for unless they
/// are known. Text mode keeps the decision fields on one JSON line and prints
/// the consoles the result carries as text after it.
fn print_play_result(
    mut result: Value,
    args: &StartStopPlayArgs,
    errors: Option<Value>,
) -> Result<()> {
    if reports_errors(args, &result)
        && let errors = errors.unwrap_or_else(|| collect_play_console_errors(args, &result))
        && let Some(errors) = errors_to_report(args, &mut result, errors)
    {
        result["consoleErrors"] = errors;
    }
    if !crate::app::output::compact_text_output() {
        return print_json_output(&result, false);
    }
    let named_players = args.players.is_some() || args.restart && result["mode"] == "multi";
    compact_play_result(&mut result, named_players);
    let consoles = take_play_consoles(&mut result);
    print_json_output(&result, false)?;
    if !consoles.is_empty() {
        crate::app::output::write_stdout(format_args!("{}", consoles.join("\n")));
    }
    Ok(())
}

/// Moves the `console` and `clientConsole` entries out of a Play result and
/// returns them as text: a `server console:` or `client console:` label, then
/// one line per distinct message. A console that could not be read stays in
/// the result with its error.
fn take_play_consoles(result: &mut Value) -> Vec<String> {
    let mut lines = Vec::new();
    let ended = result["stopped"] == true;
    let Some(map) = result.as_object_mut() else {
        return lines;
    };
    for (key, label) in [
        ("console", "server console:"),
        ("clientConsole", "client console:"),
    ] {
        if !map.get(key).is_some_and(Value::is_array) {
            continue;
        }
        let Some(Value::Array(entries)) = map.remove(key) else {
            continue;
        };
        if entries.is_empty() {
            lines.push(format!("{label} empty"));
        } else {
            lines.push(label.to_string());
            lines.extend(console::play_console_lines(&entries, usize::MAX).text);
        }
    }
    if map
        .get("consoleErrors")
        .and_then(Value::as_object)
        .is_some_and(|obj| obj.contains_key("server"))
        && let Some(errors) = map.remove("consoleErrors")
    {
        let text = console::format_all_console_text(
            &errors,
            match ended {
                true => console::Rest::Gone,
                false => console::Rest::Listed,
            },
        );
        if !text.is_empty() {
            lines.push(text);
        }
    }
    if let Some(Value::Array(mut errors)) = map.remove("closeErrors") {
        // One that comes with every frame came once more.
        let told = lines.join("\n");
        errors.retain(|error| !told.contains(error["message"].as_str().unwrap_or_default()));
        if !errors.is_empty() {
            let mut closing = console::ConsoleLines::default();
            let side = json!({ "entries": errors });
            console::append_side(&mut closing, "while the game closed:", &side, usize::MAX);
            lines.extend(closing.text);
        }
    }
    lines
}

/// What a chunk returned, as one value: several of them are a list.
pub(crate) fn returned_value(run: &Value) -> Value {
    match run["results"].as_array().map(Vec::as_slice) {
        Some([value]) => value.clone(),
        Some(values @ [_, ..]) => json!(values),
        _ => Value::Null,
    }
}

/// Puts what a chunk returned into `result`, with what it says about its frames.
pub(crate) fn put_returned(result: &mut Value, key: &str, run: &Value) {
    result[key] = returned_value(run);
    add_held(result, &run["held"]);
}

fn add_held(result: &mut Value, held: &Value) {
    if held.is_string() {
        result["held"] = held.clone();
    }
}

/// Evaluates `--result` or `--client-result` once the waits hold, on the
/// server or on the first client, for up to `timeout` seconds, and adds the
/// value to the start result.
fn evaluate_after_wait(
    code: &str,
    side: &str,
    timeout: f64,
    result: &mut Value,
    args: &StartStopPlayArgs,
) {
    let client = side == "client";
    let (key, option) = if client {
        ("clientResult", "--client")
    } else {
        ("result", "--server")
    };
    let run = wait_result_body(code).and_then(|code| {
        let parameters = result_chunk_parameters(&code, side, timeout, args);
        daemon_control_request(op::LUAU, None, parameters, false)
    });
    match run {
        Ok(run) => put_returned(result, key, &run),
        Err(error) => {
            let error = failed_chunk(&format!("{error:#}"), client, result, args);
            fail(result, &format!("{option}: {error}"));
        }
    }
}

/// The Luau request of a `--result` or `--client-result` chunk. It is not a
/// user-issued run: its runner ends with the chunk.
fn result_chunk_parameters(
    code: &str,
    side: &str,
    timeout: f64,
    args: &StartStopPlayArgs,
) -> Value {
    let mut parameters = json!({
        "code": code,
        "timeout": timeout,
        "bridgeWaitSeconds": args.bridge.wait_seconds,
        "bridgePorts": args.bridge.ports,
    });
    if side == "client" {
        parameters["client"] = json!(true);
        parameters["player"] = json!(1);
    } else {
        parameters["server"] = json!(true);
    }
    parameters
}

/// Runs `--at` on the play server, once the first player's character exists;
/// what `stand` tells of the place he got is the `at` field of the start result.
fn stand_player_at(target: &str, result: &Value, args: &StartStopPlayArgs) -> Result<Value> {
    let mut parameters = result_chunk_parameters(&stand_player_code(target)?, "server", 60.0, args);
    parameters["editRuntimeId"] = result["editRuntimeId"].clone();
    let run = daemon_control_request(op::LUAU, None, parameters, false)?;
    let placed = returned_value(&run);
    match placed
        .as_str()
        .and_then(|text| text.strip_prefix("error: "))
    {
        Some(error) => bail!("{error}"),
        None => Ok(placed),
    }
}

/// Server Luau for `--at`. A path that is not there names the places that have
/// its last name, in the words of a failed read, which the daemon goes on to
/// explain. A player the game took elsewhere before he touched the target was
/// not placed.
fn stand_player_code(target: &str) -> Result<String> {
    let position = target
        .split(',')
        .map(|part| part.trim().parse::<f64>())
        .collect::<std::result::Result<Vec<_>, _>>()
        .ok()
        .filter(|parts| parts.len() == 3);
    let spot = match position {
        Some(at) => format!("local spot = Vector3.new({}, {}, {})", at[0], at[1], at[2]),
        None => {
            let mut segments = crate::bytecode::parse_path_segments(target)?;
            if let Some(first) = segments.first_mut().filter(|first| *first == "workspace") {
                *first = "Workspace".to_string();
            }
            format!(
                "local names = {}
local spot = if game:FindFirstChild(names[1]) then game else workspace
for _, name in names do
    local child = spot:FindFirstChild(name)
    local base, nth = string.match(name, '^(.+)%[(%d+)%]$')
    for _, item in if child then {{}} else spot:GetChildren() do
        nth = if item.Name == base then nth - 1 else nth
        child = child or if nth == 0 then item else nil
    end
    if child == nil then
        local last, alike = string.lower(names[#names]), {{}}
        for _, item in workspace:GetDescendants() do
            if #alike < 5 and item:IsA('PVInstance') and string.find(string.lower(item.Name), last, 1, true) then
                table.insert(alike, item:GetFullName())
            end
        end
        local found = if #alike > 0 then `; there is {{table.concat(alike, ', ')}}` else ''
        return `error: {{name}} is not a valid member of {{spot.ClassName}} \"{{spot:GetFullName()}}\"{{found}}`
    end
    spot = child
end",
                crate::bytecode::edit::luau_string_list(&segments),
            )
        }
    };
    Ok(format!(
        "till(function() return me.Character and me.Character:FindFirstChild('HumanoidRootPart') end, 30)
{spot}
local stood, placed = pcall(stand, me, spot)
if not stood then
    return `error: {{placed}}`
end
local away = placed.died and `died {{placed.died}}` or placed.moved and `was moved {{placed.moved}}` or placed.gone
if away and not placed.touched then
    return `error: {{me.Name}} did not stay there: {{away}}`
end
return placed"
    ))
}

/// Before a restart, gives Live Sync up to 30 s to apply the file edits it
/// deferred while Play ran; `None` when Live Sync is not running.
fn settle_live_sync_before_restart(args: &StartStopPlayArgs) -> Option<Value> {
    let status = daemon_control_request(
        op::LIVE_STATUS,
        None,
        json!({
            "settleWaitSeconds": 30.0,
            "bridgeWaitSeconds": args.bridge.wait_seconds,
            "bridgePorts": args.bridge.ports,
        }),
        false,
    )
    .ok()?;
    let running = status
        .get("daemon")
        .and_then(|daemon| daemon.get("running"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !running {
        return None;
    }
    Some(json!({
        "pendingChanges": status.get("pendingChanges").cloned().unwrap_or(json!(0)),
        "settled": status
            .get("daemon")
            .and_then(|daemon| daemon.get("settled"))
            .cloned()
            .unwrap_or(json!(true)),
    }))
}

/// Adds a wait's record to a Play start result under `key`, and what it read
/// beside the launch fields: the typed `--result` observation, the `screen`
/// note and where it ran. Why a wait ended unmet is the start's error, under
/// the name of its `option`.
fn attach_play_wait(
    result: &mut Value,
    key: &str,
    option: &str,
    mut wait: Value,
) -> std::result::Result<(), Unmet> {
    let mut take = |field: &str| wait.as_object_mut().and_then(|map| map.remove(field));
    for field in ["result", "screen", "ranOn"] {
        if let Some(read) = take(field) {
            result[field] = read;
        }
    }
    let error = take("error").unwrap_or_default();
    let held = wait["ok"] == true;
    let read_at = Some(unmet_read_at(&wait));
    result[key] = wait;
    if held {
        return Ok(());
    }
    let error = format!("{option}: {}", error.as_str().unwrap_or("it did not hold"));
    Err(Unmet { error, read_at })
}

/// Text mode answers a Play start with the decision fields: how many clients
/// joined, the device and its screen, what `--until` returned, and a server or
/// players that are not ready. The launch identifiers, timings, start attempts
/// and per-client bridge records stay in json mode.
fn compact_play_result(result: &mut Value, named_players: bool) {
    let Some(map) = result.as_object_mut() else {
        return;
    };
    if !crate::is_mcp_child() {
        map.remove("launchNonce");
    }
    // The `ready` lines name the players.
    if map.contains_key("ready") {
        map.remove("clients");
    }
    if let Some(clients) = map.get("clients").and_then(Value::as_array) {
        let value = if named_players {
            json!(
                clients
                    .iter()
                    .filter_map(|client| client.get("playerName").and_then(Value::as_str))
                    .collect::<Vec<_>>()
            )
        } else {
            // The list has the server too, but only players count.
            let players = clients.iter();
            let players = players.filter(|client| client["role"] == BRIDGE_ROLE_PLAY_CLIENT);
            json!(players.count())
        };
        map.insert("clients".to_string(), value);
    }
    // Named clients are the count and the kind of a local server session.
    if named_players && map.get("mode") == Some(&json!("multi")) {
        map.remove("mode");
        if map.remove("players") != Some(json!(1)) {
            map.remove("note");
        }
    }
    // A stop answers with the fact; the engine flags stay in
    // json mode.
    if map.get("action") == Some(&json!("stop")) {
        map.remove("status");
        map.insert("stopped".to_string(), Value::Bool(true));
    }
    for (key, usual) in [
        ("playersReady", json!(true)),
        ("serverReady", json!(true)),
        ("restarted", json!(false)),
        ("mode", json!("play")),
        (
            "appliedPending",
            json!({ "pendingChanges": 0, "settled": true }),
        ),
    ] {
        if map.get(key) == Some(&usual) {
            map.remove(key);
        }
    }
    if let Some(shot) = map.get_mut("shot") {
        compact_input_result(op::SHOT, shot, None);
    }
    for key in [
        "readySeconds",
        "waitedForStudioMs",
        "waitedForSavesMs",
        "retriedAfterMs",
        "retryReason",
        "startAttempts",
        "action",
        "editPid",
        "editRuntimeId",
        "endedLaunchNonce",
        "lastTest",
        "sessionDevice",
        "restoringDevice",
    ] {
        map.remove(key);
    }
    // A start that found a session running, or a stop that found none, answers
    // with the Edit window's controller status.
    for key in [
        "starting",
        "engineRunning",
        "engineStarted",
        "executing",
        "runState",
        "studioTest",
        "lastResult",
    ] {
        map.remove(key);
    }
    for (key, seconds_key) in [
        ("startCondition", "startConditionSeconds"),
        ("until", "untilSeconds"),
        ("clientUntil", "clientUntilSeconds"),
    ] {
        compact_play_wait(map, key, seconds_key);
    }
    for key in ["at", "result", "clientResult", "rejoined"] {
        if let Some(value) = map.get_mut(key) {
            *value = result_text::compact_value(value);
        }
    }
    if let Some(status) = map.get_mut("status").and_then(Value::as_object_mut) {
        status.remove("lastResult");
        status.remove("studioTest");
    }
}

/// A wait of a play start in text mode: one that held becomes its value
/// under `key` and its seconds under `seconds_key`; one that failed keeps its
/// record without the echoed condition.
fn compact_play_wait(map: &mut Map<String, Value>, key: &str, seconds_key: &str) {
    if let Some(wait) = map.get(key)
        && wait.get("ok") == Some(&Value::Bool(true))
        && let Some(value) = wait.get("value").cloned()
    {
        let elapsed = wait.get("elapsedSeconds").and_then(Value::as_f64);
        map.insert(key.to_string(), value);
        if let Some(elapsed) = elapsed {
            map.insert(
                seconds_key.to_string(),
                json!((elapsed * 10.0).round() / 10.0),
            );
        }
    } else if let Some(wait) = map.get_mut(key).and_then(Value::as_object_mut) {
        compact_wait_record(wait);
    }
}

fn kill_orphans_command(args: &StartStopPlayArgs) -> Result<()> {
    let result = daemon_control_request(
        op::STUDIOS,
        None,
        json!({
            "killOrphans": true,
            "place": crate::studio::target::place_filter(),
            "bridgeWaitSeconds": args.bridge.wait_seconds,
            "bridgePorts": args.bridge.ports,
        }),
        false,
    )?;
    print_json_output(&result, false)?;
    if let Some(failed) = result["failed"]
        .as_array()
        .filter(|failed| !failed.is_empty())
    {
        bail!(
            "{} orphaned Studio test process(es) could not be closed",
            failed.len()
        );
    }
    Ok(())
}

pub(crate) fn studio_change_state_command(
    args: StudioChangeStateArgs,
    project: Option<&Path>,
) -> Result<()> {
    let operation = if args.stop {
        op::LIVE_STOP
    } else if args.no_start {
        op::LIVE_STATUS
    } else if args.clear_pending {
        op::DISCARD_PENDING
    } else {
        op::LIVE_START
    };
    studio_change_state_operation_command(args, operation, project)
}

pub(crate) fn studio_change_state_operation_command(
    mut args: StudioChangeStateArgs,
    operation: u16,
    project: Option<&Path>,
) -> Result<()> {
    args.stop = operation == op::LIVE_STOP;
    args.no_start = operation == op::LIVE_STATUS;
    args.clear_pending = operation == op::DISCARD_PENDING;
    if operation == op::LIVE_START {
        args.reset = true;
        args.replace_services = true;
    }
    let has_preference = args.start.prefer.is_some();
    let details = args.start.details;
    let result = daemon_result(
        operation,
        project,
        live_operation_parameters(&args),
        false,
        Some(&args.start.bridge),
    )?;
    finish_studio_change_state_command(operation, has_preference, result, details)
}

/// Runs Live Sync's comparison again, as a plain `rbx lon` does: a review
/// whose differences are gone clears and Live Sync resumes.
pub(crate) fn compare_live_sync_again(project: Option<&Path>) -> Result<Value> {
    let bridge = crate::cli::BridgeConnectionArgs::local(8.0);
    let args = StudioChangeStateArgs {
        reset: true,
        replace_services: true,
        ..LiveStartArgs::plain(bridge, false).into()
    };
    daemon_result(
        op::LIVE_START,
        project,
        live_operation_parameters(&args),
        false,
        Some(&args.start.bridge),
    )
}

fn live_operation_parameters(args: &StudioChangeStateArgs) -> Value {
    json!({
        "services": args.services,
        "reset": args.reset,
        "replaceServices": args.replace_services,
        "ackSeq": args.ack_seq,
        "ackRuntimeSettingsSeq": args.ack_runtime_settings_seq,
        "ackActions": args.ack_actions,
        "ackActionResults": args.ack_action_results,
        "runtimeId": args.runtime_id,
        "suppressSeconds": args.suppress_seconds,
        "eventWaitSeconds": args.event_wait_seconds,
        "settleWaitSeconds": args.start.settle_wait_seconds.map(|seconds| seconds.clamp(0.0, 120.0)),
        "contextBound": args.context_bound,
        "resolveConflictPreference": args.start.prefer,
        "resolveConflicts": args.start.resolve,
        "initialSyncPriority": args.start.initial_sync_priority,
        "initialConflictPreference": args.start.initial_conflict_preference,
        "takeOver": args.start.take_over,
        "compact": !args.start.details,
        "manageFiles": true,
        "bridgeWaitSeconds": args.start.bridge.wait_seconds,
        "bridgePorts": args.start.bridge.ports,
    })
}

/// What a caller does with open conflicts.
const DECIDE_CONFLICTS: &str = "Decide each conflict from its values: `rbx lon --resolve ID=studio|editor` (once per conflict; files = editor), or `rbx lon --prefer studio|editor` for all of them. A run that leaves any conflict open applies nothing and keeps no decision, so repeat earlier --resolve values with new ones. Ask the user only where both sides hold work you cannot account for. `rbx lof`, then a scoped push (-p/-f with -u), leaves the rest of Studio untouched.";

/// The open conflicts a Live Sync result carries, with how many more the
/// compact status left out.
fn open_conflicts(result: &Value) -> Option<(Vec<Value>, u64)> {
    let conflicts = result
        .pointer("/daemon/conflicts")
        .and_then(Value::as_array)
        .filter(|conflicts| !conflicts.is_empty())?;
    let more = result
        .pointer("/daemon/moreConflicts")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Some((conflicts.clone(), more))
}

/// Prints the conflicts that wait for a decision, with what to do next, and
/// fails.
fn report_open_conflicts(error: &str, conflicts: Vec<Value>, more: u64) -> Result<()> {
    let mut next = DECIDE_CONFLICTS.to_string();
    if more > 0 {
        next.push_str(&format!(
            " {more} more conflicts are not shown; `rbx lst --details` lists all."
        ));
    }
    let mut report = json!({
        "ok": false,
        "error": error,
        "next": next,
        "conflicts": conflicts,
    });
    if more > 0 {
        report["moreConflicts"] = json!(more);
    }
    print_json_output(&report, false)?;
    Err(ReportedFailure.into())
}

fn finish_studio_change_state_command(
    operation: u16,
    has_preference: bool,
    mut result: Value,
    details: bool,
) -> Result<()> {
    let failed = result.get("ok").and_then(Value::as_bool) == Some(false);
    let resolution_required = result
        .pointer("/daemon/resolutionRequired")
        .and_then(Value::as_bool)
        == Some(true);
    if failed && resolution_required {
        let error = result
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("Studio and project files changed the same content");
        if operation == op::LIVE_START && has_preference {
            bail!(error.to_string());
        }
        if open_conflicts(&result).is_none() {
            bail!(
                "{error}\nResolve with one:\nrbx lon --prefer studio\nrbx lon --prefer editor\nrbx lof, then push only the paths you need (-p/-f with -u)"
            );
        }
    }
    if failed && let Some((conflicts, more)) = open_conflicts(&result) {
        let error = result
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("Studio and project files changed the same content");
        return report_open_conflicts(error, conflicts, more);
    }
    if failed {
        let error = result
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("Live Sync could not complete the requested operation");
        let differences = result
            .pointer("/daemon/differences")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|line| line.starts_with("push: ") || line.starts_with("pull: "))
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if differences.is_empty() {
            if !details && error.ends_with("Studio and project files differ") {
                bail!("{error}; `rbx lst --details` lists the paths as push:/pull:");
            }
            bail!(error.to_string());
        }
        if details {
            let pulls = differences
                .iter()
                .filter(|line| line.starts_with("pull: "))
                .count();
            bail!(
                "{error}\n{}\nStudio differs on {pulls} pull: path(s), the files on {} push: path(s); `rbx lon --prefer studio` keeps Studio's version, `rbx lon --prefer editor` keeps the files",
                differences.join("\n"),
                differences.len() - pulls
            );
        }
        bail!(
            "{error} ({} paths; `rbx lst --details` lists them as push:/pull:)",
            differences.len()
        );
    }
    if !details {
        if let Some(map) = result.as_object_mut() {
            for key in ["runtimeId", "seq", "snapshotSeq", "runtimeSettingsSeq"] {
                map.remove(key);
            }
        }
        crate::app::output::strip_empty(&mut result);
    }
    trim_quiet_live_status(&mut result);
    print_json_output(&result, false)
}

pub(crate) fn studio_change_state_result(
    args: StudioChangeStateArgs,
    bridge: &BridgeServer,
    runtime_id: &str,
) -> Result<Value> {
    let details = args.start.details;
    let services = parse_services(&args.services)?;
    let action_results: Value = serde_json::from_str(&args.ack_action_results)
        .context("--ack-action-results must be a JSON object")?;
    if !action_results.is_object() {
        bail!("--ack-action-results must be a JSON object");
    }
    let claims = matches!(args.live_sync_lock, Some("acquire" | "takeOver"));
    let ask = |request: &Value| {
        let state = bridge.call_for_runtime_with_timeout(
            "getStudioChangeState",
            request.clone(),
            BridgeTarget::Edit,
            runtime_id,
            None,
        )?;
        ensure_plugin_api_ok(&state)?;
        Ok::<_, anyhow::Error>(state)
    };
    let mut request = json!({
        "services": services,
        "reset": args.reset,
        "replaceServices": args.replace_services,
        // Discarding pending file edits must not forget Studio's own
        // pending changes: they are still pulled afterwards.
        "clearPending": false,
        "start": !args.no_start,
        "stop": args.stop,
        "keepCachedProof": args.stop,
        "retainSeconds": args.stop.then_some(BASELINE_IDLE.as_secs()),
        // The session's last report can still hold an error it had.
        "liveSyncStatus": args.stop.then(crate::automation::live::PluginLiveStatus::default),
        "lazyTracking": !args.no_start && !args.stop,
        "deferNativeTracking": !args.no_start && !args.stop,
        "ackSeq": args.ack_seq,
        "ackRuntimeSettingsSeq": args.ack_runtime_settings_seq,
        "ackEditorActions": args.ack_actions,
        "ackEditorActionResults": action_results,
        "runtimeId": args.runtime_id,
        "suppressSeconds": args.suppress_seconds,
        "waitSeconds": args.event_wait_seconds,
        "contextBound": args.context_bound,
        "compact": !details,
        "liveSyncLock": args.live_sync_lock,
        "sharesWithRojo": args.shares_with_rojo,
        "nativeTerrainRelay": claims,
    });
    let mut result = ask(&request)?;
    if result["nativeTrackingDeferred"] == true {
        crate::automation::reconcile::begin_live_relay(bridge, runtime_id, &services, &result);
        let lock = result["liveSyncLock"].take();
        request["deferNativeTracking"] = json!(false);
        request["liveSyncLock"] = Value::Null;
        result = ask(&request)?;
        result["liveSyncLock"] = lock;
    }
    let begun = claims.then(|| result.clone());
    if args.stop {
        let relay = crate::system::LockRecover::lock_recover(&bridge.live_attribute_relays)
            .remove(runtime_id);
        drop(relay);
    }
    let mut status = if details {
        result
    } else {
        compact_live_status(result)
    };
    if let Some(begun) = begun {
        status["begun"] = begun;
    }
    Ok(status)
}

pub(crate) fn normalize_live_status(mut value: Value) -> Value {
    let error = value
        .pointer("/daemon/error")
        .and_then(Value::as_str)
        .filter(|error| !error.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            (value.pointer("/daemon/settled").and_then(Value::as_bool) == Some(false)).then(|| {
                match value.pointer("/daemon/unsettled").and_then(Value::as_str) {
                    Some(reason) => {
                        format!("Live Sync did not settle before the wait ended: {reason}")
                    }
                    None => {
                        "Live Sync did not finish before the wait ended; inspect rbx lst --details"
                            .to_string()
                    }
                }
            })
        });
    if let Some(error) = error
        && let Some(result) = value.as_object_mut()
    {
        result.insert("ok".into(), Value::Bool(false));
        result.insert("error".into(), Value::String(error));
    }
    value
}

/// The collaborator whose Renium runs Live Sync of this Team Create place,
/// where that is not this session.
fn live_sync_holder(status: &Map<String, Value>) -> Option<String> {
    let lock = status.get("liveSyncLock")?;
    let holder = lock.get("holder").filter(|holder| holder.is_object())?;
    (lock["teamCreate"] == true && lock["held"] != true)
        .then(|| crate::automation::live::live_sync_holder_text(holder))
}

pub(crate) fn compact_live_status(value: Value) -> Value {
    let value = normalize_live_status(value);
    let Some(source) = value.as_object() else {
        return value;
    };
    let mut result = Map::new();
    for key in [
        "busy",
        "role",
        "runtimeId",
        "twoWaySyncEnabled",
        "tracking",
        "trackedServices",
        "onlyCodeMode",
        "seq",
        "snapshotSeq",
        "runtimeSettingsSeq",
        "conflictResolution",
        "dirtyServices",
        "fullSyncServices",
        "liveSyncHolder",
        "olderReniums",
        "retainedPushProof",
        "retainedPushProofLocal",
    ] {
        if let Some(value) = source.get(key) {
            result.insert(key.to_string(), value.clone());
        }
    }

    let mut pending_changes = 0usize;
    for (source_key, count_key) in [
        ("changes", "changeCount"),
        ("propertyChanges", "propertyChangeCount"),
        ("editorActions", "editorActionCount"),
        ("runtimeSettingChanges", "runtimeSettingChangeCount"),
    ] {
        let count = source
            .get(count_key)
            .and_then(Value::as_u64)
            .map(|count| count as usize)
            .or_else(|| {
                source
                    .get(source_key)
                    .and_then(Value::as_array)
                    .map(Vec::len)
            })
            .unwrap_or_default();
        // The last two wait for an editor, not for a sync.
        if matches!(count_key, "changeCount" | "propertyChangeCount") {
            pending_changes += count;
        }
        if count > 0 {
            result.insert(count_key.to_string(), json!(count));
        }
    }
    result.insert("pendingChanges".to_string(), json!(pending_changes));
    if let Some(holder) = live_sync_holder(source) {
        result.insert("liveSyncHolder".to_string(), json!(holder));
    }

    let daemon = source.get("daemon").map(compact_live_daemon_status);
    let mut ok = source.get("ok").and_then(Value::as_bool).unwrap_or(true);
    if let Some(error) = source.get("error") {
        ok = false;
        result.insert("error".to_string(), error.clone());
    }
    result.insert("ok".to_string(), Value::Bool(ok));
    if let Some(daemon) = daemon {
        result.insert("daemon".to_string(), daemon);
    }
    Value::Object(result)
}

fn compact_live_daemon_status(value: &Value) -> Value {
    let Some(source) = value.as_object() else {
        return value.clone();
    };
    let mut result = Map::new();
    for key in [
        "running",
        "mode",
        "resolutionRequired",
        "pullChanges",
        "paused",
        "syncing",
        "settled",
        "pushes",
        "pulls",
        "autoDesyncedPackages",
        "autoDesyncedAtPush",
        "note",
        "error",
        "previousError",
        "terrainObservation",
        "nativeCapture",
        "mootDecisions",
    ] {
        if let Some(value) = source.get(key) {
            result.insert(key.to_string(), value.clone());
        }
    }
    let pending = source
        .get("pendingCount")
        .and_then(Value::as_u64)
        .map(|count| count as usize)
        .or_else(|| {
            source
                .get("pendingPaths")
                .and_then(Value::as_array)
                .map(Vec::len)
        })
        .unwrap_or_default();
    result.insert("pendingCount".to_string(), json!(pending));
    if pending > 0
        && let Some(paths) = source.get("pendingPaths").and_then(Value::as_array)
    {
        let shown = json!(paths[..paths.len().min(8)]);
        result.insert("pendingPaths".to_string(), shown);
    }
    if let Some(conflicts) = source
        .get("conflicts")
        .and_then(Value::as_array)
        .filter(|conflicts| !conflicts.is_empty())
    {
        result.insert(
            "conflicts".to_string(),
            (conflicts.iter().take(SHOWN_CONFLICTS).map(conflict_line)).collect(),
        );
        if conflicts.len() > SHOWN_CONFLICTS {
            result.insert(
                "moreConflicts".to_string(),
                json!(conflicts.len() - SHOWN_CONFLICTS),
            );
        }
    }
    Value::Object(result)
}

/// Text mode drops the Live Sync members at their quiet value: a reader
/// looks for the others, and json mode keeps the full shape.
pub(crate) fn trim_quiet_live_status(result: &mut Value) {
    if crate::app::output::global_json_output() {
        return;
    }
    if let Some(map) = result.as_object_mut() {
        map.remove("role");
        if map.get("twoWaySyncEnabled") == Some(&Value::Bool(true)) {
            map.remove("twoWaySyncEnabled");
        }
        if map.get("onlyCodeMode") == Some(&Value::Bool(false)) {
            map.remove("onlyCodeMode");
        }
    }
    let Some(daemon) = result.get_mut("daemon").and_then(Value::as_object_mut) else {
        return;
    };
    for (key, quiet) in [
        ("paused", json!(false)),
        ("syncing", json!(false)),
        ("resolutionRequired", json!(false)),
        ("pullChanges", json!(true)),
        ("settled", json!(true)),
        ("pushes", json!(0)),
        ("pulls", json!(0)),
    ] {
        if daemon.get(key) == Some(&quiet) {
            daemon.remove(key);
        }
    }
}

const NO_LINE_WITHOUT_PLAYERS: &str =
    "A test without players has nobody to slow down: leave out --mode run, or --net and --pf";
const JOINS_ORDINARY_PLAY: &str = "--join records ordinary Play, which runs in the Edit window; a server and clients of their own start before anything can record them. `rbx play -r -p 1 --join` starts that one";

fn validate_play_args(args: &StartStopPlayArgs) -> Result<()> {
    if args.start && args.stop {
        bail!("Use either --start or --stop, not both");
    }
    if args.players.is_some() && args.stop {
        bail!(
            "A stop ends the whole session: `rbx play -x`. `rbx play --leave -p N` takes out one client"
        );
    }
    let mode = args.mode.as_deref().unwrap_or("play");
    if !matches!(mode, "play" | "run" | "server") {
        bail!("Invalid play mode '{mode}'; use play, run, or server");
    }
    if args.players.is_some() && mode != "play" {
        bail!("--players can only be used with --mode play");
    }
    if (args.add_players.is_some() || args.leave) && (args.start || args.stop) {
        bail!("--add-players and --leave change a running test; drop --start and --stop");
    }
    if args.add_players.is_some() && (args.leave || args.players.is_some()) {
        bail!("Use --add-players N on its own; remove a client separately with --leave -p N");
    }
    if args.leave && args.players.is_none() {
        bail!("Name the client to remove: rbx play --leave -p N (rbx cs lists them)");
    }
    if args.errors && !args.stop && !args.stop_after {
        bail!("--errors reads console errors before stopping Play; pass -x/--stop or --stop-after");
    }
    if args.saves.is_some() && !args.start && !args.restart && args.players.is_none() {
        bail!("--saves goes with a start: rbx play -s --saves copy");
    }
    if !args.seed.is_empty() {
        if !args.start && !args.restart && args.players.is_none() {
            bail!("--seed goes with a start: rbx play -r --seed 'STORE/KEY=JSON'");
        }
        if args.saves == Some(SavesMode::Real) {
            bail!(
                "--seed never writes real saves; drop --saves real, or give --saves copy or fresh"
            );
        }
    }
    if (!args.with.is_empty() || args.random.is_some())
        && !args.start
        && !args.restart
        && args.players.is_none()
    {
        bail!("--with and --random go with a start: rbx play -r --with ../old");
    }
    if args.fail_on_errors && !args.start && !args.restart && args.players.is_none() {
        bail!("--fail-on-errors goes with a start: rbx play -r --fail-on-errors");
    }
    if (!args.with.is_empty() || args.random.is_some()) && args.mode.as_deref() == Some("run") {
        bail!("--with and --random need a player: leave --mode run out");
    }
    if args.join {
        if !args.start && !args.restart && args.players.is_none() {
            bail!("--join goes with a start: rbx play -s --join");
        }
        if args.players.is_some_and(|players| players > 1) || args.mode.is_some() {
            bail!("{JOINS_ORDINARY_PLAY}");
        }
        if Every::of(args).needs_own_process() {
            bail!(
                "A player on a slow line or processor has a window of its own, which --join cannot record: leave it out, `rbx net watch -p 1` tells what arrived in each second"
            );
        }
    }
    if args.block_http && args.saves.is_none_or(|saves| saves == SavesMode::Real) {
        bail!("--block-http goes with --saves copy or --saves fresh");
    }
    if let Some(net) = args.net {
        if !args.start && !args.restart && args.players.is_none() {
            bail!(
                "--net goes with a start: `rbx play -s --net {0}`. A client that runs takes `rbx net set -p 1 --preset {0}`",
                net.name()
            );
        }
        if mode != "play" {
            bail!("--net delays a client, and --mode {mode} starts none; leave out one of them");
        }
    }
    if args.pf.is_some() {
        if !args.start && !args.restart && args.players.is_none() {
            bail!(
                "--pf goes with a start: `rbx play -s --pf galaxy-a14`. A client that runs takes `rbx pf use galaxy-a14 -p 1`"
            );
        }
        if mode != "play" {
            bail!("{NO_LINE_WITHOUT_PLAYERS}");
        }
    }
    Ok(())
}

/// How a play start or stop waits for Studio between two polls.
pub(crate) type PollWait<'a> = &'a dyn Fn(Duration);

const PLAY_POLL: Duration = Duration::from_millis(50);

pub(crate) fn start_stop_play_result(
    args: StartStopPlayArgs,
    bridge: &BridgeServer,
    wait: PollWait<'_>,
) -> Result<Value> {
    Ok(saves::with_report(play_result(args, bridge, wait)?, bridge))
}

fn play_result(
    args: StartStopPlayArgs,
    bridge: &BridgeServer,
    wait: PollWait<'_>,
) -> Result<Value> {
    validate_play_args(&args)?;
    if args.stop {
        let edit = bridge.runtime_pin_for_selector(BridgeTarget::Edit, None);
        let _stopping = edit.map(|edit| sessions::stopping(&edit.runtime_id, args.restart));
        let stopped = stop_studio_play_with_bridge_result(bridge, Ends::by(&args), wait)?;
        if stopped["action"] == "stop"
            && let Ok(edit) = bridge.runtime_pin_for_selector(BridgeTarget::Edit, None)
        {
            sessions::ended(&edit.runtime_id, args.restart);
        }
        return Ok(stopped);
    }
    if args.restart {
        return restart_play_result(args, bridge, wait);
    }
    if let Some(count) = args.add_players {
        return add_test_players_result(bridge, count, wait);
    }
    if let Some(index) = args.players.filter(|_| args.leave) {
        return leave_test_result(bridge, index, args.bridge.wait_seconds);
    }
    if args.start || args.players.is_some() {
        let plan = asked_plan(&args).unwrap_or(PlayLaunchPlan::Play);
        let saves = Saves {
            mode: args.saves.unwrap_or(SavesMode::Real),
            block_http: args.block_http,
        };
        let device = device::launch_request(&args);
        return start_play_with_retries(bridge, plan, saves, &args, device.as_ref(), wait);
    }
    let edit_runtime_id = bridge
        .runtime_pin_for_selector(BridgeTarget::Edit, None)?
        .runtime_id;
    let state = PlayState::read(bridge, &edit_runtime_id, None)?;
    let running = state.is_running();
    let mut status = state.into_status(bridge);
    status["running"] = json!(running);
    status["outdated"] = json!(sessions::is_outdated(&edit_runtime_id));
    if args.probe {
        let edit = bridge.cached_bridge_info_for_target(BridgeTarget::Edit)?;
        status["placeId"] = json!(edit.place_id);
        status["ended"] = json!(sessions::over(bridge, &edit_runtime_id));
    }
    Ok(status)
}

/// How many players Studio starts at once, and the most that a test with
/// windows takes.
const PLAYERS_AT_ONCE: u32 = 8;
const WINDOWLESS_PLAYERS: u32 = 50;

/// How many of `players` start with the server, which then adds the others in
/// full groups.
fn first_players(players: u32) -> u32 {
    players - players.saturating_sub(1) / PLAYERS_AT_ONCE * PLAYERS_AT_ONCE
}

fn ensure_room(edit: Option<u32>, playing: usize, more: u32) -> Result<()> {
    let windowless =
        (edit.and_then(crate::studio::headless::of)).is_some_and(|session| session.is_windowless());
    let (most, other) = if windowless {
        (WINDOWLESS_PLAYERS, String::new())
    } else {
        let other = format!(", and {WINDOWLESS_PLAYERS} without windows (`--headless`)");
        (PLAYERS_AT_ONCE, other)
    };
    ensure!(
        playing + more as usize <= most as usize,
        "A test takes at most {most} players{other}{}",
        if playing > 0 {
            format!(". {playing} play: `rbx play --leave -p N` takes one out")
        } else {
            String::new()
        }
    );
    Ok(())
}

const LEAVE_TIMEOUT: Duration = Duration::from_secs(10);

fn session_play_clients(bridge: &BridgeServer, server_runtime_id: &str) -> Vec<Value> {
    let owner = bridge
        .clients_of(server_runtime_id)
        .into_iter()
        .find(|entry| entry.get("runtimeId").and_then(Value::as_str) == Some(server_runtime_id))
        .and_then(|entry| {
            entry
                .get("launchEditRuntimeId")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .or_else(|| {
            bridge
                .runtime_pin_for_selector(BridgeTarget::Edit, None)
                .ok()
                .map(|pin| pin.runtime_id)
        });
    let Some(owner) = owner else {
        return Vec::new();
    };
    studio_play_clients(bridge, &owner)
        .into_iter()
        .filter(|entry| entry["role"] == BRIDGE_ROLE_PLAY_CLIENT)
        .collect()
}

fn runtime_ids(clients: &[Value]) -> HashSet<String> {
    clients
        .iter()
        .filter_map(|entry| entry.get("runtimeId").and_then(Value::as_str))
        .map(str::to_string)
        .collect()
}

/// Whether a play runtime is part of the Edit window, as in ordinary Play; a
/// session with several clients runs in windows of its own.
fn in_edit_window(bridge: &BridgeServer, runtime_id: &str) -> bool {
    bridge
        .studio_pid_for_selector(BridgeTarget::Edit, None)
        .is_ok_and(|edit| {
            bridge
                .studio_pid_for_runtime(BridgeTarget::Server, runtime_id)
                .is_ok_and(|server| server == edit)
        })
}

fn add_test_players_result(bridge: &BridgeServer, count: u32, wait: PollWait<'_>) -> Result<Value> {
    let server = bridge
        .runtime_pin_for_selector(BridgeTarget::Server, None)
        .map_err(|_| {
            anyhow::anyhow!(
                "No play test is running; start one with rbx play -s -p N, then add players"
            )
        })?
        .runtime_id;
    let edit = bridge.runtime_pin_for_selector(BridgeTarget::Edit, None)?;
    if in_edit_window(bridge, &server) {
        bail!(
            "This session is ordinary Play, which has one player: `rbx play -r -p {0}` restarts it with {0}",
            count + 1
        );
    }
    let mut watch = LaunchWatch::new(bridge, &edit.runtime_id);
    #[cfg(any(windows, target_os = "linux"))]
    let _child_guard = watch.protect_children(false);
    let before = runtime_ids(&session_play_clients(bridge, &server));
    watch.windows.players = count as usize;
    ensure_room(watch.edit_pid, before.len(), count)?;
    if let Some(engine) = watch.edit_pid.and_then(crate::studio::headless::of) {
        engine.expect_players(before.len() as u32 + count)?;
    }
    let every = sessions::every(&edit.runtime_id);
    let _lent = every.net.map(network::lend);
    let _joins = (watch.edit_pid)
        .filter(|_| every.slower.is_some())
        .map(|edit| weak::joins(edit, count, Every { net: None, ..every }));
    let ask = |count| add_players(bridge, &server, count);
    #[cfg(target_os = "linux")]
    crate::project::workflows::sign_in_turn::start_players(
        bridge.studio_pid_for_runtime(BridgeTarget::Edit, &edit.runtime_id)?,
        count,
        wait,
        ask,
    )?;
    #[cfg(not(target_os = "linux"))]
    ask(count)?;
    let started = Instant::now();
    let mut last_progress = started;
    let mut last_seen = 0;
    loop {
        let clients = session_play_clients(bridge, &server);
        let added = clients
            .iter()
            .filter(|entry| {
                entry
                    .get("runtimeId")
                    .and_then(Value::as_str)
                    .is_some_and(|id| !before.contains(id))
            })
            .cloned()
            .collect::<Vec<_>>();
        let names = added
            .iter()
            .filter_map(|entry| entry.get("playerName").and_then(Value::as_str))
            .collect::<Vec<_>>();
        if added.len() >= count as usize && names.len() == added.len() {
            let mut result = json!({
                "ok": true,
                "action": "addPlayers",
                "added": names,
                "clients": server_player_names(bridge, &server).map_or(clients.len(), |names| names.len()),
            });
            let opened = PlayState::read(bridge, &edit.runtime_id, None).and_then(|state| {
                let device =
                    Some(&state.status["sessionDevice"]).filter(|device| device.is_object());
                device::open_clients(bridge, &edit.runtime_id, &added, device, wait)
            });
            match opened {
                Ok(Some(device)) => result["device"] = device,
                Ok(None) => {}
                Err(error) => result["deviceError"] = json!(format!("{error:#}")),
            }
            let connected = network::connect(bridge, &Default::default(), every, &added);
            if !connected.is_empty() {
                result["network"] = json!(connected);
            }
            return Ok(result);
        }
        if added.len() > last_seen {
            last_seen = added.len();
            last_progress = Instant::now();
            watch.begun = true;
        }
        watch.check_windows(&clients, false)?;
        // An added client can be loading before its bridge exists. Check
        // once at the old deadline and give a real launch the usual time.
        let check_launch = !watch.begun && started.elapsed() >= MULTI_START_SIGN_TIMEOUT;
        if check_launch {
            watch.observe(None, &[]);
        }
        if (check_launch && !watch.begun)
            || Instant::now() >= multiplayer_start_deadline(started, last_progress)
        {
            let players = server_player_names(bridge, &server).unwrap_or_default();
            let expected = before.len() + count as usize;
            bail!(
                "--add-players {count} was sent to Studio. {}/{} new clients connected in {}s. Server players: {players:?}. Check joins with rbx wait --server '#game.Players:GetPlayers() >= {expected}' before adding any more.",
                names.len(),
                count,
                started.elapsed().as_secs()
            );
        }
        wait(PLAY_POLL);
    }
}

fn add_players(bridge: &BridgeServer, server: &str, count: u32) -> Result<()> {
    let request = json!({ "addPlayers": count });
    ask_test_server(bridge, server, request, "addPlayers").map(drop)
}

/// Asks the server of a test to add or kick players. One too busy to answer
/// in time does it later all the same, which the caller goes on to watch for;
/// its answer is null.
fn ask_test_server(
    bridge: &BridgeServer,
    server: &str,
    request: Value,
    action: &str,
) -> Result<Value> {
    let answer = bridge.call_for_runtime_with_timeout(
        "startStopPlay",
        request,
        BridgeTarget::Server,
        server,
        Some(LEAVE_TIMEOUT),
    );
    match answer {
        Err(error) if is_response_timeout(&error) => Ok(Value::Null),
        answer => {
            let answer = answer?;
            ensure_plugin_api_ok(&answer)?;
            if answer["action"] != action {
                bail!(OLDER_PLUGIN);
            }
            Ok(answer)
        }
    }
}

fn leave_test_result(bridge: &BridgeServer, index: u32, wait_seconds: f64) -> Result<Value> {
    if let Some(server) = bridge.play_runtime_for_selector(BridgeTarget::Server, None)
        && in_edit_window(bridge, &server)
    {
        bail!(
            "This session is ordinary Play, and its one player is the session: `rbx play -x` stops it"
        );
    }
    let selector = index.to_string();
    let window = wait_for_player_bridge(bridge, &selector, wait_seconds)
        .and_then(|()| bridge.runtime_pin_for_selector(BridgeTarget::Client, Some(&selector)))
        .map(|pin| pin.runtime_id);
    let Some(server) = bridge.play_runtime_for_selector(BridgeTarget::Server, None) else {
        bail!("No play server is connected; --leave needs a running test (rbx play -s -p N)");
    };
    let player = match &window {
        Ok(runtime_id) => client_player_name(bridge, runtime_id).with_context(|| {
            format!("Client {index} has not reported its player name yet; retry in a moment")
        })?,
        // The server keeps the player of a window that crashed until the
        // connection times out.
        Err(_) => format!("Player{index}"),
    };
    let window = match window {
        Err(gone) if !server_player_names(bridge, &server)?.contains(&player) => return Err(gone),
        window => window.ok(),
    };
    if let Some(runtime_id) = &window {
        crate::studio::native::serializer::disconnect_gamepad_runtimes(std::slice::from_ref(
            runtime_id,
        ));
    }
    let request = json!({ "kickPlayer": player, "reason": "rbx play --leave" });
    let kick = ask_test_server(bridge, &server, request, "kick")?;
    let kicked = kick.is_null() || kick["kicked"] == true;
    let leaves = |runtime_id: &String| {
        bridge
            .call_for_runtime_with_timeout(
                "startStopPlay",
                json!({ "leave": true }),
                BridgeTarget::Client,
                runtime_id,
                Some(Duration::from_secs(2)),
            )
            .is_ok_and(|reply| reply["ok"] == true && reply["action"] == "leave")
    };
    let leave_requested = window.as_ref().is_some_and(leaves);
    let remaining =
        wait_for_server_to_drop(bridge, &server, &player).map_err(
            |error| match kick["kickError"].as_str() {
                Some(kick_error) => anyhow::anyhow!("{error} (Kick failed: {kick_error})"),
                None => error,
            },
        )?;
    let window_closed = window
        .is_none_or(|runtime_id| leave_requested && wait_for_channel_to_close(bridge, &runtime_id));
    Ok(json!({
        "ok": true,
        "action": "leave",
        "player": player,
        "kicked": kicked,
        "serverListsPlayer": false,
        "windowClosed": window_closed,
        "clients": remaining.len(),
    }))
}

fn client_player_name(bridge: &BridgeServer, runtime_id: &str) -> Option<String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let name = bridge
            .clients_of(runtime_id)
            .into_iter()
            .find(|entry| entry.get("runtimeId").and_then(Value::as_str) == Some(runtime_id))
            .and_then(|entry| {
                entry
                    .get("playerName")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            });
        if name.is_some() || Instant::now() >= deadline {
            return name;
        }
        thread::sleep(PLAY_POLL);
    }
}

fn server_player_names(bridge: &BridgeServer, server: &str) -> Result<Vec<String>> {
    Ok(server_players(bridge, server, Duration::from_secs(2))?.names)
}

/// Whether the play server runs its scripts, whether it spawns a character
/// for each player by itself, whose client still gets one, the players it lists
/// and those who left again.
#[derive(Default)]
struct ServerPlayers {
    running: bool,
    paused: Option<String>,
    spawns: bool,
    comes: Vec<String>,
    names: Vec<String>,
    left: Vec<String>,
}

fn server_players(bridge: &BridgeServer, server: &str, limit: Duration) -> Result<ServerPlayers> {
    let listed = bridge.call_for_runtime_with_timeout(
        "startStopPlay",
        json!({ "listPlayers": true }),
        BridgeTarget::Server,
        server,
        Some(limit),
    )?;
    ensure_plugin_api_ok(&listed)?;
    if listed["action"] != "players" {
        bail!(OLDER_PLUGIN);
    }
    let names = |list: &str| {
        let list = listed[list].as_array().into_iter().flatten();
        list.filter_map(Value::as_str).map(str::to_string).collect()
    };
    Ok(ServerPlayers {
        running: listed["running"] != false,
        paused: listed["paused"].as_str().map(str::to_string),
        spawns: listed["spawns"] != false,
        comes: names("comes"),
        names: names("players"),
        left: names("left"),
    })
}

/// What the server of the test that `edit_runtime_id` runs says of its players.
fn test_players(bridge: &BridgeServer, edit_runtime_id: &str) -> ServerPlayers {
    studio_play_clients(bridge, edit_runtime_id)
        .iter()
        .find(|client| client["role"] == BRIDGE_ROLE_PLAY_SERVER)
        .and_then(|server| server["runtimeId"].as_str())
        .and_then(|server| server_players(bridge, server, PLAYERS_USABLE_TIMEOUT).ok())
        .unwrap_or_default()
}

fn wait_for_server_to_drop(
    bridge: &BridgeServer,
    server: &str,
    player: &str,
) -> Result<Vec<String>> {
    let deadline = Instant::now() + LEAVE_TIMEOUT;
    loop {
        let state = match server_player_names(bridge, server) {
            Ok(names) if !names.iter().any(|name| name == player) => return Ok(names),
            Ok(_) => "is still in the server's Players",
            Err(error) if is_response_timeout(&error) => {
                "may still go: the Play server does not answer"
            }
            Err(error) => return Err(error),
        };
        if Instant::now() >= deadline {
            bail!(
                "{player} was kicked and {state} after {} s. `rbx cs` lists the clients that are left; `rbx play -x` ends the test",
                LEAVE_TIMEOUT.as_secs()
            );
        }
        thread::sleep(PLAY_POLL);
    }
}

fn wait_for_channel_to_close(bridge: &BridgeServer, runtime_id: &str) -> bool {
    let deadline = Instant::now() + LEAVE_TIMEOUT;
    while runtime_ids(&bridge.clients_of(runtime_id)).contains(runtime_id) {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(PLAY_POLL);
    }
    true
}

const SERVER_READY_TIMEOUT: Duration = Duration::from_secs(20);
const PLAYERS_READY_TIMEOUT: Duration = Duration::from_secs(60);
const PLAYERS_USABLE_TIMEOUT: Duration = Duration::from_secs(10);
/// Roblox answers slowly at times when it is asked what a character looks like.
const FIRST_CHARACTER_TIMEOUT: Duration = Duration::from_secs(30);

/// The first player a check cannot use yet, why, and how long that is waited
/// for: he has no character, does not stand, still gets stats, tools,
/// attributes or UI, or for `cover_seconds` sees nothing but a loading screen.
/// `spawns` says whether the game gives him a character, once that is known. He
/// answers as soon as he can be used.
fn unusable_player(
    bridge: &BridgeServer,
    edit_runtime_id: &str,
    spawns: Option<bool>,
    cover_seconds: u64,
) -> Option<(String, Duration)> {
    let within = PLAY_POLL.as_secs_f64() * 10.0;
    let mut clients = studio_play_clients(bridge, edit_runtime_id);
    clients.retain(|client| client["role"] == BRIDGE_ROLE_PLAY_CLIENT);
    let answers = device::each_client(bridge, &clients, |runtime| {
        bridge.call_for_runtime_with_timeout(
            "playerState",
            json!({ "spawns": spawns, "cover": cover_seconds > 0, "within": within }),
            BridgeTarget::Client,
            runtime,
            Some(PLAYERS_USABLE_TIMEOUT),
        )
    });
    clients.iter().zip(answers).find_map(|(client, answer)| {
        let name = client["playerName"].as_str().unwrap_or("The player");
        let still_comes = || {
            let comes = test_players(bridge, edit_runtime_id).comes;
            comes.iter().any(|player| player == name)
        };
        let (waiting, limit) = match &answer {
            Ok(state) if state["isLate"] == true && still_comes() => {
                let late = "has no character: Roblox still loads it".to_string();
                (late, FIRST_CHARACTER_TIMEOUT)
            }
            Ok(state) => (
                state["waiting"].as_str()?.to_string(),
                match &state {
                    state if state["isFinal"] == true => Duration::ZERO,
                    state if state["isCovered"] == true => Duration::from_secs(cover_seconds),
                    _ => PLAYERS_USABLE_TIMEOUT,
                },
            ),
            Err(error) => (
                format!("does not answer: {error:#}"),
                PLAYERS_USABLE_TIMEOUT,
            ),
        };
        Some((format!("{name} {waiting}"), limit))
    })
}

/// Waits until the play server runs its scripts and, unless `--no-ready` skips
/// it, lists a player for every connected client and each of them can be used.
/// Its bridge connects before either. A timeout is reported, not failed, so
/// the start itself still counts.
fn attach_play_readiness(
    bridge: &BridgeServer,
    edit_runtime_id: &str,
    plan: PlayLaunchPlan,
    args: &StartStopPlayArgs,
    wait: PollWait<'_>,
    result: &mut Value,
) {
    let mode = result["mode"].as_str().unwrap_or(plan.plugin_mode());
    let needed = if args.no_ready || mode == PlayLaunchPlan::Run.plugin_mode() {
        0
    } else {
        result["clients"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|client| client["role"] == BRIDGE_ROLE_PLAY_CLIENT)
            .count()
            .max(1)
    };
    let limit = if needed == 0 {
        SERVER_READY_TIMEOUT
    } else {
        PLAYERS_READY_TIMEOUT
    };
    let started = Instant::now();
    let given_up = || {
        let lease = bridge.active_request_lease();
        lease.is_some_and(|lease| lease.is_cancelled())
            || sessions::over(bridge, edit_runtime_id).is_some()
    };
    let unready = |spawns| {
        if saves::is_reading(bridge) {
            let reading = "the game still reads its saves".to_string();
            return Some((reading, PLAYERS_USABLE_TIMEOUT));
        }
        unusable_player(bridge, edit_runtime_id, spawns, args.cover_seconds)
    };
    let (server, mut unready_yet, joined_at) = loop {
        let asked = Instant::now();
        // Each question takes a frame of the game, so both go out together.
        let (server, unready_yet) = thread::scope(|scope| {
            let player = (needed > 0).then(|| scope.spawn(for_request(|| unready(None))));
            let server = test_players(bridge, edit_runtime_id);
            let player = player.map(|player| player.join().expect("a question does not panic"));
            (server, player.flatten())
        });
        if (server.running && server.names.len() + server.left.len() >= needed)
            || server.paused.is_some()
            || started.elapsed() >= limit
            || given_up()
        {
            break (server, unready_yet, asked);
        }
        wait(PLAY_POLL);
    };
    let (running, joined) = (server.running, server.names.len());
    result["serverReady"] = json!(running);
    if let Some(paused) = server.paused {
        result["readyError"] = json!(paused);
        return;
    }
    if needed == 0 {
        return;
    }
    let ready = running && joined >= needed;
    result["playersReady"] = json!(ready);
    if ready {
        if args.shot.is_some() {
            load_view(bridge, None, args.until_timeout);
        }
        while let Some((reason, limit)) = unready_yet {
            if given_up() {
                break;
            }
            if joined_at.elapsed() >= limit {
                result["notReady"] = json!(format!(
                    "after {} s {reason}",
                    joined_at.elapsed().as_secs()
                ));
                break;
            }
            wait(PLAY_POLL);
            unready_yet = unready(Some(server.spawns));
        }
        result["readySeconds"] = json!(started.elapsed().as_millis() as f64 / 1000.0);
    } else if running && !server.left.is_empty() {
        let left = Instant::now();
        while left.elapsed() < PLAY_END && sessions::over(bridge, edit_runtime_id).is_none() {
            wait(PLAY_POLL);
        }
        result["readyError"] = json!(format!(
            "{} joined and left again; the console says why (a kick)",
            server.left.join(", ")
        ));
    } else if running {
        result["readyError"] = json!(format!(
            "{joined} of {needed} players joined within {} s",
            limit.as_secs()
        ));
    } else {
        result["readyError"] = json!(format!(
            "the play server did not run within {} s",
            limit.as_secs()
        ));
    }
}

/// Has the Edit window leave the focus where it is when a test starts or ends.
fn keep_behind(bridge: &BridgeServer, edit_runtime_id: &str) -> Result<()> {
    let edit = bridge.studio_pid_for_runtime(BridgeTarget::Edit, edit_runtime_id)?;
    #[cfg(windows)]
    crate::project::workflows::windows_launch::protect_process(edit)?;
    #[cfg(not(windows))]
    if crate::studio::headless::of(edit).is_none() {
        #[cfg(target_os = "linux")]
        let _ = crate::studio::native::serializer::protect_process(edit);
        #[cfg(target_os = "macos")]
        crate::studio::native::serializer::protect_studio_launch(edit)?;
    }
    Ok(())
}

fn new_play_launch(
    bridge: &BridgeServer,
    label: &str,
    edit_runtime_id: &str,
    every: Every,
) -> Result<TestLaunch> {
    keep_behind(bridge, edit_runtime_id)?;
    let sequence = bridge
        .next_id
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Ok(TestLaunch {
        nonce: format!(
            "{label}-{}-{}-{sequence}",
            std::process::id(),
            current_millis()
        ),
        edit_runtime_id: edit_runtime_id.to_string(),
        every,
        first: true,
        lent: false,
    })
}

fn cancel_test_launch_best_effort(bridge: &BridgeServer, launch: &TestLaunch, wait: PollWait<'_>) {
    let mut runtimes = test_launch_clients(bridge, launch);
    let mut seen: HashSet<String> = runtime_ids(&runtimes);
    for client in studio_play_clients(bridge, &launch.edit_runtime_id) {
        if client
            .get("runtimeId")
            .and_then(Value::as_str)
            .is_some_and(|id| seen.insert(id.to_string()))
        {
            runtimes.push(client);
        }
    }
    let request = json!({ "stop": true, "launchNonce": launch.nonce });
    request_play_runtimes_to_stop(bridge, &launch.edit_runtime_id, &runtimes, &request);
    let _ = bridge.call_for_runtime_with_timeout(
        "startStopPlay",
        request,
        BridgeTarget::Edit,
        &launch.edit_runtime_id,
        Some(Duration::from_secs(2)),
    );
    // Studio ends a test whose windows are gone, and an engine may wait for them.
    let edit = bridge.studio_pid_for_runtime(BridgeTarget::Edit, &launch.edit_runtime_id);
    if let Some(engine) = edit.ok().and_then(crate::studio::headless::of)
        && engine.in_test() == Some(true)
    {
        let _ = engine.stop_test();
    }
    close_leftover_test_processes(
        bridge,
        &launch.edit_runtime_id,
        Duration::from_secs(15),
        wait,
    );
}

/// When a start of several windows gives up. The players load what the server
/// loaded, all at the same time, so they get a multiple of what it needed.
fn multiplayer_start_deadline(started: Instant, last_progress: Instant) -> Instant {
    let patience = (last_progress - started) * 3;
    (last_progress + patience.max(Duration::from_secs(60)))
        .max(started + Duration::from_secs(90))
        .min(started + Duration::from_secs(240))
}

/// The next look at a start that ran out of its time while more programs wanted
/// the processors than there are: Studio still loads then, at a fraction of its
/// speed.
fn more_time(started: Instant, now: Instant, overloaded: impl FnOnce() -> bool) -> Option<Instant> {
    let last = started + Duration::from_secs(240);
    (now < last && overloaded()).then(|| last.min(now + Duration::from_secs(20)))
}

fn leftover_test_processes(edit_pid: u32) -> Vec<u32> {
    match crate::studio::headless::of(edit_pid) {
        Some(session) => session.tests(),
        None => test_processes::test_descendants(&test_processes::studio_process_table(), edit_pid),
    }
}

/// The windows of tests that ended, and when. Studio has closed the place and
/// saved then, but its process takes up to half a minute to go.
static ENDED_WINDOWS: std::sync::Mutex<Vec<EndedWindow>> = std::sync::Mutex::new(Vec::new());

struct EndedWindow {
    edit: u32,
    pid: u32,
    at: Instant,
    is_player: bool,
}

/// Notes windows of a test of the Edit window `edit` that have ended. That of an
/// ordinary Play is the Edit window itself, which goes on.
fn note_ended_windows(
    edit: u32,
    windows: impl IntoIterator<Item = u32>,
    is_player: impl Fn(u32) -> bool,
) {
    let at = Instant::now();
    let windows = windows.into_iter().filter(|pid| *pid != edit);
    crate::system::LockRecover::lock_recover(&ENDED_WINDOWS).extend(windows.map(|pid| {
        EndedWindow {
            edit,
            pid,
            at,
            is_player: is_player(pid),
        }
    }));
}

/// The windows of a test that `edit_pid` runs, without those of an earlier one
/// that are going.
fn running_test_processes(edit_pid: u32) -> Vec<u32> {
    without_ended(leftover_test_processes(edit_pid))
}

fn without_ended(mut windows: Vec<u32>) -> Vec<u32> {
    let ended = ended_windows(|_| true);
    windows.retain(|pid| !ended.contains(pid));
    windows
}

/// The `asked` windows of ended tests whose processes are still there.
fn ended_windows(asked: impl Fn(&EndedWindow) -> bool) -> Vec<u32> {
    let mut ended = crate::system::LockRecover::lock_recover(&ENDED_WINDOWS);
    ended.retain(|window| window.at.elapsed() < Duration::from_secs(60) && remains(window.pid));
    let asked = ended.iter().filter(|window| asked(window));
    asked.map(|window| window.pid).collect()
}

/// Those of the last test of an Edit window whose end Studio could take for the
/// end of the next test. Its players are not waited for.
fn ended_servers(edit: u32) -> Vec<u32> {
    ended_windows(|window| window.edit == edit && !window.is_player)
}

/// Whether a process is there, also one that has ended but that nobody has
/// taken note of yet.
fn remains(pid: u32) -> bool {
    #[cfg(windows)]
    return crate::daemon::is_process_alive(pid);
    #[cfg(unix)]
    // SAFETY: signal 0 only asks.
    return unsafe { libc::kill(pid as libc::pid_t, 0) } == 0;
}

/// The server of the last test, which stands still. When it ends between the
/// request for a test and the start of the new server, Studio takes that for
/// the end of the new test, whose server then never learns what it is to run.
struct StandingStill(Vec<u32>);

impl StandingStill {
    /// One that is ending already cannot be held, so the request waits for it:
    /// it takes some tenths of a second to give back its memory.
    fn new(windows: Vec<u32>) -> Self {
        let hold = |pid| crate::studio::input::hold_studio_process(pid, true);
        Self::by(windows, hold, remains)
    }

    fn by(windows: Vec<u32>, hold: impl Fn(u32) -> bool, remains: impl Fn(u32) -> bool) -> Self {
        const LONGEST: Duration = Duration::from_secs(3);
        let (held, going) = windows.into_iter().partition::<Vec<_>, _>(|pid| hold(*pid));
        let held = Self(held);
        let asked = Instant::now();
        while asked.elapsed() < LONGEST && going.iter().any(|pid| remains(*pid)) {
            thread::sleep(PLAY_POLL / 5);
        }
        if !going.is_empty() {
            // Studio hears of it a moment later.
            thread::sleep(PLAY_POLL * 2);
        }
        held
    }
}

impl Drop for StandingStill {
    fn drop(&mut self) {
        for pid in &self.0 {
            crate::studio::input::hold_studio_process(*pid, false);
        }
    }
}

/// Closes the windows of a test whose server is frozen, and says for how long
/// it had answered nothing.
fn close_frozen_test(
    bridge: &BridgeServer,
    edit_runtime_id: &str,
    state: &PlayState,
) -> Option<Duration> {
    let mut windows = state.running.iter().chain(&state.closing);
    let server = windows.find(|window| window["role"] == BRIDGE_ROLE_PLAY_SERVER)?;
    let silent = bridge.silent_for(server["runtimeId"].as_str()?);
    let edit = (silent >= SERVER_IS_FROZEN)
        .then(|| bridge.studio_pid_for_runtime(BridgeTarget::Edit, edit_runtime_id))?;
    let edit = edit.ok()?;
    close_test_processes(edit, leftover_test_processes(edit));
    Some(silent)
}

/// Closes the players of a test whose server is gone, as after a crash: Studio
/// leaves them open. The server of a test that ends outlives them.
fn close_deserted_players(bridge: &BridgeServer, edit_runtime_id: &str, state: &PlayState) {
    let windows = || state.running.iter().chain(&state.closing);
    if play_status_is_running(&state.status)
        || windows().any(|window| window["role"] == BRIDGE_ROLE_PLAY_SERVER)
    {
        return;
    }
    let Ok(edit) = bridge.studio_pid_for_runtime(BridgeTarget::Edit, edit_runtime_id) else {
        return;
    };
    let players = windows()
        .filter_map(|window| u32::try_from(window["pid"].as_u64()?).ok())
        .filter(|pid| *pid != edit)
        .collect::<Vec<_>>();
    if !players.is_empty()
        && (leftover_test_processes(edit).iter()).all(|process| players.contains(process))
    {
        close_test_processes(edit, players);
    }
}

fn terminate_test_process(pid: u32) -> Result<()> {
    crate::studio::input::terminate_studio_process(pid)
}

/// Ends these windows of a test that the Edit window `edit` runs. Returns those
/// it ended.
fn close_test_processes(edit: u32, mut pids: Vec<u32>) -> Vec<u32> {
    pids.retain(|pid| match terminate_test_process(*pid) {
        Ok(()) => true,
        Err(error) => {
            log_global(
                5,
                format_args!("[renium] Studio test process {pid} could not be closed: {error:#}"),
            );
            false
        }
    });
    if !pids.is_empty() {
        log_global(
            5,
            format_args!("[renium] closed leftover Studio test processes: {pids:?}"),
        );
        note_ended_windows(edit, pids.iter().copied(), |_| false);
    }
    pids
}

/// Ends a Studio with the server and the players of a test it runs, which
/// would go on without it.
pub(crate) fn end_studio(pid: u32) -> Result<()> {
    shortage::closes(pid);
    if crate::studio::headless::of(pid).is_some_and(|session| session.close().is_ok()) {
        return Ok(());
    }
    let tests = leftover_test_processes(pid);
    crate::studio::input::terminate_studio_process(pid)?;
    for test in tests {
        terminate_test_process(test)
            .with_context(|| format!("Studio is closed, but not its test process {test}"))?;
    }
    Ok(())
}

/// Gives this Edit window's test processes `grace` to exit and terminates the
/// rest.
fn close_leftover_test_processes(
    bridge: &BridgeServer,
    edit_runtime_id: &str,
    grace: Duration,
    wait: PollWait<'_>,
) -> Vec<u32> {
    let Ok(edit_pid) = bridge.studio_pid_for_runtime(BridgeTarget::Edit, edit_runtime_id) else {
        return Vec::new();
    };
    let deadline = Instant::now() + grace;
    let mut leftover = running_test_processes(edit_pid);
    while !leftover.is_empty() && Instant::now() < deadline {
        wait(PLAY_POLL);
        leftover = running_test_processes(edit_pid);
    }
    close_test_processes(edit_pid, leftover)
}

fn edit_client<'a>(clients: &'a [Value], runtime_id: &str) -> Option<&'a Value> {
    clients.iter().find(|client| {
        client["role"] == BRIDGE_ROLE_EDIT
            && client.get("runtimeId").and_then(Value::as_str) == Some(runtime_id)
    })
}

/// Orphaned Studio test processes for `rbx cs` and `rbx status`. Given an Edit
/// runtime, connected orphans of other places are left out.
pub(crate) fn orphan_summaries(clients: &[Value], edit_runtime_id: Option<&str>) -> Vec<Value> {
    let edit = edit_runtime_id.and_then(|runtime_id| edit_client(clients, runtime_id));
    test_processes::orphan_test_processes(&test_processes::studio_process_table(), clients)
        .iter()
        .filter(|orphan| match (&orphan.client, edit) {
            (Some(client), Some(edit)) => test_processes::same_place(client, edit),
            _ => true,
        })
        .map(test_processes::Orphan::summary)
        .collect()
}

fn close_orphans(
    bridge: &BridgeServer,
    orphans: &[test_processes::Orphan],
) -> (Vec<u32>, Vec<Value>) {
    let mut closed = Vec::new();
    let mut failed = Vec::new();
    for orphan in orphans {
        match terminate_test_process(orphan.pid) {
            Ok(()) => {
                closed.push(orphan.pid);
                if let Some(runtime_id) = orphan.runtime_id() {
                    bridge.retire_runtime(runtime_id);
                }
            }
            Err(error) => {
                failed.push(json!({ "pid": orphan.pid, "error": format!("{error:#}") }));
            }
        }
    }
    if !closed.is_empty() {
        log_global(
            5,
            format_args!("[renium] closed orphaned Studio test processes: {closed:?}"),
        );
    }
    (closed, failed)
}

/// An orphaned test process knows its place only by the file name its Edit
/// window stamped on it, so a place path (`RENIUM_PLACE=<dir>\Scenario.rbxl`)
/// matches it by that name, as the Edit window's own orphan sweep does.
fn client_place_matches(client: &Value, selector: &str) -> bool {
    let place_name = client
        .get("placeName")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let wanted = selector.trim().replace('\\', "/");
    let file_selector = wanted
        .rsplit_once('/')
        .map(|(_, name)| name)
        .filter(|name| {
            let lower = name.to_ascii_lowercase();
            !place_name.contains(['/', '\\'])
                && (lower.ends_with(".rbxl") || lower.ends_with(".rbxlx"))
        });
    crate::studio::target::place_matches(
        &crate::studio::bridge::BridgeInfoPayload {
            place_id: client.get("placeId").and_then(Value::as_i64),
            game_id: client.get("gameId").and_then(Value::as_i64),
            place_name,
            ..Default::default()
        },
        file_selector.unwrap_or(selector),
    )
}

/// `rbx play --kill-orphans`: closes every orphaned test process, or with a
/// place selector the connected ones of matching places.
pub(crate) fn kill_orphans_result(bridge: &BridgeServer, place: Option<&str>) -> Value {
    kill_orphans_of(bridge, place, &test_processes::studio_process_table())
}

fn kill_orphans_of(
    bridge: &BridgeServer,
    place: Option<&str>,
    table: &[test_processes::StudioProcess],
) -> Value {
    let mut orphans = test_processes::orphan_test_processes(table, &bridge.list_bridge_clients());
    orphans.retain(|orphan| {
        place.is_none_or(|selector| {
            let client = orphan.client.as_ref();
            client.is_some_and(|client| client_place_matches(client, selector))
        })
    });
    let (closed, failed) = close_orphans(bridge, &orphans);
    let mut result = json!({ "ok": failed.is_empty(), "action": "killOrphans", "closed": closed });
    if !failed.is_empty() {
        result["failed"] = json!(failed);
    }
    result
}

fn close_same_place_orphans(
    bridge: &BridgeServer,
    edit_runtime_id: &str,
    table: &[test_processes::StudioProcess],
) -> (Vec<u32>, Vec<Value>) {
    let clients = bridge.list_bridge_clients();
    let Some(edit) = edit_client(&clients, edit_runtime_id) else {
        return Default::default();
    };
    let mut orphans = test_processes::orphan_test_processes(table, &clients);
    orphans.retain(|orphan| {
        let client = orphan.client.as_ref();
        client.is_some_and(|client| test_processes::same_place(client, edit))
    });
    close_orphans(bridge, &orphans)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlayLaunchPlan {
    Play,
    Run,
    Multi(u32),
}

impl PlayLaunchPlan {
    fn label(self) -> &'static str {
        match self {
            Self::Multi(_) => "multi",
            Self::Play | Self::Run => "play",
        }
    }

    fn plugin_mode(self) -> &'static str {
        match self {
            Self::Play => "play",
            Self::Run => "run",
            Self::Multi(_) => "multi",
        }
    }

    fn session_kind(self) -> &'static str {
        match self {
            Self::Multi(_) => "multiplayer",
            Self::Play | Self::Run => "play",
        }
    }

    fn players(self) -> Option<u32> {
        match self {
            Self::Multi(players) => Some(players),
            Self::Play | Self::Run => None,
        }
    }

    fn clients_needed(self) -> usize {
        match self {
            Self::Play => 1,
            Self::Run => 0,
            Self::Multi(players) => players as usize,
        }
    }

    fn request(self, launch: &TestLaunch) -> Value {
        let mut request = json!({ "start": true, "launchNonce": launch.nonce });
        match self {
            Self::Multi(players) => {
                request["players"] = json!(players);
                request["first"] = json!(first_players(players));
            }
            Self::Play | Self::Run => request["mode"] = json!(self.plugin_mode()),
        }
        if let Some(net) = launch.every.net {
            request["network"] = json!(net.values().lag());
        }
        request
    }

    fn start_deadline(self, started: Instant, last_progress: Instant) -> Instant {
        match self {
            Self::Multi(_) => multiplayer_start_deadline(started, last_progress),
            // A large place can spend most of startup loading before either
            // bridge connects. start_was_ignored handles a missing engine.
            Self::Play | Self::Run if last_progress == started => started + Duration::from_secs(60),
            Self::Play | Self::Run => (last_progress + (last_progress - started) * 2)
                .max(started + Duration::from_secs(40)),
        }
    }

    /// How long a start may show no sign of the test at all.
    fn sign_timeout(self) -> Duration {
        match self {
            Self::Multi(_) => MULTI_START_SIGN_TIMEOUT,
            Self::Play | Self::Run => SINGLE_START_SIGN_TIMEOUT,
        }
    }

    /// Whether Studio dropped the start: nothing of the test showed up.
    fn start_was_ignored(self, elapsed: Duration, begun: bool) -> bool {
        !begun && elapsed >= self.sign_timeout()
    }
}

// Studio drops a test start while a place it just opened is still settling:
// the start call returns at once, or no test ever appears. Such a start is
// cancelled and requested again, for as long as a place takes to settle when
// the call returns at once.
const START_ATTEMPTS: u32 = 3;
const START_RETRY_WINDOW: Duration = Duration::from_secs(60);
const START_SETTLE_WINDOW: Duration = Duration::from_secs(10);
const START_RETRY_PAUSE: Duration = Duration::from_millis(250);
const SINGLE_START_SIGN_TIMEOUT: Duration = Duration::from_secs(20);
const MULTI_START_SIGN_TIMEOUT: Duration = Duration::from_secs(30);
const LEFTOVER_GRACE: Duration = Duration::from_secs(10);

enum LaunchOutcome {
    Started(Value),
    Ignored(String),
}

enum AttemptOutcome {
    AlreadyRunning(Value),
    Started {
        result: Value,
        requested: Instant,
    },
    Ignored {
        reason: String,
        requested: Instant,
    },
    /// Its server did not get the scripts it was to try.
    OtherScripts {
        reason: String,
        requested: Instant,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Saves {
    mode: SavesMode,
    block_http: bool,
}

/// Starts a test in the Edit window the request selected. That window is
/// resolved once, before the first wait; everything after it addresses the
/// window by that runtime id.
/// While the result lives, Studio leaves the panels out of a test that only a
/// person looks at. It loads them once one comes after that.
#[cfg(windows)]
fn hold_panels(edit: Option<u32>) -> Option<impl Sized + use<>> {
    edit.map(crate::project::workflows::windows_launch::without_panels)
}

#[cfg(unix)]
fn hold_panels(edit: Option<u32>) -> Option<impl Sized + use<>> {
    use crate::studio::native::serializer::hold_panels;
    let edit = edit.filter(|edit| crate::studio::headless::of(*edit).is_none())?;
    #[cfg(target_os = "macos")]
    return hold_panels(edit).ok();
    #[cfg(target_os = "linux")]
    {
        hold_panels(edit, true).ok()?;
        Some(crate::system::files::OnDrop::new(move || {
            let _ = hold_panels(edit, false);
        }))
    }
}

fn start_play_with_retries(
    bridge: &BridgeServer,
    plan: PlayLaunchPlan,
    saves: Saves,
    args: &StartStopPlayArgs,
    device: Option<&Value>,
    wait: PollWait<'_>,
) -> Result<Value> {
    let every = Every::of(args);
    let own_process = every.needs_own_process();
    let plan = match plan {
        PlayLaunchPlan::Play if own_process => PlayLaunchPlan::Multi(1),
        PlayLaunchPlan::Run if own_process => bail!("{NO_LINE_WITHOUT_PLAYERS}"),
        plan => plan,
    };
    let edit_runtime_id = bridge
        .runtime_pin_for_selector(BridgeTarget::Edit, None)?
        .runtime_id;
    let edit = bridge.studio_pid_for_runtime(BridgeTarget::Edit, &edit_runtime_id);
    ensure_room(edit.as_ref().ok().copied(), 0, plan.players().unwrap_or(1))?;
    let lent = plan == PlayLaunchPlan::Play
        && (args.trial.as_ref())
            .is_some_and(|trial| !edit.as_ref().is_ok_and(|pid| trial.fits_play(*pid)));
    let plan = if lent { PlayLaunchPlan::Multi(1) } else { plan };
    let windows = plan.players().map(|players| u64::from(players) + 1);
    shortage::before_play(edit.as_ref().ok().copied(), windows);
    let mut panels = hold_panels(edit.as_ref().ok().copied());
    if plan.players().is_none()
        && args.trial.is_none()
        && let Some(engine) = edit.ok().and_then(crate::studio::headless::of)
    {
        engine.expect_test(plan == PlayLaunchPlan::Run);
    }
    let (closed_orphans, orphan_errors) = close_same_place_orphans(
        bridge,
        &edit_runtime_id,
        &test_processes::studio_process_table(),
    );
    let _lent = args.net.map(network::lend);
    let joins = plan.players().filter(|_| own_process).map(|players| {
        let edit = bridge.studio_pid_for_runtime(BridgeTarget::Edit, &edit_runtime_id)?;
        Ok::<_, anyhow::Error>(weak::joins(edit, players, every))
    });
    let joins = joins.transpose()?;
    let connections = if args.restart && !args.plain {
        sessions::connections(&edit_runtime_id)
    } else {
        Default::default()
    };
    let mut first_request: Option<Instant> = None;
    let mut last_reason = String::new();
    let mut attempts = 0;
    loop {
        attempts += 1;
        let mut launch = new_play_launch(bridge, plan.label(), &edit_runtime_id, every)?;
        launch.first = attempts == 1;
        launch.lent = lent;
        let outcome = start_attempt(bridge, &launch, plan, args, saves, device, wait)?;
        let mut result = match outcome {
            AttemptOutcome::AlreadyRunning(existing) => {
                already_running_result(existing, &edit_runtime_id)
            }
            AttemptOutcome::Started {
                mut result,
                requested,
            } => {
                if let Some(first) = first_request {
                    result["retriedAfterMs"] = json!(requested.duration_since(first).as_millis());
                    result["startAttempts"] = json!(attempts);
                    result["retryReason"] = json!(last_reason);
                }
                result
            }
            AttemptOutcome::OtherScripts { reason, requested } => {
                log_global(1, format_args!("[renium] The test starts again: {reason}"));
                ensure!(
                    last_reason != reason,
                    "The session was ended twice: {reason}"
                );
                first_request.get_or_insert(requested);
                last_reason = reason;
                continue;
            }
            AttemptOutcome::Ignored { reason, requested } => {
                log_global(
                    5,
                    format_args!(
                        "[renium] Studio did not start the test (attempt {attempts}): {reason}"
                    ),
                );
                let window = if attempts < START_ATTEMPTS {
                    START_RETRY_WINDOW
                } else {
                    START_SETTLE_WINDOW
                };
                if first_request.get_or_insert(requested).elapsed() >= window {
                    bail!(
                        "Studio did not start the {} session after {attempts} attempts: {reason}. Dismiss any open dialog in that Edit window before starting again.",
                        plan.session_kind(),
                    );
                }
                last_reason = reason;
                wait(START_RETRY_PAUSE);
                continue;
            }
        };
        if !closed_orphans.is_empty() {
            result["closedOrphans"] = json!(closed_orphans);
        }
        if !orphan_errors.is_empty() {
            result["orphanErrors"] = json!(orphan_errors);
        }
        if let Some(clients) = result["clients"].as_array() {
            // Windows of their own do not share the Edit window's network.
            let every = plan.players().map_or_else(Every::default, |_| every);
            let connected = network::connect(bridge, &connections, every, clients);
            if !connected.is_empty() {
                result["network"] = json!(connected);
            }
        }
        // Somebody can look at the test while the game gets ready.
        drop(panels.take());
        // The players' windows get their size and device while the game gets ready.
        let opened = thread::scope(|scope| {
            let opening = plan
                .players()
                .filter(|_| result["alreadyRunning"] != true)
                .map(|_| {
                    let clients = result["clients"].as_array().into_iter().flatten();
                    let players = clients
                        .filter(|client| client["role"] == BRIDGE_ROLE_PLAY_CLIENT)
                        .cloned()
                        .collect::<Vec<_>>();
                    let (lease, edit) = (bridge.active_request_lease(), &edit_runtime_id);
                    scope.spawn(for_request(move || {
                        let _lease = bridge.inherit_request_lease(lease)?;
                        device::open_clients(bridge, edit, &players, device, &thread::sleep)
                    }))
                });
            attach_play_readiness(bridge, &edit_runtime_id, plan, args, wait, &mut result);
            opening.map_or(Ok(None), |opening| {
                opening.join().expect("opening windows does not panic")
            })
        });
        match opened {
            Ok(Some(device)) => result["device"] = device,
            Ok(None) => {}
            Err(error) => {
                cancel_test_launch_best_effort(bridge, &launch, wait);
                sessions::failed(&edit_runtime_id);
                return Err(error);
            }
        }
        if let Some(ended) = sessions::over(bridge, &edit_runtime_id) {
            if result["alreadyRunning"] == true {
                continue;
            }
            result["readyError"] = json!(ended);
            result["clients"] = json!([]);
        }
        if let Some(net) = args.net {
            result["net"] = json!(net);
        }
        if let Some(times) = every.slower {
            result["slower"] = json!(times);
        }
        let started = result["alreadyRunning"] != true && result["readyError"].is_null();
        if let Some(problem) = (joins.as_ref())
            .filter(|_| started)
            .and_then(|joins| joins.problem(&result["network"]))
        {
            result["readyError"] = json!(problem);
        }
        return Ok(result);
    }
}

const ALREADY_RUNNING_NOTE: &str = "nothing was started: state from earlier calls remains; rbx play -r starts fresh. When it is another agent's, `-w 300` waits for its end";
const USERS_PLAY_NOTE: &str = "nothing was started: the user started this Play in Studio, so read in it, change nothing and leave it running; `-w 300` waits until they end it";

/// The answer of a start that found a session running: the controller's
/// status, marked so the caller does not take what follows for a fresh
/// session.
fn already_running_result(mut status: Value, edit_runtime_id: &str) -> Value {
    let mut notes = sessions::news(edit_runtime_id, true);
    let note = if status["launchNonce"].is_string() {
        ALREADY_RUNNING_NOTE
    } else {
        USERS_PLAY_NOTE
    };
    notes.insert(0, note.to_string());
    status["alreadyRunning"] = json!(true);
    status["startNote"] = json!(notes.join(". "));
    status
}

/// Refuses a start with `-p N` while a session with other players runs.
fn ensure_same_players(running: &Value, players: Option<u32>) -> Result<()> {
    let Some(players) = players else {
        return Ok(());
    };
    let clients = running["clients"].as_array().into_iter().flatten();
    let clients = clients
        .filter(|client| client["role"] == BRIDGE_ROLE_PLAY_CLIENT)
        .count() as u32;
    let several = running["mode"] == "multi";
    if (several || players == 1) && clients == players {
        return Ok(());
    }
    let more = if several && clients < players {
        format!(
            ", and `rbx play --add-players {}` adds to it",
            players - clients
        )
    } else {
        String::new()
    };
    bail!(
        "A session with {clients} client{} is running: `rbx play -r -p {players}` restarts it with {players}{more}",
        if clients == 1 { "" } else { "s" }
    )
}

/// Refuses a start whose players or network the running session does not have.
fn ensure_same_session(
    running: &Value,
    args: &StartStopPlayArgs,
    edit_runtime_id: &str,
) -> Result<()> {
    ensure_same_players(running, args.players)?;
    let session = sessions::in_the_way(edit_runtime_id);
    if let Some(net) = args.net {
        bail!(
            "--net goes with a start, and {session}: `rbx play -r --net {0}` restarts it with that network, and `rbx net set -p 1 --preset {0}` changes client 1 without a restart",
            net.name()
        );
    }
    if let Some(times) = args.pf {
        bail!(
            "--pf goes with a start, and a session is running: `rbx play -r --pf {times}x` restarts it, and `rbx pf use {times}x -p 1` slows client 1 without a restart"
        );
    }
    if let Some(trial) = &args.trial {
        bail!(
            "{0} goes with a start, and {session}: `rbx play -r {0}` restarts it with those scripts",
            trial.asked
        );
    }
    if args.fail_on_errors && !sessions::failed_on_errors(edit_runtime_id) {
        bail!(
            "--fail-on-errors goes with a start, and {session}: `rbx play -r --fail-on-errors` restarts it so"
        );
    }
    Ok(())
}

/// One start of `launch` in its Edit window, addressed by the launch's
/// runtime id throughout.
fn start_attempt(
    bridge: &BridgeServer,
    launch: &TestLaunch,
    plan: PlayLaunchPlan,
    args: &StartStopPlayArgs,
    saves: Saves,
    device: Option<&Value>,
    wait: PollWait<'_>,
) -> Result<AttemptOutcome> {
    let waited = Instant::now();
    if let Some(mut running) = wait_for_studio_play_ready(bridge, &launch.edit_runtime_id, wait)? {
        ensure_same_session(&running, args, &launch.edit_runtime_id)?;
        saves::ensure_running(bridge, &launch.edit_runtime_id, saves.mode, &args.seed)?;
        if let Some(device) = device {
            running["device"] = device::on_every_client(device::run(
                bridge,
                &launch.edit_runtime_id,
                None,
                device.clone(),
            )?)?;
        }
        return Ok(AttemptOutcome::AlreadyRunning(running));
    }
    let closed =
        close_leftover_test_processes(bridge, &launch.edit_runtime_id, LEFTOVER_GRACE, wait);
    let waited_ms = waited.elapsed().as_millis();
    let own_processes = plan.players().is_some();
    let (hold, preparing) = (
        saves::prepare(
            bridge,
            &launch.edit_runtime_id,
            saves,
            &args.seed,
            plan.players(),
            wait,
        )?,
        waited.elapsed().as_millis() - waited_ms,
    );
    let applied_device = device::prepare(bridge, &launch.edit_runtime_id, device, own_processes)?;
    let studio = (bridge)
        .studio_pid_for_runtime(BridgeTarget::Edit, &launch.edit_runtime_id)
        .ok();
    if let Some(trial) = &args.trial {
        let studio = studio.context("The process of this Studio is not known yet")?;
        trial.begin(studio, plan.players())?;
    }
    let requested = Instant::now();
    let launched = launch_play_session(bridge, launch, plan, args.trial.is_some(), wait);
    let launched = hold.confirm().and(launched);
    let tried = match (studio, &args.trial) {
        (Some(studio), Some(_)) => Trial::end(studio),
        _ => Ok(()),
    };
    let launched = launched.map_err(|error| trial::with_cause(error, &tried));
    let note = || {
        sessions::began(
            requested,
            studio.unwrap_or_default(),
            &launch.edit_runtime_id,
            plan,
            saves,
            launch.every,
        );
        if args.fail_on_errors {
            sessions::fail_on_errors(&launch.edit_runtime_id);
        }
    };
    match launched {
        Ok(LaunchOutcome::Started(mut result)) => {
            note();
            let edit = &launch.edit_runtime_id;
            let servers = bridge.play_runtimes(BridgeTarget::Server, Some(edit));
            if let Some(trial) = &args.trial {
                let missed = tried.is_ok().then(|| {
                    let mut missed = servers
                        .iter()
                        .map(|server| trial.missed(bridge, &server.id));
                    missed.find(|missed| !missed.is_empty())
                });
                if let Some(missed) = missed.flatten() {
                    stop_play_session(bridge, edit, Ends::Launch(&launch.nonce), wait)?;
                    sessions::failed(edit);
                    let reason = format!("its server had another text of {}", missed.join(", "));
                    return Ok(AttemptOutcome::OtherScripts { reason, requested });
                }
                sessions::tries(edit, &trial.asked, &trial.said, launch.lent);
                if let Err(error) = tried {
                    stop_play_session(bridge, edit, Ends::Launch(&launch.nonce), wait)?;
                    sessions::failed(edit);
                    return Err(error.context(format!(
                        "The session was ended, for the scripts of {} are not in it",
                        trial.asked
                    )));
                }
                result["trial"] = json!(trial.said);
                let server = if own_processes {
                    "it has a server of its own; "
                } else {
                    ""
                };
                result["note"] = json!(format!(
                    "{server}the project and Studio's Edit window keep their scripts, and the next start runs those"
                ));
                if !trial.varies.is_empty() {
                    result["stillRandom"] = json!(trial.varies);
                }
            }
            sessions::runs_in(edit, servers.into_iter().map(|server| server.id).collect());
            if preparing >= 500 {
                result["waitedForSavesMs"] = json!(preparing);
            }
            if let Some(device) = applied_device {
                result["device"] = device;
            }
            if waited_ms >= 500 {
                result["waitedForStudioMs"] = json!(waited_ms);
            }
            if !closed.is_empty() {
                result["closedProcesses"] = json!(closed);
            }
            Ok(AttemptOutcome::Started { result, requested })
        }
        Ok(LaunchOutcome::Ignored(reason)) => {
            if error_reports_previous_test_in_progress(&reason) {
                let state = PlayState::read(bridge, &launch.edit_runtime_id, None)?;
                if state.is_running() {
                    let running = state.into_status(bridge);
                    ensure_same_session(&running, args, &launch.edit_runtime_id)?;
                    saves::ensure_running(bridge, &launch.edit_runtime_id, saves.mode, &args.seed)?;
                    return Ok(AttemptOutcome::AlreadyRunning(running));
                }
            }
            cancel_test_launch_best_effort(bridge, launch, wait);
            Ok(AttemptOutcome::Ignored { reason, requested })
        }
        Err(error) => {
            if !format!("{error:#}").contains("A different Renium test session is already active") {
                cancel_test_launch_best_effort(bridge, launch, wait);
                note();
                sessions::failed(&launch.edit_runtime_id);
            }
            Err(error)
        }
    }
}

/// One run-mode start attempt against fixture bridges, which have no Studio
/// process whose launch could be protected.
#[cfg(test)]
pub(crate) fn start_fixture_launch(
    bridge: &BridgeServer,
    launch: &TestLaunch,
    wait: PollWait<'_>,
) -> Result<Value> {
    let saves = Saves {
        mode: SavesMode::Real,
        block_http: false,
    };
    let args = <StartStopPlayArgs as clap::Parser>::try_parse_from(["play", "-s"])?;
    match start_attempt(
        bridge,
        launch,
        PlayLaunchPlan::Run,
        &args,
        saves,
        None,
        wait,
    )? {
        AttemptOutcome::Started { result, .. } => Ok(result),
        AttemptOutcome::AlreadyRunning(status) => bail!("a session already runs: {status}"),
        AttemptOutcome::Ignored { reason, .. } | AttemptOutcome::OtherScripts { reason, .. } => {
            bail!("{reason}")
        }
    }
}

/// Watches for any sign that Studio took a start: the Edit controller entering
/// the test, a new Studio process under the Edit window, or a test bridge.
struct LaunchWatch {
    edit_pid: Option<u32>,
    baseline: HashSet<u32>,
    begun: bool,
    windows: TestWindows,
    looked: Instant,
    /// The windows that did nothing at the last looks.
    idle: HashMap<u32, Idle>,
    /// The windows of tests that ran before without an Edit window.
    left_before: HashSet<u32>,
    last_test: Option<StandingStill>,
    /// Whether windows of an ended test were there as this one began.
    follows: bool,
    /// Whether Studio started a server that does not know of its test.
    is_lost: bool,
}

/// A window of a test that has not connected yet: its log, how much that and the
/// processors' work for it have grown, and how many looks ago they last did.
#[derive(Default)]
struct Idle {
    log: Option<PathBuf>,
    length: u64,
    worked: Duration,
    looks: u32,
}

/// So many looks, one a second, find a window that does nothing before it counts
/// as standing still. One that starts writes to its log every few seconds.
const LOOKS_AT_STANDSTILL: u32 = 20;
/// Less work than this between two looks is that of a window that only waits.
const HARDLY_ANY_WORK: Duration = Duration::from_millis(100);

impl Idle {
    fn look(&mut self, length: u64, worked: Duration) -> bool {
        let rests = length == self.length && worked < self.worked + HARDLY_ANY_WORK;
        self.looks = if rests { self.looks + 1 } else { 0 };
        (self.length, self.worked) = (length, worked);
        self.looks >= LOOKS_AT_STANDSTILL
    }
}

/// A window that opened just as its Edit window went has nobody else to end it.
impl Drop for LaunchWatch {
    fn drop(&mut self) {
        if self.check_edit().is_err() {
            let left = windows_left(&test_processes::studio_process_table());
            for pid in left.difference(&self.left_before) {
                test_processes::end_with_its_edit(*pid);
            }
        }
    }
}

/// The windows of tests whose Edit window is gone.
fn windows_left(table: &[test_processes::StudioProcess]) -> HashSet<u32> {
    let left = test_processes::orphan_test_processes(table, &[]);
    left.iter().map(|window| window.pid).collect()
}

fn studio_child_pids(table: &[test_processes::StudioProcess], edit_pid: u32) -> HashSet<u32> {
    test_processes::studio_descendants(table, edit_pid)
        .iter()
        .map(|process| process.pid)
        .collect()
}

impl LaunchWatch {
    fn new(bridge: &BridgeServer, edit_runtime_id: &str) -> Self {
        let edit_pid = bridge
            .studio_pid_for_runtime(BridgeTarget::Edit, edit_runtime_id)
            .ok();
        let table = test_processes::studio_process_table();
        Self {
            edit_pid,
            baseline: edit_pid
                .map(|pid| studio_child_pids(&table, pid))
                .unwrap_or_default(),
            begun: false,
            windows: TestWindows::default(),
            looked: Instant::now(),
            idle: HashMap::new(),
            left_before: windows_left(&table),
            last_test: None,
            follows: false,
            is_lost: false,
        }
    }

    /// Keeps the server of the last test from ending until Studio has started
    /// that of this one.
    fn hold_last_test(&mut self) {
        // One that is ending has no command line any more that tells its test,
        // so the list of those that ended is all there is.
        let edit = self.edit_pid.unwrap_or_default();
        self.follows = !ended_windows(|window| window.edit == edit).is_empty();
        self.last_test = Some(StandingStill::new(ended_servers(edit)));
    }

    /// Whether the window of the test's server runs.
    fn serves(&self) -> bool {
        let mut windows = self.windows.roles.iter();
        windows.any(|(pid, role)| {
            *role == BRIDGE_ROLE_PLAY_SERVER && crate::daemon::is_process_alive(*pid)
        })
    }

    fn check_edit(&self) -> Result<()> {
        match self
            .edit_pid
            .filter(|pid| !crate::daemon::is_process_alive(*pid))
        {
            Some(pid) => bail!(
                "Studio (pid {pid}) ended while the test started; `rbx ro` opens its place again.{}",
                shortage::at_start()
            ),
            None => Ok(()),
        }
    }

    /// Fails once a window of the test has gone again: the others would wait
    /// for it.
    ///
    /// Says which one stands still for good, after closing them all: Studio then
    /// ends the test, and the start can be made again.
    fn check_windows(&mut self, clients: &[Value], closes: bool) -> Result<Option<String>> {
        if self.looked.elapsed() < Duration::from_secs(1) {
            return Ok(None);
        }
        self.looked = Instant::now();
        // Studio has noted the server that the look before this one found.
        if self.serves() {
            self.last_test = None;
        }
        self.look(PLAYER_IS_REPLACED)?;
        if !closes {
            return Ok(None);
        }
        let edit = self.edit_pid.unwrap_or_default();
        if self.is_lost {
            close_test_processes(edit, self.windows.roles.keys().copied().collect());
            return Ok(Some(
                "Studio took the end of the last test for the end of this one".to_string(),
            ));
        }
        let Some((pid, role)) = self.standing_still(clients) else {
            return Ok(None);
        };
        close_test_processes(edit, self.windows.roles.keys().copied().collect());
        let whose = if role == BRIDGE_ROLE_PLAY_SERVER {
            "the test server"
        } else {
            "a player"
        };
        Ok(Some(format!(
            "the window of {whose} (pid {pid}) stood still for {LOOKS_AT_STANDSTILL} s while it opened"
        )))
    }

    /// Players that start with their server wait for it, so they are looked at
    /// once it runs.
    fn standing_still(&mut self, clients: &[Value]) -> Option<(u32, &'static str)> {
        let connected = |pid: u32| clients.iter().any(|client| client["pid"] == pid);
        let serves = (clients.iter()).any(|client| client["role"] == BRIDGE_ROLE_PLAY_SERVER)
            || (self.windows.roles.values()).all(|role| *role == BRIDGE_ROLE_PLAY_CLIENT);
        let expected = self.windows.roles.iter().filter(|(pid, role)| {
            !connected(**pid) && (serves || **role == BRIDGE_ROLE_PLAY_SERVER)
        });
        for (&pid, &role) in expected {
            let idle = self.idle.entry(pid).or_default();
            if idle.log.is_none() {
                let started = crate::studio::diagnosis::studio_process_started_unix(pid);
                idle.log = crate::studio::diagnosis::studio_log_for_process(pid, started);
            }
            let Some(worked) = crate::daemon::worked(pid) else {
                continue;
            };
            // One that stopped before it named itself in its log has none here.
            let log = (idle.log.as_ref()).and_then(|log| log.metadata().ok());
            if idle.look(log.map_or(0, |log| log.len()), worked)
                && !crate::studio::diagnosis::a_question_waits()
            {
                return Some((pid, role));
            }
        }
        None
    }

    fn look(&mut self, patience: Duration) -> Result<()> {
        let Some(edit) = self.edit_pid else {
            return Ok(());
        };
        let table = test_processes::studio_process_table();
        let tests = test_processes::studio_descendants(&table, edit);
        for test in tests {
            if !self.baseline.contains(&test.pid)
                && let Some(role) = test.test_role
                && self.windows.roles.insert(test.pid, role).is_none()
            {
                if self.follows && role == BRIDGE_ROLE_PLAY_SERVER {
                    let lines = test_processes::studio_command_lines();
                    let mut own = lines.iter().filter(|(pid, _)| *pid == test.pid);
                    self.is_lost = own.any(|(_, line)| !test_processes::knows_its_test(line));
                }
                crate::project::workflows::expect_launched_studio(test.pid);
                test_processes::end_with_its_edit(test.pid);
            }
        }
        self.windows.check(&table, edit, patience)?;
        // All windows of a test use one sign-in, so any of them tells. The Edit
        // window works on with the one it began with.
        let window = self.windows.roles.keys().next();
        if window.is_some_and(|pid| crate::studio::diagnosis::studio_process_signed_out(*pid)) {
            bail!(
                "Studio is signed out: the windows of the test showed the Roblox sign-in instead of the place. Save and reopen Studio with `rbx ro`, sign in there, then run the command again."
            );
        }
        Ok(())
    }

    #[cfg(windows)]
    fn protect_children(
        &self,
        early_players: bool,
    ) -> Option<crate::project::workflows::windows_launch::ChildLaunchGuard> {
        self.edit_pid.map(|pid| {
            crate::project::workflows::windows_launch::watch_and_protect_children(
                pid,
                self.baseline.clone(),
                early_players,
            )
        })
    }

    #[cfg(target_os = "linux")]
    fn protect_children(&self, early_players: bool) -> Option<impl Sized + use<>> {
        use crate::studio::native::serializer::protect_children;
        let has_window = |edit: &u32| crate::studio::headless::of(*edit).is_none();
        let edit = self.edit_pid.filter(has_window)?;
        protect_children(edit, true, early_players).ok()?;
        Some(crate::system::files::OnDrop::new(move || {
            let _ = protect_children(edit, false, false);
        }))
    }

    fn observe(&mut self, status: Option<&Value>, clients: &[Value]) {
        self.begun = self.begun
            || !clients.is_empty()
            || status.is_some_and(|status| {
                status["engineRunning"] == true || status["engineStarted"] == true
            })
            || self.edit_pid.is_some_and(|pid| {
                let table = test_processes::studio_process_table();
                !studio_child_pids(&table, pid).is_subset(&self.baseline)
            });
    }
}

/// So long after a player's window ended, no other one comes in its place.
const PLAYER_IS_REPLACED: Duration = Duration::from_secs(3);

/// The windows of a test with several players.
#[derive(Default)]
struct TestWindows {
    roles: HashMap<u32, &'static str>,
    /// How many players Studio has been asked for.
    players: usize,
    /// Since when one of them is gone.
    gone: Option<Instant>,
}

impl TestWindows {
    /// Fails where one has ended. A player that started together with its server
    /// but otherwise than Studio wants it ends as Studio starts another one.
    fn check(
        &mut self,
        table: &[test_processes::StudioProcess],
        edit: u32,
        patience: Duration,
    ) -> Result<()> {
        let runs = |pid: u32| table.iter().any(|process| process.pid == pid);
        let plays = |role: &str| role == BRIDGE_ROLE_PLAY_CLIENT;
        let running = self.roles.iter();
        let running = running.filter(|(pid, role)| plays(role) && runs(**pid));
        if running.count() >= self.players {
            self.roles.retain(|pid, role| !plays(role) || runs(*pid));
        }
        let lost = self.roles.iter().filter(|(pid, _)| !runs(**pid));
        let lost = lost.min_by_key(|(_, role)| plays(role));
        // Without any window left the test has ended, whichever window was first.
        let Some((pid, role)) =
            lost.filter(|_| runs(edit) && self.roles.keys().any(|pid| runs(*pid)))
        else {
            self.gone = None;
            return Ok(());
        };
        let since = *self.gone.get_or_insert_with(Instant::now);
        if plays(role) && since.elapsed() < patience {
            return Ok(());
        }
        let what = if plays(role) {
            "The window of a player"
        } else {
            "The window of the test server"
        };
        bail!(
            "{what} (pid {pid}) ended while it started. Run the command again{}.{}",
            crate::studio::diagnosis::IF_IT_ENDS_AGAIN,
            shortage::at_start()
        )
    }
}

fn launch_status_outcome(
    status: &Value,
    launch: &TestLaunch,
    plan: PlayLaunchPlan,
    begun: bool,
    serves: bool,
) -> Result<Option<LaunchOutcome>> {
    ensure_plugin_api_ok(status)?;
    if let Some(error) = status
        .get("lastError")
        .and_then(Value::as_str)
        .filter(|error| !error.is_empty())
    {
        if !begun {
            return Ok(Some(LaunchOutcome::Ignored(format!(
                "Studio refused the start: {error}"
            ))));
        }
        bail!(
            "Studio could not start the {} session: {error}",
            plan.session_kind()
        );
    }
    let value = sessions::end_test_value(status);
    match status["launchNonce"].as_str() {
        Some(nonce) if nonce == launch.nonce => Ok(None),
        Some(_) => bail!(
            "Studio switched to a different {} session while starting",
            plan.session_kind()
        ),
        // Its server tells whether it ended or a test of another Studio did.
        None if serves && status["endedLaunchNonce"] == launch.nonce => Ok(None),
        None if begun && status["executing"] == true => Ok(None),
        None if value.is_some() => bail!(
            "The {} session ended by itself while it was starting: `EndTest` was called with {}",
            plan.session_kind(),
            value.unwrap_or_default()
        ),
        None if begun => bail!(
            "The {} session ended while it was starting. Run the command again{}.{}",
            plan.session_kind(),
            (plan.players()).map_or("", |_| crate::studio::diagnosis::IF_IT_ENDS_AGAIN),
            shortage::at_start()
        ),
        None => Ok(Some(LaunchOutcome::Ignored(
            "Studio returned from the start without opening the test".to_string(),
        ))),
    }
}

fn started_result(
    bridge: &BridgeServer,
    launch: &TestLaunch,
    plan: PlayLaunchPlan,
    clients: Vec<Value>,
) -> Value {
    let mut result = json!({
        "ok": true,
        "action": "start",
        "mode": plan.plugin_mode(),
        "launchNonce": launch.nonce,
        "editRuntimeId": launch.edit_runtime_id,
        "editPid": bridge.studio_pid_for_runtime(BridgeTarget::Edit, &launch.edit_runtime_id).ok(),
        "clients": clients,
    });
    if let Some(players) = plan.players() {
        result["players"] = json!(players);
        if !launch.every.needs_own_process() {
            result["note"] = json!(multi_client_note(players));
        }
    }
    result
}

fn multi_client_note(players: u32) -> String {
    format!(
        "local server plus {players} client windows are running; one-client checks use ordinary Play (rbx play -s), and rbx play -x ends this session"
    )
}

fn start_timeout_error(
    plan: PlayLaunchPlan,
    (server, clients): (bool, usize),
    status: &Value,
) -> anyhow::Error {
    let needed = plan.clients_needed();
    let reason = if let Some(error) = status["error"].as_str() {
        format!("Edit controller: {error}")
    } else if status["engineRunning"] == true || status["engineStarted"] == true {
        "Studio started the engine but the Play bridge did not finish connecting".into()
    } else {
        "Studio did not finish launching Play".into()
    };
    anyhow::anyhow!(
        "Timed out waiting for the {} session (server ready: {server}, clients connected: {clients}/{needed}). {reason}. Stop it with `rbx play -x` and start again; if the same timeout repeats, save and reopen this Studio with `rbx ro`.",
        plan.session_kind()
    )
}

/// What a test with a server of its own holds until that server runs, and
/// whether its players may start together with it: not while the sign-in is
/// about to be renewed. Studio without a window saves the place to a file of
/// its own.
fn server_turns(
    bridge: &BridgeServer,
    edit_runtime_id: &str,
    wait: PollWait<'_>,
) -> Result<(Vec<std::fs::File>, bool)> {
    use crate::project::workflows;
    let edit = bridge.studio_pid_for_runtime(BridgeTarget::Edit, edit_runtime_id)?;
    let mut turns = Vec::new();
    if crate::studio::headless::of(edit).is_none() {
        turns.push(workflows::test_server_turn(wait)?);
    }
    #[cfg(target_os = "linux")]
    if let Some(turn) = workflows::sign_in_turn::take_for_test(edit, wait)? {
        turns.push(turn);
        return Ok((turns, false));
    }
    Ok((turns, true))
}

fn launch_play_session(
    bridge: &BridgeServer,
    launch: &TestLaunch,
    plan: PlayLaunchPlan,
    is_expected: bool,
    wait: PollWait<'_>,
) -> Result<LaunchOutcome> {
    let own_windows = plan.players().is_some();
    #[cfg_attr(target_os = "macos", allow(unused_variables))]
    let (mut turns, together) = if own_windows {
        server_turns(bridge, &launch.edit_runtime_id, wait)?
    } else {
        (Vec::new(), false)
    };
    let mut watch = LaunchWatch::new(bridge, &launch.edit_runtime_id);
    #[cfg(any(windows, target_os = "linux"))]
    let _child_guard = own_windows.then(|| watch.protect_children(together));
    let own_game = watch.edit_pid.filter(|_| !own_windows);
    let mouse = own_game.and_then(|pid| {
        let edit = bridge.cached_bridge_info_for_target(BridgeTarget::Edit);
        crate::studio::game_mouse::start(
            pid,
            edit.map_or_else(|_| String::new(), |it| it.place_name.clone()),
        )
    });
    if own_windows {
        watch.hold_last_test();
    }
    if let Some(players) = plan.players()
        && !is_expected
        && let Some(engine) = watch.edit_pid.and_then(crate::studio::headless::of)
    {
        engine.expect_players(players)?;
    }
    let start_result = bridge.call_for_runtime_with_timeout(
        "startStopPlay",
        plan.request(launch),
        BridgeTarget::Edit,
        &launch.edit_runtime_id,
        None,
    )?;
    if let Some(outcome) = launch_status_outcome(&start_result, launch, plan, false, false)? {
        return Ok(outcome);
    }
    let started = Instant::now();
    let mut last_progress = started;
    let mut last_seen = (false, 0usize);
    let mut ask_again = started;
    let mut unseen = started;
    let slow_line = launch.every.rates().is_some();
    let slow_start = launch.every.needs_own_process();
    let mut arrived = 0;
    let mut given = started;
    let first = plan.players().map_or(0, first_players);
    watch.windows.players = first as usize;
    let mut later = plan.players().unwrap_or_default() - first;
    loop {
        let clients = test_launch_clients(bridge, launch);
        let server = clients
            .iter()
            .find(|entry| entry["role"] == BRIDGE_ROLE_PLAY_SERVER);
        let server_ready = server.is_some();
        let client_count = clients
            .iter()
            .filter(|entry| entry["role"] == BRIDGE_ROLE_PLAY_CLIENT)
            .count();
        if server_ready && client_count >= plan.clients_needed() {
            crate::studio::game_mouse::hand_over(mouse);
            let result = started_result(bridge, launch, plan, clients);
            return Ok(LaunchOutcome::Started(result));
        }
        if later > 0
            && client_count + later as usize >= plan.clients_needed()
            && let Some(server) = server.and_then(|server| server["runtimeId"].as_str())
        {
            add_players(bridge, server, later)?;
            watch.windows.players += later as usize;
            later = 0;
        }
        // The new windows are looked for always, but not during a question to Studio,
        // which can take a second on a busy computer. So most of the time none runs.
        let asked = Instant::now();
        if asked < ask_again {
            wait(PLAY_POLL / 10);
            continue;
        }
        let status =
            studio_play_status_for_runtime(bridge, &launch.edit_runtime_id, PLAY_POLL_LIMIT);
        let now = Instant::now();
        ask_again = now + PLAY_POLL.max((now - asked) * 2);
        unseen = unseen_since(unseen, asked, now, status.is_ok());
        let last_status = match &status {
            Ok(status) => {
                let serves = watch.serves();
                match launch_status_outcome(status, launch, plan, watch.begun, serves) {
                    Ok(None) => {}
                    Ok(Some(outcome)) => return Ok(outcome),
                    Err(error) => {
                        // Studio ends a test once one of its windows crashed.
                        if sessions::end_test_value(status).is_none() {
                            watch.look(Duration::ZERO)?;
                        }
                        return Err(error);
                    }
                }
                status.clone()
            }
            Err(error) => {
                watch.check_edit()?;
                json!({ "error": format!("{error:#}") })
            }
        };
        watch.observe(status.as_ref().ok(), &clients);
        // A window that waits for a slow network or a busy computer looks the
        // same as one that stands still, so the next try gets all its time.
        let tries_again =
            launch.first && !slow_start && started.elapsed() < START_RETRY_WINDOW * 9 / 10;
        if own_windows && let Some(reason) = watch.check_windows(&clients, tries_again)? {
            return Ok(LaunchOutcome::Ignored(reason));
        }
        if plan.start_was_ignored(unseen.elapsed(), watch.begun) {
            return Ok(LaunchOutcome::Ignored(format!(
                "no sign of the test {} s after the start request",
                plan.sign_timeout().as_secs()
            )));
        }
        if server_ready {
            turns.clear();
        }
        if (server_ready, client_count) != last_seen {
            last_seen = (server_ready, client_count);
            last_progress = Instant::now();
        }
        // A large place takes its time on a slow line.
        let carried = server
            .filter(|_| slow_line)
            .and_then(|server| server["pid"].as_u64())
            .map_or(0, |server| weak::carried(server as u32));
        if carried > arrived + weak::IDLE_KB {
            arrived = carried;
            last_progress = Instant::now();
        }
        let mut deadline = plan.start_deadline(started, last_progress);
        if slow_start {
            // A join takes a few seconds of work, here so many times over.
            let times = launch.every.slower.unwrap_or(1.0).min(4.0);
            deadline = deadline.max(last_progress + Duration::from_secs(60).mul_f64(times));
        }
        let now = Instant::now();
        if now >= deadline.max(given) {
            let overloaded = || crate::studio::bridge::overload().is_some();
            given = more_time(started, now, overloaded)
                .ok_or_else(|| start_timeout_error(plan, last_seen, &last_status))?;
        }
    }
}

/// Since when Studio has answered without showing the test it was asked for.
/// While it stands still it does not look at the request either, so that time
/// does not count.
fn unseen_since(since: Instant, asked: Instant, now: Instant, answered: bool) -> Instant {
    if answered { since + (now - asked) } else { now }
}

/// The way a running session was launched, from the Edit window's play
/// controller; None when Renium did not launch it.
fn running_session_plan(
    status: &Value,
    clients: &[Value],
    remembered: Option<PlayLaunchPlan>,
) -> Option<PlayLaunchPlan> {
    status
        .get("launchNonce")
        .and_then(Value::as_str)
        .filter(|nonce| !nonce.is_empty())?;
    match status.get("mode").and_then(Value::as_str)? {
        "play" => Some(PlayLaunchPlan::Play),
        "run" => Some(PlayLaunchPlan::Run),
        "multi" => status
            .get("players")
            .and_then(Value::as_u64)
            .and_then(|players| u32::try_from(players).ok())
            .or_else(|| remembered.and_then(PlayLaunchPlan::players))
            .or_else(|| {
                let connected = clients
                    .iter()
                    .filter(|entry| entry["role"] == BRIDGE_ROLE_PLAY_CLIENT)
                    .count();
                u32::try_from(connected).ok().filter(|count| *count > 0)
            })
            .map(PlayLaunchPlan::Multi),
        _ => None,
    }
}

#[test]
fn a_session_goes_on_as_it_was_launched() {
    let clients =
        [BRIDGE_ROLE_PLAY_SERVER, BRIDGE_ROLE_PLAY_CLIENT].map(|role| json!({ "role": role }));
    let two = Some(PlayLaunchPlan::Multi(2));
    for (status, remembered, plan) in [
        (json!({ "mode": "play" }), two, Some(PlayLaunchPlan::Play)),
        (json!({ "mode": "run" }), two, Some(PlayLaunchPlan::Run)),
        (
            json!({ "mode": "multi", "players": 3 }),
            two,
            Some(PlayLaunchPlan::Multi(3)),
        ),
        (json!({ "mode": "multi" }), two, two),
        (
            json!({ "mode": "multi" }),
            None,
            Some(PlayLaunchPlan::Multi(1)),
        ),
        (json!({ "mode": "other" }), two, None),
    ] {
        let mut ours = status.clone();
        ours["launchNonce"] = json!("n1");
        assert_eq!(
            running_session_plan(&ours, &clients, remembered),
            plan,
            "{status}"
        );
        assert_eq!(running_session_plan(&status, &clients, remembered), None);
    }
}

const RESTART_OUTSIDE_RENIUM: &str = "The running session was not started by Renium, so its mode and player count are unknown; it restarted as ordinary Play (add -p N or --mode to choose)";
const RESTART_NOTHING_KNOWN: &str = "No session was running and none started by this Renium daemon is known for this Edit window; it started ordinary Play (add -p N, --mode or --saves to choose)";

/// The session a start names itself. One player is ordinary Play; `--mode
/// play` beside it asks for a server of its own.
fn asked_plan(args: &StartStopPlayArgs) -> Option<PlayLaunchPlan> {
    match (args.players, args.mode.as_deref()) {
        (Some(1), None) | (None, Some("play")) => Some(PlayLaunchPlan::Play),
        (Some(players), _) => Some(PlayLaunchPlan::Multi(players)),
        (None, mode) => mode.map(|_| PlayLaunchPlan::Run),
    }
}

fn restart_plan(
    args: &StartStopPlayArgs,
    previous: Option<PlayLaunchPlan>,
    running: bool,
) -> (PlayLaunchPlan, Option<&'static str>) {
    if let Some(plan) = asked_plan(args) {
        return (plan, None);
    }
    match previous {
        // Device and network checks and trials need a client. Keep an existing multiplayer count.
        Some(PlayLaunchPlan::Run)
            if args.net.is_some()
                || args.pf.is_some()
                || args.trial.is_some()
                || args
                    .device
                    .as_deref()
                    .is_some_and(|device| !device::ends_simulation(device)) =>
        {
            (PlayLaunchPlan::Play, None)
        }
        Some(plan) => (plan, None),
        None if running => (PlayLaunchPlan::Play, Some(RESTART_OUTSIDE_RENIUM)),
        None => (PlayLaunchPlan::Play, Some(RESTART_NOTHING_KNOWN)),
    }
}

/// What a restart goes back to. An ordinary Play that had a server of its own
/// only for the scripts it tried is one again, but a player that was made
/// slower stays in a process of its own, without which it cannot be.
fn kept_plan(
    previous: Option<PlayLaunchPlan>,
    edit_runtime_id: &str,
    args: &StartStopPlayArgs,
) -> Option<PlayLaunchPlan> {
    let is_slower = || {
        let connections = sessions::connections(edit_runtime_id);
        !args.plain && connections.values().any(network::slows)
    };
    match previous {
        Some(PlayLaunchPlan::Multi(1))
            if sessions::was_lent_a_server(edit_runtime_id) && !is_slower() =>
        {
            Some(PlayLaunchPlan::Play)
        }
        previous => previous,
    }
}

fn restart_play_result(
    mut args: StartStopPlayArgs,
    bridge: &BridgeServer,
    wait: PollWait<'_>,
) -> Result<Value> {
    let edit_runtime_id = bridge
        .runtime_pin_for_selector(BridgeTarget::Edit, None)?
        .runtime_id;
    let state = PlayState::read(bridge, &edit_runtime_id, None)?;
    let running = state.is_running();
    let remembered = sessions::launched_as(&edit_runtime_id);
    let remembered_plan = remembered.map(|(plan, _)| plan);
    let previous = if running {
        running_session_plan(&state.status, &state.running, remembered_plan)
    } else {
        remembered_plan
    };
    let kept = remembered.map(|(_, saves)| saves).or_else(|| {
        saves::is_separate(bridge, &edit_runtime_id).then_some(Saves {
            mode: SavesMode::Copy,
            block_http: false,
        })
    });
    let saves = Saves {
        mode: args
            .saves
            .or(kept.map(|saves| saves.mode))
            .unwrap_or(SavesMode::Real),
        block_http: args.block_http || kept.is_some_and(|saves| saves.block_http),
    };
    args.fail_on_errors |= !args.plain && sessions::failed_on_errors(&edit_runtime_id);
    let tried = sessions::tried(&edit_runtime_id).filter(|_| args.trial.is_none());
    let previous = kept_plan(previous, &edit_runtime_id, &args);
    let (plan, note) = restart_plan(&args, previous, running);
    let _stopping = running.then(|| sessions::stopping(&edit_runtime_id, true));
    let stopped = if running {
        stop_studio_play_with_bridge_result(bridge, Ends::by(&args), wait)?
    } else {
        Value::Null
    };
    let restarted = stopped["ok"] == true;
    let device = device::launch_request(&args).or_else(|| {
        stopped
            .get("sessionDevice")
            .filter(|device| device.is_object())
            .cloned()
    });
    let mut result = start_play_with_retries(bridge, plan, saves, &args, device.as_ref(), wait)?;
    result["restarted"] = json!(restarted);
    take_closing(&mut result, &stopped);
    if let Some(note) = note {
        result["restartNote"] = json!(note);
    }
    if let Some(asked) = tried {
        result["trial"] = json!(format!(
            "none: this start has the project's scripts, the last one was with {asked}"
        ));
    }
    Ok(result)
}

#[cfg(windows)]
fn resolve_player_window(
    bridge: &BridgeServer,
    player: Option<&str>,
    viewport: Option<(i32, i32)>,
) -> Result<(input_inject::StudioWindow, i32, i32)> {
    let pid = bridge.studio_pid_for_selector(BridgeTarget::Client, player)?;
    let viewport = recover_client_viewport(bridge, player, pid, viewport)?;
    let window = input_inject::window_for_pid(pid, viewport)?;
    Ok((window, 0, 0))
}

fn client_viewport_size(bridge: &BridgeServer, player: Option<&str>) -> Option<(i32, i32)> {
    let result = bridge
        .call_for_selector("getMouseLocation", json!({}), BridgeTarget::Client, player)
        .ok()?;
    let width = result.get("viewportWidth").and_then(Value::as_f64)?;
    let height = result.get("viewportHeight").and_then(Value::as_f64)?;
    Some((width.round() as i32, height.round() as i32))
}

fn drawn_viewport_size(
    bridge: &BridgeServer,
    target: BridgeTarget,
    player: Option<&str>,
) -> Option<(i32, i32)> {
    let result = call_execute_luau(
        bridge,
        target,
        player,
        "local function screen() return game:GetService(\"GuiService\"):GetInsetArea(Enum.ScreenInsets.None) end\nlocal size = screen()\nfor _ = 1, 3 do\n\tgame:GetService(\"RunService\").RenderStepped:Wait()\n\tif screen() ~= size then return nil end\nend\nreturn { size.Width, size.Height }",
        "ReniumCaptureSize",
        1.0,
        0.5,
    )
    .ok()?;
    let size = result["results"][0].as_array()?;
    Some((
        size.first()?.as_f64()?.round() as i32,
        size.get(1)?.as_f64()?.round() as i32,
    ))
}

fn result_viewport_size(result: &Value) -> Option<(i32, i32)> {
    let width = result.get("viewportWidth").and_then(Value::as_f64)?;
    let height = result.get("viewportHeight").and_then(Value::as_f64)?;
    Some((width.round() as i32, height.round() as i32))
}

/// A game whose window was minimized before it ever had a size has a screen of 1x1.
fn without_size(viewport: Option<(i32, i32)>) -> bool {
    viewport.is_some_and(|(width, height)| width <= 1 || height <= 1)
}

#[cfg(test)]
thread_local! {
    /// The size that the window of a client has in a test once it is recovered.
    static RECOVERED: std::cell::Cell<Option<Option<(i32, i32)>>> = const { std::cell::Cell::new(None) };
}

/// Whether the game had no size and has one now.
fn gave_client_a_size(bridge: &BridgeServer, player: Option<&str>) -> Result<bool> {
    if !cfg!(any(windows, test)) {
        return Ok(false);
    }
    let viewport = client_viewport_size(bridge, player);
    if !without_size(viewport) {
        return Ok(false);
    }
    let pid = bridge.studio_pid_for_selector(BridgeTarget::Client, player)?;
    let recover = || {
        #[cfg(test)]
        if let Some(size) = RECOVERED.get() {
            return Ok(size);
        }
        recover_client_viewport(bridge, player, pid, viewport)
    };
    let viewport = recover()?;
    Ok(viewport.is_some() && !without_size(viewport))
}

#[cfg(windows)]
fn recover_client_viewport(
    bridge: &BridgeServer,
    player: Option<&str>,
    pid: u32,
    mut viewport: Option<(i32, i32)>,
) -> Result<Option<(i32, i32)>> {
    if !without_size(viewport) {
        return Ok(viewport);
    }
    input_inject::recover_stalled_window_for_pid(pid)?;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
        viewport = drawn_viewport_size(bridge, BridgeTarget::Client, player);
        if viewport.is_some() && !without_size(viewport) {
            break;
        }
    }
    Ok(viewport)
}

#[cfg(windows)]
fn input_delta(
    _bridge: &BridgeServer,
    _player: Option<&str>,
    _window: &input_inject::StudioWindow,
    _x: i32,
    _y: i32,
) -> (i32, i32) {
    (0, 0)
}

#[cfg(not(windows))]
fn recover_client_viewport(
    _bridge: &BridgeServer,
    _player: Option<&str>,
    _pid: u32,
    viewport: Option<(i32, i32)>,
) -> Result<Option<(i32, i32)>> {
    Ok(viewport)
}

/// Pointer input goes through the game's own virtual input: it moves the
/// game's mouse, so hover, `Mouse.Target` and ClickDetector events follow,
/// and the cursor and window focus stay untouched. RENIUM_INPUT_OS restores
/// window-level injection on Windows.
#[cfg_attr(not(windows), allow(dead_code))]
fn os_input_preferred() -> bool {
    cfg!(windows) && std::env::var_os("RENIUM_INPUT_OS").is_some_and(|value| value != "0")
}

/// Copies the plugin's note that a pointer event was delivered through a
/// hidden system element, where a player could not have clicked.
fn note_system_ui(result: &mut Value, response: &Value) {
    if let Some(through) = response
        .get("throughSystemUi")
        .filter(|value| !value.is_null())
    {
        result["throughSystemUi"] = through.clone();
    }
}

fn send_virtual_input(
    bridge: &BridgeServer,
    player: Option<&str>,
    actions: Vec<Value>,
) -> Result<Value> {
    let releases = actions.iter().any(|action| action["type"] == "release");
    let result = play_virtual_input(bridge, player, actions);
    if releases || result.is_err() {
        input::release_natively(bridge, player);
    }
    result
}

fn play_virtual_input(
    bridge: &BridgeServer,
    player: Option<&str>,
    actions: Vec<Value>,
) -> Result<Value> {
    let mut batches = VecDeque::from(
        if actions
            .first()
            .is_some_and(|a| a["profileSeconds"].is_number())
        {
            vec![actions]
        } else {
            split_virtual_input(actions)
        },
    );
    let mut merged = None;
    let mut held = HashSet::new();
    let mut opened = false;
    let mut sized = false;
    while let Some(batch) = batches.pop_front() {
        // A click is asked again until its target is up: a panel the action
        // before it opened needs no wait written before it. A refusal lets go
        // of every held key, so nothing may be held: not by this request, nor
        // by an earlier one, which the answers so far name.
        let keys_held = ["heldKeys", "heldButtons", "heldTouches"]
            .iter()
            .any(|key| {
                merged
                    .as_ref()
                    .and_then(|answer: &Value| answer.get(key))
                    .and_then(Value::as_array)
                    .is_some_and(|held| !held.is_empty())
            });
        let mut awaited = (held.is_empty() && !keys_held)
            .then(|| batch.first().filter(|action| is_click(action)))
            .flatten()
            .map(|click| (click["step"].as_u64(), TestClock::start()));
        let asked = TestClock::start();
        batch
            .iter()
            .for_each(|action| note_held_input(&mut held, action));
        let params = json!({ "actions": batch });
        let batch_wait_ms: u64 = batch
            .iter()
            .map(|action| match action["type"].as_str() {
                Some("wait" | "wait-for" | "touch-move" | "go") => {
                    action["ms"].as_u64().unwrap_or(0)
                }
                Some("drag") => action["ms"].as_u64().unwrap_or(0) + 2 * PRESS_ANSWER_MS,
                Some("click" | "right-click") => {
                    action["holdMs"].as_u64().unwrap_or(0) + 2 * PRESS_ANSWER_MS
                }
                Some("button") => PRESS_ANSWER_MS,
                _ => 0,
            })
            .sum();
        let profile = batch
            .first()
            .and_then(|a| a["profileSeconds"].as_f64())
            .unwrap_or_default();
        let timeout = Duration::from_millis(batch_wait_ms.saturating_add(15_000).max(30_000))
            + Duration::from_secs_f64(profile * 3.);
        let mut result = loop {
            let result = bridge
                .call_for_selector_with_timeout(
                    "sendVirtualInput",
                    params.clone(),
                    BridgeTarget::Client,
                    player,
                    Some(timeout),
                )
                .map_err(|error| {
                    if predates_input(&batch, &format!("{error:#}")) {
                        anyhow!(INPUT_NEEDS_RESTART)
                    } else {
                        error
                    }
                })?;
            let Some(failure) = virtual_input_failure(&batch, &result) else {
                break result;
            };
            if result["withoutSize"] == true && asked.seconds() < DRAWN_TARGET_WAIT {
                if gave_client_a_size(bridge, player)? {
                    sized = true;
                    awaited = awaited.map(|(step, _)| (step, TestClock::start()));
                } else {
                    pause(bridge, CLICK_TARGET_POLL);
                }
                continue;
            }
            let waits = awaited.is_some_and(|(step, clock)| {
                // What stands over the target while scripts still lay out a
                // new screen is no menu that somebody has to close.
                let answer = if sized { &Value::Null } else { &result };
                result.get("failedStep").and_then(Value::as_u64) == step
                    && click_target_may_appear(&failure.message, step, answer)
                    && clock.seconds() < target_wait(&failure.message)
            });
            if !waits {
                return Err(after_missed_look(failure, merged.as_ref()).into());
            }
            pause(bridge, CLICK_TARGET_POLL);
        };
        if let Some(native) = result
            .as_object_mut()
            .and_then(|answer| answer.remove("native"))
        {
            let index = native["index"].as_u64().unwrap_or_default() as usize;
            let only_open = !opened && starts_measuring_at(&batch, index);
            match input::play_natively(bridge, player, &native, only_open) {
                Ok(true) => batches.push_front(after_native_input(batch, index, native)),
                Ok(false) => {
                    opened = true;
                    batches.push_front(batch);
                    continue;
                }
                Err(error) => {
                    let release = vec![json!({ "type": "release" })];
                    let _ = send_virtual_input(bridge, player, release);
                    let what = match batch[index]["key"].as_str() {
                        Some(key) => key,
                        None if batch[index]["type"] == "dismiss" => "Escape",
                        None => "a click on Roblox's hotbar",
                    };
                    let step = batch[index]["step"].as_u64();
                    return Err(VirtualInputFailure {
                        message: format!(
                            "Renium could not send {what} to the Play client: {error:#}"
                        ),
                        step: step.map(|step| step as usize),
                    }
                    .into());
                }
            }
        }
        merged = Some(match merged {
            None => result,
            Some(previous) => merge_virtual_input_results(previous, result),
        });
    }
    merged.context("Virtual input needs at least one action")
}

/// Adds to a refusal what the last look before it ended on, where that was not
/// what it was to look at.
fn after_missed_look(
    mut failure: VirtualInputFailure,
    before: Option<&Value>,
) -> VirtualInputFailure {
    let last = before.and_then(|answer| answer["looks"].as_array()?.last());
    let view = last.and_then(|look| look["view"].as_str());
    if let Some(view) = view.filter(|view| !view.starts_with("on ")) {
        failure.message = format!("{}. The look before it: {view}", failure.message);
    }
    failure
}

fn is_click(action: &Value) -> bool {
    matches!(action["type"].as_str(), Some("click" | "right-click"))
}

/// Whether the time or frames of a measured batch start with the action at
/// `index`: asked again from its start, the batch then measures no wait for
/// what that action needed.
fn starts_measuring_at(batch: &[Value], index: usize) -> bool {
    (batch[0]["timed"] == true || batch[0]["profileSeconds"].is_number())
        && batch[..index]
            .iter()
            .all(|action| matches!(action["type"].as_str(), Some("wait" | "wait-for" | "move")))
}

/// What is left of a batch whose action at `index` the client handed back,
/// once `native` is played: that action, noted as sent, and all after it.
fn after_native_input(mut batch: Vec<Value>, index: usize, native: Value) -> Vec<Value> {
    let mut rest = batch.split_off(index);
    rest[0]["sent"] = native;
    rest
}

/// Virtual input the client refused: why, with what can be clicked instead
/// when a click target was hidden or covered, and the `step` that click's
/// command carried.
#[derive(Debug)]
pub(super) struct VirtualInputFailure {
    pub(super) message: String,
    pub(super) step: Option<usize>,
}

impl std::fmt::Display for VirtualInputFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for VirtualInputFailure {}

fn virtual_input_failure(batch: &[Value], result: &Value) -> Option<VirtualInputFailure> {
    if result.get("ok").and_then(Value::as_bool) != Some(false) {
        return None;
    }
    let message = result
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("Plugin API returned ok=false");
    let message = if predates_input(batch, message) {
        INPUT_NEEDS_RESTART
    } else {
        message
    };
    let said =
        named_key(batch, message).map(|key| format!("{message}. `inp key {key}` presses the key"));
    let message = said.as_deref().unwrap_or(message);
    Some(VirtualInputFailure {
        message: match result["open"].as_str() {
            Some(open) => format!("{message}. {open}"),
            None => with_clickable_now(message, result),
        },
        step: result
            .get("failedStep")
            .and_then(Value::as_u64)
            .map(|step| step as usize),
    })
}

/// The key a refused action names where nothing else is called that.
fn named_key<'a>(batch: &'a [Value], message: &str) -> Option<&'a str> {
    let names = batch.iter().filter_map(|action| {
        let name = action["path"].as_str().or(action["label"].as_str())?;
        input::names_key(name).then_some(name)
    });
    names.into_iter().find(|name| {
        message.starts_with(&format!("Path segment '{name}' matched nothing under "))
            || message.starts_with(&format!(
                "No visible Roblox button is labelled or named '{name}'"
            ))
    })
}

const INPUT_NEEDS_RESTART: &str = "This Studio runs an older Renium plugin than this input needs; restart Studio to load the installed one";

fn predates_input(batch: &[Value], message: &str) -> bool {
    message.contains("Unknown virtual input action ")
        || batch.iter().any(|action| {
            ["path", "toPath"].iter().any(|key| {
                action[key].as_str().is_some_and(|path| {
                    input::is_world_path(path)
                        && message == format!("Path '{path}' matched no GuiObject")
                })
            })
        })
}

const CLICKABLE_NOW_PATHS: usize = 12;
const CLICKABLE_NOW_CHARS: usize = 600;

#[test]
fn a_refused_click_tells_what_can_be_clicked() {
    let failed = |batch: Value, mut result: Value| {
        result["ok"] = json!(false);
        let batch = batch.as_array().unwrap();
        let failure = virtual_input_failure(batch, &result).unwrap();
        (failure.message, failure.step)
    };
    let hidden = json!({ "error": "Shop.Buy is hidden", "failedStep": 2, "clickable": ["Shop.Open", "Bag.Close"] });
    let told = "Shop.Buy is hidden. Clickable now: Shop.Open, Bag.Close";
    assert_eq!(failed(json!([]), hidden.clone()), (told.into(), Some(2)));
    let mut menu = hidden;
    menu["open"] = json!("Roblox's menu is open");
    assert_eq!(
        failed(json!([]), menu).0,
        "Shop.Buy is hidden. Roblox's menu is open"
    );
    let missing = json!({ "error": "Path segment 'Escape' matched nothing under PlayerGui" });
    assert_eq!(
        failed(json!([{ "path": "Escape" }]), missing).0,
        "Path segment 'Escape' matched nothing under PlayerGui. `inp key Escape` presses the key"
    );
    assert!(virtual_input_failure(&[], &json!({ "ok": true })).is_none());

    let many = Vec::from_iter((0..40).map(|at| format!("Shop.Shelf.Item{at}")));
    let listed = |paths: &[String]| {
        let told = with_clickable_now("gone", &json!({ "clickable": paths }));
        let (_, listed) = told.split_once(": ").unwrap();
        (listed.len(), listed.split(", ").count())
    };
    assert_eq!(listed(&many).1, CLICKABLE_NOW_PATHS);
    let long = Vec::from_iter(many.iter().map(|path| path.repeat(10)));
    let (length, count) = listed(&long);
    assert!(
        length <= CLICKABLE_NOW_CHARS && count == 3,
        "{length} {count}"
    );
}

/// `message` followed by the GUI paths the client says take a click now
/// (`source.clickable`, nearest to the refused target first), so a retry
/// needs no `ui` call: at most twelve paths and about 600 characters. The
/// message is returned as it is when nothing is clickable.
fn with_clickable_now(message: &str, source: &Value) -> String {
    let mut listed = String::new();
    let paths = source
        .get("clickable")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .take(CLICKABLE_NOW_PATHS);
    for path in paths {
        let separator = if listed.is_empty() { "" } else { ", " };
        if listed.len() + separator.len() + path.len() > CLICKABLE_NOW_CHARS {
            break;
        }
        listed.push_str(separator);
        listed.push_str(path);
    }
    if listed.is_empty() {
        return message.to_string();
    }
    format!("{message}. Clickable now: {listed}")
}

/// How long a click waits for its target to exist, show and be reachable.
const CLICK_TARGET_WAIT: f64 = 2.0;
/// The same where the window has yet to draw it, as on a busy computer.
const DRAWN_TARGET_WAIT: f64 = 8.0;
const CLICK_TARGET_POLL: Duration = Duration::from_millis(150);

const PRESS_ANSWER_MS: u64 = 1_500;

const NOT_DRAWN_YET: &str = " is not drawn yet: ";

fn target_wait(refusal: &str) -> f64 {
    if refusal.contains(NOT_DRAWN_YET) {
        DRAWN_TARGET_WAIT
    } else {
        CLICK_TARGET_WAIT
    }
}

/// Whether a click was refused before it was sent for a reason that time can
/// mend: the target is not there yet, not shown yet or still covered. Before
/// the first click nothing was sent that could put its target there or close
/// the menu over it.
fn click_target_may_appear(message: &str, step: Option<u64>, answer: &Value) -> bool {
    if step <= Some(1) {
        return answer["open"].is_null()
            && message.starts_with("GUI element ")
            && [NOT_DRAWN_YET, " is not visible: ", " is covered by "]
                .iter()
                .any(|reason| message.contains(reason));
    }
    [
        NOT_DRAWN_YET,
        " is not visible: ",
        " is not on screen; ",
        " is covered by ",
        " not found under ",
        " matched nothing under ",
        "PlayerGui is not available",
        "LocalPlayer is not available",
    ]
    .iter()
    .any(|reason| message.contains(reason))
}

/// Keeps `held` as the keys and buttons a batch leaves down.
fn note_held_input(held: &mut HashSet<String>, action: &Value) {
    let name = match action["type"].as_str() {
        Some("key") => format!("key {}", action["key"]),
        Some("button") => format!("button {}", action["button"]),
        Some("touch") => format!("finger {}", action["finger"]),
        _ => return,
    };
    if action["down"] == true {
        held.insert(name);
    } else {
        held.remove(&name);
    }
}

/// One bridge call answers within thirty seconds, so a batch whose waits
/// add up to more than this goes to the client as consecutive calls; keys
/// and buttons held at the end of a call stay held into the next one. A
/// verified click starts a call of its own while nothing is held, so a click
/// that has to wait for its target is asked again with nothing run twice.
const MAX_VIRTUAL_CALL_WAIT_MS: u64 = 25_000;

fn split_virtual_input(actions: Vec<Value>) -> Vec<Vec<Value>> {
    let timed = actions.first().is_some_and(|a| a["timed"] == true);
    let mut batches: Vec<Vec<Value>> = vec![Vec::new()];
    let mut waited = 0;
    let mut held = HashSet::new();
    for action in actions {
        let wait = action["ms"]
            .as_u64()
            .or(action["holdMs"].as_u64())
            .unwrap_or(0);
        let awaited_click = is_click(&action) && held.is_empty();
        if (awaited_click || waited + wait > MAX_VIRTUAL_CALL_WAIT_MS)
            && !batches.last().is_some_and(Vec::is_empty)
        {
            batches.push(Vec::new());
            waited = 0;
        }
        note_held_input(&mut held, &action);
        waited += wait;
        if let Some(batch) = batches.last_mut() {
            batch.push(action);
        }
    }
    if timed {
        for batch in batches.iter_mut().skip(1) {
            batch[0]["timed"] = json!(true);
        }
    }
    batches
}

/// The answer for a batch sent as several calls: counts add up, the observed
/// keys accumulate and the last call reports what is still held.
pub(super) fn merge_virtual_input_results(previous: Value, last: Value) -> Value {
    let mut merged = last;
    let count = |value: &Value, key: &str| value.get(key).and_then(Value::as_u64);
    merged["actions"] =
        json!(count(&previous, "actions").unwrap_or(0) + count(&merged, "actions").unwrap_or(0));
    for key in ["verifiedClicks", "unconfirmedClicks"] {
        if let Some(clicks) = count(&previous, key) {
            merged[key] = json!(clicks + count(&merged, key).unwrap_or(0));
        }
    }
    for key in ["actionUnixMs", "profile"] {
        if let Some(first) = previous.get(key).filter(|v| !v.is_null()) {
            merged[key] = first.clone();
        }
    }
    for key in ["matches", "skipped", "hits", "walks", "looks"] {
        if let Some(earlier) = previous[key].as_array() {
            merged[key] = earlier
                .iter()
                .chain(merged[key].as_array().into_iter().flatten())
                .cloned()
                .collect();
        }
    }
    if merged.get("coreGui").is_none_or(Value::is_null)
        && let Some(report) = previous.get("coreGui").filter(|report| !report.is_null())
    {
        merged["coreGui"] = report.clone();
    }
    if previous.get("textObserved") == Some(&Value::Bool(false)) {
        merged["textObserved"] = json!(false);
    }
    if let Some(observed) = previous.get("keysObserved").and_then(Value::as_object) {
        let current = merged["keysObserved"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        let mut all = observed.clone();
        all.extend(current);
        merged["keysObserved"] = Value::Object(all);
    }
    if let Some(through) = previous.get("throughSystemUi").and_then(Value::as_array) {
        let mut all = through.clone();
        all.extend(
            merged["throughSystemUi"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
        );
        merged["throughSystemUi"] = Value::Array(all);
    }
    merged
}

/// The device simulation state of the selected Edit window.
fn studio_capture_status(bridge: &BridgeServer) -> Option<Value> {
    let result = bridge
        .call_for_target(
            "deviceSimulator",
            json!({ "action": "capture-status", "details": true, "includeSettle": true }),
            BridgeTarget::Edit,
        )
        .ok()?;
    ensure_plugin_api_ok(&result).ok()?;
    Some(result)
}

#[cfg(windows)]
fn set_capture_probe_phase(
    bridge: &BridgeServer,
    target: BridgeTarget,
    player: Option<&str>,
    phase: u8,
    colors: &[u32],
) -> Result<()> {
    let action = match phase {
        0 => "start",
        1 => "phase",
        2 => "stop",
        _ => bail!("Invalid capture probe phase {phase}"),
    };
    let result = bridge.call_for_selector(
        "captureViewportProbe",
        json!({ "action": action, "colors": colors }),
        target,
        player,
    )?;
    ensure_plugin_api_ok(&result)
}

/// Has an engine without a window load what a player sees while the request for
/// a picture of it waits for something else, `seconds` at most.
pub(crate) fn load_view(bridge: &BridgeServer, player: Option<&str>, seconds: f64) {
    let pid = bridge.studio_pid_for_selector(BridgeTarget::Client, player);
    let engine = pid
        .ok()
        .and_then(|pid| Some((crate::studio::headless::of(pid)?, pid)));
    if let Some((engine, pid)) = engine.filter(|(engine, _)| engine.is_windowless()) {
        thread::spawn(move || engine.view(pid, true)?.load(seconds));
    }
}

/// The 3D view of `target` in the window that shows it: in `studio` that of
/// Edit, which also shows a player of Play Solo, and else a player's own.
fn capture_window(
    bridge: &BridgeServer,
    studio: bool,
    target: BridgeTarget,
    player: Option<&str>,
) -> Result<input_inject::StudioWindow> {
    let (window, player) = match studio {
        true => (BridgeTarget::Edit, None),
        false => (BridgeTarget::Client, player),
    };
    let pid = bridge.studio_pid_for_selector(window, player)?;
    if let Some(view) = input_inject::windowless(pid, target == BridgeTarget::Client) {
        return view;
    }
    #[cfg(windows)]
    {
        let runtime = bridge.runtime_pin_for_selector(target, player)?;
        input_inject::verified_studio_window_for_pid(pid, &runtime.runtime_id, |phase, colors| {
            set_capture_probe_phase(bridge, target, player, phase, colors)
        })
    }
    #[cfg(not(windows))]
    input_inject::studio_window(pid)
}

/// Whether the selected Studio runs without a window.
fn is_windowless(bridge: &BridgeServer) -> bool {
    let edit = bridge.studio_pid_for_selector(BridgeTarget::Edit, None);
    edit.is_ok_and(|pid| crate::studio::headless::of(pid).is_some())
}

fn input_target(bridge: &BridgeServer, player: Option<&str>, params: Value) -> Result<Value> {
    let bounds =
        bridge.call_for_selector("getGuiBounds", params.clone(), BridgeTarget::Client, player)?;
    match virtual_input_failure(&[params], &bounds) {
        Some(failure) => Err(failure.into()),
        None => Ok(bounds),
    }
}

/// What `read` tells of a target on a screen that has just got its size. Scripts
/// that place their UI by that size, such as the chat, do so a moment later, and
/// what stands over the target until then goes away.
fn once_laid_out(bridge: &BridgeServer, read: impl Fn() -> Result<Value>) -> Result<Value> {
    let clock = TestClock::start();
    loop {
        let bounds = read()?;
        let may_go = bounds["refusal"]
            .as_str()
            .is_some_and(|refusal| click_target_may_appear(refusal, None, &bounds));
        if !may_go || clock.seconds() >= CLICK_TARGET_WAIT {
            return Ok(bounds);
        }
        pause(bridge, CLICK_TARGET_POLL);
    }
}

fn gui_input_bounds(
    bridge: &BridgeServer,
    player: Option<&str>,
    path: Option<&str>,
    id: Option<&str>,
) -> Result<(Value, f64, f64)> {
    let read = || {
        let params = json!({ "path": path, "id": id, "scroll": true, "rest": true });
        input_target(bridge, player, params)
    };
    let bounds = read()?;
    let bounds =
        if without_size(result_viewport_size(&bounds)) && gave_client_a_size(bridge, player)? {
            once_laid_out(bridge, read)?
        } else {
            bounds
        };
    if let Some(refusal) = bounds["refusal"].as_str() {
        bail!("{}", with_clickable_now(refusal, &bounds));
    }
    let x = bounds
        .get("x")
        .and_then(Value::as_f64)
        .context("getGuiBounds returned no x")?;
    let y = bounds
        .get("y")
        .and_then(Value::as_f64)
        .context("getGuiBounds returned no y")?;
    Ok((bounds, x, y))
}

/// `gui_input_bounds` for a client that may have just joined: it builds its
/// PlayerGui a moment after it connects, so a path that matches nothing yet
/// is asked for as long as that of a click.
fn gui_input_bounds_settled(
    bridge: &BridgeServer,
    player: Option<&str>,
    path: Option<&str>,
    id: Option<&str>,
) -> Result<(Value, f64, f64)> {
    let clock = TestClock::start();
    loop {
        match gui_input_bounds(bridge, player, path, id) {
            Err(error)
                if error.to_string().contains("matched nothing under")
                    && clock.seconds() < CLICK_TARGET_WAIT =>
            {
                pause(bridge, CLICK_TARGET_POLL);
            }
            outcome => return outcome,
        }
    }
}

pub(crate) fn press_result(args: &PressArgs, bridge: &BridgeServer) -> Result<Value> {
    let player = args.player.as_deref();
    if let Some(player) = player {
        wait_for_player_bridge(bridge, player, args.bridge.wait_seconds)?;
    }
    let path = args.path.as_deref().map(|path| {
        if args.world && !input::is_world_path(path) {
            format!("Workspace.{path}")
        } else {
            path.to_string()
        }
    });
    let (bounds, x, y) =
        gui_input_bounds_settled(bridge, player, path.as_deref(), args.id.as_deref())?;
    let mut click =
        input::click_command(path.as_deref().unwrap_or_default(), args.right, args.hold);
    click["id"] = json!(args.id);
    click["rested"] = json!(true);
    let response = send_virtual_input(bridge, player, vec![click])?;
    let mut result = json!({
        "ok": true,
        "action": "press",
        "target": bounds["fullName"],
        "ordinalPath": bounds["ordinalPath"],
        "id": bounds["id"],
        "matchedCount": bounds["matchedCount"],
        "viewportX": x,
        "viewportY": y,
        "inputMethod": "virtual",
    });
    if let Some(note) = response["hits"][0].get("note") {
        result["note"] = note.clone();
    }
    note_system_ui(&mut result, &response);
    Ok(result)
}

/// A key can be held for a minute; the plugin runs each wait for at most
/// ten seconds, so longer holds are several waits.
pub(super) const MAX_KEY_HOLD_MS: u64 = 60_000;

/// The wait actions that pause a client for `ms` (a minute at most), each
/// within the plugin's ten-second wait.
pub(super) fn virtual_wait_actions(ms: u64) -> Vec<Value> {
    let mut actions = Vec::new();
    let mut remaining = ms.min(MAX_KEY_HOLD_MS);
    while remaining > 0 {
        let step = remaining.min(MAX_VIRTUAL_WAIT_MS);
        actions.push(json!({ "type": "wait", "ms": step }));
        remaining -= step;
    }
    actions
}
const MAX_VIRTUAL_WAIT_MS: u64 = 10_000;

pub(crate) fn ui_result(args: &UiArgs, bridge: &BridgeServer) -> Result<Value> {
    let player = args.player.as_deref();
    if let Some(player) = player {
        wait_for_player_bridge(bridge, player, args.bridge.wait_seconds)?;
    }
    let path = args.path();
    let read = || {
        bridge.call_for_selector(
            "getGuiInventory",
            json!({
                "path": path,
                "properties": path.as_ref().map(|_| UI_PROPERTIES),
                "depth": args.depth.min(1000),
                "limit": args.limit,
                "include": args.include,
                "includeOffscreen": args.include_offscreen,
                "look": path.is_some(),
            }),
            BridgeTarget::Client,
            player,
        )
    };
    let mut result = read()?;
    ensure_plugin_api_ok(&result)?;
    if result["withoutSize"].take() == true && gave_client_a_size(bridge, player)? {
        result = read()?;
        ensure_plugin_api_ok(&result)?;
    }
    let wrong = looks::lines(&json!({ "lines": result["looksWrong"].take() }), None);
    result["looksWrong"] = json!(looks::told(
        bridge,
        wrong,
        (path.as_deref() != Some("PlayerGui")).then_some(looks::MOST_LINES)
    ));
    Ok(compact_json(result))
}

pub(crate) fn type_result(args: &TypeArgs, bridge: &BridgeServer) -> Result<Value> {
    let player = args.player.as_deref();
    if let Some(player) = player {
        wait_for_player_bridge(bridge, player, args.bridge.wait_seconds)?;
    }
    #[cfg(windows)]
    if os_input_preferred() {
        let (pressed, click, viewport) = if let Some(path) = args.path.as_ref() {
            let (bounds, x, y) = gui_input_bounds_settled(bridge, player, Some(path), None)?;
            if bounds.get("className").and_then(Value::as_str) != Some("TextBox") {
                bail!("{path} is not a TextBox");
            }
            (
                bounds
                    .get("fullName")
                    .cloned()
                    .unwrap_or_else(|| Value::String(path.clone())),
                Some((x.round() as i32, y.round() as i32)),
                result_viewport_size(&bounds),
            )
        } else {
            (Value::Null, None, client_viewport_size(bridge, player))
        };
        let (window, offset_x, offset_y) = resolve_player_window(bridge, player, viewport)?;
        let _shield = input_inject::input_shield(&window)?;
        if let Some((x, y)) = click {
            let (delta_x, delta_y) = input_delta(bridge, player, &window, x, y);
            input_inject::post_mouse_click(
                &window,
                x + offset_x + delta_x,
                y + offset_y + delta_y,
                false,
                30,
            )?;
            thread::sleep(Duration::from_millis(250));
        }
        input_inject::post_text(&window, &args.text)?;
        if args.enter {
            let enter = input_inject::resolve_key("Enter")?;
            input_inject::post_key(&window, &enter, 40)?;
        }
        return Ok(json!({
            "ok": true,
            "action": "type",
            "chars": args.text.chars().count(),
            "focused": pressed,
            "enter": args.enter,
            "inputMethod": "os",
            "window": window.label,
        }));
    }
    let mut pressed = Value::Null;
    let mut actions = Vec::new();
    if let Some(path) = args.path.as_ref() {
        let (bounds, _, _) = gui_input_bounds_settled(bridge, player, Some(path), None)?;
        if bounds.get("className").and_then(Value::as_str) != Some("TextBox") {
            bail!("{path} is not a TextBox");
        }
        pressed = bounds
            .get("fullName")
            .cloned()
            .unwrap_or_else(|| Value::String(path.clone()));
        actions.push(json!({
            "type": "focus",
            "id": bounds.get("id").context("The target TextBox has no stable id")?,
        }));
    }
    actions.push(json!({ "type": "text", "text": args.text }));
    if args.enter {
        actions.extend([
            json!({ "type": "wait", "ms": 0 }),
            json!({ "type": "key", "key": "Return", "down": true }),
            json!({ "type": "wait", "ms": 40 }),
            json!({ "type": "key", "key": "Return", "down": false }),
        ]);
    }
    let response = send_virtual_input(bridge, player, actions)?;
    let mut result = json!({
        "ok": true,
        "action": "type",
        "chars": args.text.chars().count(),
        "focused": pressed,
        "enter": args.enter,
        "inputMethod": "virtual",
    });
    if let Some(observed) = response.get("textObserved").and_then(Value::as_bool) {
        result["textObserved"] = json!(observed);
    }
    Ok(result)
}

/// A condition in paths is checked by the client that reads it.
fn check_condition(condition: &str) -> Result<()> {
    if screen_condition(condition) {
        return Ok(());
    }
    wait_condition_body(condition).map(drop)
}

/// The condition of `rbx wait`. The server has no screen, so there one that
/// could name a place on it is Luau.
fn asked_condition(args: &WaitUntilArgs) -> String {
    match args.server && screen_condition(&args.condition) {
        true => format!("({})", args.condition),
        false => args.condition.clone(),
    }
}

/// The body of the probe function a wait runs each check: a single expression
/// is returned from it, and a chunk (statements with their own `return`) runs
/// as is.
fn wait_condition_body(condition: &str) -> Result<String> {
    returning_body(condition, "condition")
}

/// A Luau expression, several of them or a chunk made into a chunk that
/// returns what they give, for a read after another operation.
pub(crate) fn returning_luau_body(code: &str, what: &str) -> Result<String> {
    returning_body(code, what).or_else(|error| {
        let several = format!("return {code}\n");
        validate_luau_syntax(&several).map_or(Err(error), |()| Ok(several))
    })
}

/// The body of the one-shot observation a wait evaluates once its condition
/// holds.
fn wait_result_body(result: &str) -> Result<String> {
    returning_luau_body(result, "result expression")
}

fn returning_body(source: &str, label: &str) -> Result<String> {
    let expression = format!("return ({source}\n)");
    match validate_luau_syntax(&expression) {
        Ok(()) => Ok(expression),
        Err(expression_error) => {
            if validate_luau_syntax(source).is_ok() {
                return Ok(source.to_string());
            }
            Err(expression_error.context(format!(
                "The {label} is neither a Luau expression nor a chunk that returns one"
            )))
        }
    }
}

/// One bounded runner slice of a wait: polls the condition until it holds or
/// the slice ends. A met condition returns `true, tostring(value)`, and with a
/// result body also whether that body ran cleanly plus its value or error, so
/// the observation reaches the daemon through the runner's own serialization.
/// An unmet one returns `false`, its value or error and whether the loaded
/// game (only a client tells when it is) gave that same error for the whole
/// slice; with `strict` the first error ends the slice. After those comes what
/// `look` returns at the end of the slice, for a condition that does not yield.
fn wait_probe_code(
    body: &str,
    look: Option<&str>,
    result_body: Option<&str>,
    slice: f64,
    interval: f64,
    strict: bool,
) -> String {
    let shown = play_names::shown_in_luau("value");
    let met = match result_body {
        Some(result_body) => format!(
            "\t\t\treturn true, {shown}, pcall(function()\n\
             {result_body}\n\
             \t\t\tend)"
        ),
        None => format!("\t\t\treturn true, {shown}"),
    };
    let looked = look.map_or_else(String::new, |look| {
        format!(
            "\t\t\tlocal seen\n\
             \t\t\tif instant then task.spawn(function() seen = table.pack(pcall(function()\n\
             {look}\n\
             \t\t\tend)) end) end\n\
             \t\t\tif seen and seen[1] then return false, value, lastError ~= false, table.unpack(seen, 2, seen.n) end\n"
        )
    });
    format!(
        "local deadline = os.clock() + {slice}\n\
         local lastError\n\
         local function isLoaded() return game:GetService('RunService'):IsServer() or game:IsLoaded() end\n\
         \twhile true do\n\
         \t\tlocal returned, ok, value = false, false, 'the condition has not returned yet'\n\
         \t\tlocal check = task.spawn(function()\n\
         \t\t\tok, value = pcall(function()\n\
         {body}\n\
         \t\t\tend)\n\
         \t\t\treturned = true\n\
         \t\tend)\n\
         \t\tlocal instant = returned\n\
         \t\twhile not returned and os.clock() < deadline + {WAIT_PROBE_OVERRUN_SECONDS} do task.wait() end\n\
         \t\tif ok and value then\n\
         {met}\n\
         \t\tend\n\
         \t\tif not returned then pcall(task.cancel, check) end\n\
         \t\tvalue = {shown}\n\
         \t\tlocal failed = returned and not ok\n\
         \t\tif failed and {strict} then return false, value, true end\n\
         \t\tlastError = failed and isLoaded() and (lastError == nil or lastError == value) and value\n\
         \t\tif os.clock() >= deadline then\n\
         {looked}\
         \t\t\treturn false, value, lastError ~= false\n\
         \t\tend\n\
         \t\ttask.wait(math.min({interval}, deadline - os.clock()))\n\
         \tend",
    )
}

/// The wait record for a met condition. With a result expression, a clean
/// evaluation adds `result`; a failing one turns the record into a failure
/// that still says the condition was met, so the caller does not wait again.
fn met_condition_result(
    args: &WaitUntilArgs,
    value: &Value,
    observed: Option<Result<(Value, Option<String>), String>>,
    elapsed: f64,
) -> Value {
    let mut record = json!({
        "ok": true,
        "action": "wait",
        "condition": args.condition,
        "value": value,
        "elapsedSeconds": elapsed,
    });
    let failed = match observed {
        None => None,
        Some(Ok((result, failed))) => {
            record["result"] = result;
            failed
        }
        Some(Err(error)) => Some(format!("the result expression failed: {error}")),
    };
    if let Some(failed) = failed {
        record["ok"] = json!(false);
        record["conditionMet"] = json!(true);
        record["error"] = json!(format!("The condition was met, but {failed}"));
    }
    record
}

/// A duration given in place of a condition: `30`, `30s`, `500ms` or `2m`. A
/// bare number from 1000 on is milliseconds, as in `inp`.
pub(crate) fn fixed_wait_seconds(condition: &str) -> Option<f64> {
    let text = condition.trim();
    let unit_start = text
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(unit_start);
    let value: f64 = number.parse().ok()?;
    let seconds = match unit.trim() {
        "" if value >= 1000.0 => value / 1000.0,
        "" | "s" => value,
        "ms" => value / 1000.0,
        "m" => value * 60.0,
        _ => return None,
    };
    (seconds > 0.0).then_some(seconds)
}

/// The duration that `rbx wait` was given in place of a condition. A bare
/// number that could be either has to say what it means.
fn fixed_wait(condition: &str) -> Result<Option<f64>> {
    let text = condition.trim();
    let Some(seconds) = fixed_wait_seconds(text) else {
        return Ok(None);
    };
    anyhow::ensure!(
        seconds <= 60.0 || text.ends_with(['s', 'm']),
        "write {text}ms or {text}s: a bare number over 60 needs its unit"
    );
    run_limit(seconds).map(Some)
}

/// `rbx wait 30s` waits that long and nothing else: a sampler's window, or
/// time for the game to move on, without a condition that never holds. A test
/// passes them itself. What it does not pass, and all of it without one, is
/// time in which this process sleeps.
fn fixed_wait_result(condition: &str, seconds: f64, bridge: &BridgeConnectionArgs) -> Value {
    let started = Instant::now();
    let passed = can_ask_daemon(false)
        .then(|| {
            daemon_result(
                op::WAIT,
                None,
                json!({ "condition": condition, "timeout": seconds }),
                false,
                Some(bridge),
            )
        })
        .and_then(Result::ok)
        .and_then(|passed| passed["waitedSeconds"].as_f64());
    let mut waited = passed.unwrap_or(0.0).max(started.elapsed().as_secs_f64());
    if waited < seconds {
        let left = Duration::from_secs_f64(seconds - waited);
        thread::sleep(left);
        waited += left.as_secs_f64();
    }
    json!({ "ok": true, "action": "wait", "waitedSeconds": waited })
}

/// Lets this many seconds of the running test pass, in turns with other waits.
/// Answers how many did: none without a test, less when it ends.
pub(crate) fn pass_time(bridge: &BridgeServer, seconds: f64) -> f64 {
    let Some(play) = bridge.play_runtime_for_selector(BridgeTarget::Main, None) else {
        return 0.0;
    };
    let lane = crate::studio::bridge::waits_gate(&play);
    let clock = TestClock::start();
    loop {
        let left = seconds - clock.seconds();
        if left <= 0.0 {
            return clock.seconds();
        }
        let slice = left.min(WAIT_PROBE_SLICE_SECONDS);
        let passed = wait_turn(bridge, &lane, &clock).and_then(|_turn| {
            bridge.call_for_selector_with_timeout(
                "passTime",
                json!({ "seconds": slice }),
                BridgeTarget::Main,
                None,
                Some(Duration::from_secs_f64(slice + WAIT_PROBE_OVERRUN_SECONDS)),
            )
        });
        if passed.is_err() {
            return clock.seconds();
        }
    }
}

/// `pass_time` that lasts as long where no test runs.
fn pause(bridge: &BridgeServer, length: Duration) {
    let left = length.as_secs_f64() - pass_time(bridge, length.as_secs_f64());
    thread::sleep(Duration::from_secs_f64(left.max(0.0)));
}

/// A player's death before the wait for it begins: a chunk is handed a living
/// character, so the condition would wait for the next one.
fn past_death(args: &WaitUntilArgs, bridge: &BridgeServer) -> Option<LuauTaskOutcome> {
    static DEATH: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?:\bhum\((?:me|p(\d+))?\)|\b(?:me|LocalPlayer|p(\d+))\.Character\b[^<=]*)\.Health\s*(?:<=?|==)\s*[01]\b",
        )
        .expect("valid death pattern")
    });
    let named = DEATH.captures(&args.condition)?;
    if args.waited > 0. {
        return None;
    }
    let player = named.get(1).or(named.get(2)).map(|number| number.as_str());
    let player = player.or(args.player.as_deref());
    let state = bridge.call_for_selector_with_timeout(
        "playerState",
        json!({}),
        BridgeTarget::Client,
        player,
        Some(Duration::from_secs(2)),
    );
    let died = state.ok()?["died"].take();
    let respawned = died["respawned"] == true;
    let after = died["after"].as_f64();
    let ago = after.filter(|after| !respawned || *after < 15.)?.round();
    Some(LuauTaskOutcome {
        success: true,
        detail: json!(format!(
            "{} died {ago} s ago and has {}respawned",
            died["name"].as_str()?,
            if respawned { "" } else { "not " }
        )),
        ..Default::default()
    })
}

/// Runs a wait, or with `slice` the part of an Edit wait after `waited`
/// seconds, which answers `polling` while the wait goes on. A condition that
/// has to run elsewhere answers `runWith` with the parameters for that. A wait
/// ends early only on an error that lasts whatever the game does.
pub(crate) fn wait_until_result(args: &WaitUntilArgs, bridge: &BridgeServer) -> Result<Value> {
    let client = args.client || args.player.is_some();
    let player = args.player.as_deref();
    let target = if args.server {
        BridgeTarget::Server
    } else {
        BridgeTarget::main_or_client(client)
    };
    if let Some(player) = player {
        wait_for_player_bridge(bridge, player, args.bridge.wait_seconds)?;
    }
    if !args.timeout.is_finite() || !args.interval.is_finite() {
        bail!("--timeout and --interval must be finite numbers");
    }
    let on_screen = target == BridgeTarget::Client && screen_condition(&args.condition);
    let body = (!on_screen).then(|| wait_condition_body(&args.condition));
    let body = body.transpose()?.unwrap_or_default();
    let result_body = args
        .result
        .as_deref()
        .map(|result| wait_result_body(result).map(play_names::keeps_good_values))
        .transpose()?;
    let settles = target == BridgeTarget::Client && result_body.is_some() && !args.screen.no_settle;
    let play = bridge.play_runtime_for_selector(target, player);
    let mut past = play.as_ref().and_then(|_| past_death(args, bridge));
    let in_probe = result_body
        .as_deref()
        .filter(|_| !settles && !on_screen && past.is_none());
    let explains = || play_names::Explainer::new(bridge, target, player);
    let mut explainer = explains();
    let timeout = args.timeout.max(0.1);
    let polled = args
        .slice
        .map_or(timeout, |slice| timeout.min(args.waited + slice));
    let interval = args.interval.clamp(0.05, WAIT_PROBE_SLICE_SECONDS);
    let clock = TestClock::start();
    let elapsed = || args.waited + clock.seconds();
    let mut next_look = if args.waited < 1.0 {
        0.0
    } else {
        f64::INFINITY
    };
    let mut first = true;
    let mut watch = pushed::Watch::default();
    let lane = play.map(|runtime| crate::studio::bridge::waits_gate(&runtime));
    let mut near_module = None;
    let parts = (!on_screen).then(|| wait_parts::ConditionParts::read(&body));
    let parts = parts.flatten();
    let look = parts.as_ref().map(wait_parts::ConditionParts::probe);
    let mut went = wait_parts::Went::after(args.waited);
    let read_result = |body: &str| {
        let code = format!("return pcall(function()\n{body}\nend)");
        run_luau_task(bridge, target, player, &code, DEFAULT_LUAU_TIMEOUT_SECONDS)
    };
    // What the result body returned, `true` and its values, or `false` and its
    // error, with what a read that failed there could have meant.
    let observed = |body: &str, unnamed: &[Value], returned: &[Value]| {
        let mut explainer = explains();
        explainer.unnamed = unnamed.to_vec();
        let mut value = returned_value(&json!({ "results": returned.get(1..) }));
        if returned.first() == Some(&json!(true)) {
            explainer.explain_fields(body, &mut value);
            return Ok((value, explainer.failed_values()));
        }
        let error = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_string);
        let said = explainer.said(body, &error);
        Err(said.map_or(error.clone(), |said| format!("{error}; {said}")))
    };
    loop {
        let turn = lane.as_deref().map(|lane| wait_turn(bridge, lane, &clock));
        let turn = turn.transpose()?;
        // What a script did before it ended gets one more check.
        let ended = watch.ended();
        let slice = if ended {
            0.0
        } else {
            (polled - elapsed()).clamp(0.0, WAIT_PROBE_SLICE_SECONDS)
        };
        let probed = if let Some(died) = past.take() {
            Ok((died, Value::Null))
        } else if on_screen {
            let request = json!({ "wait": args.condition, "seconds": slice, "first": first });
            read_screen(bridge, player, request).map(|mut seen| {
                let outcome = LuauTaskOutcome {
                    success: seen["met"] == true,
                    detail: seen["state"].take(),
                    ..Default::default()
                };
                (outcome, seen)
            })
        } else {
            let look = look.as_deref();
            let code = wait_probe_code(&body, look, in_probe, slice, interval, args.strict);
            let limit = wait_probe_run_limit(slice, timeout - elapsed(), in_probe.is_some());
            run_luau_task(bridge, target, player, &code, limit)
                .map(|outcome| (outcome, Value::Null))
        };
        drop(turn);
        let (mut outcome, mut seen) = match probed {
            Err(error) if lane.is_some() && is_response_timeout(&error) => {
                if elapsed() < timeout {
                    continue;
                }
                return Ok(unanswered_wait_result(args, elapsed(), &error));
            }
            probed => probed?,
        };
        if std::mem::take(&mut first)
            && let Some(name) = seen["unrooted"]["name"].as_str()
        {
            let member = seen["unrooted"]["member"].as_str();
            let place = play_names::find_modules(bridge, name, member).unwrap_or_default();
            if let Some(run_with) = move_to_module(args, name, &place) {
                return Ok(json!({ "runWith": run_with }));
            }
            near_module = play_names::near_module(name, &place);
            continue;
        }
        let waited = elapsed();
        if outcome.success {
            let screen = settles.then(|| read_screen(bridge, player, json!({ "settle": true })));
            let observed = match result_body.as_deref() {
                None => None,
                Some(body) if in_probe.is_some() => {
                    let returned = outcome.results.get(2..).unwrap_or_default();
                    Some(observed(body, &outcome.unnamed, returned))
                }
                Some(body) => {
                    let read = read_result(body)?;
                    outcome.held = read.held;
                    Some(observed(body, &read.unnamed, &read.results))
                }
            };
            let mut record = met_condition_result(args, &outcome.detail, observed, waited);
            if let Some(screen) = screen {
                add_screen(&mut record, screen, &args.screen);
            }
            if seen["note"].is_string() {
                record["note"] = seen["note"].take();
            }
            add_held(&mut record, &outcome.held);
            return Ok(record);
        }
        explainer.unnamed = std::mem::take(&mut outcome.unnamed);
        let detail = outcome.detail.as_str().unwrap_or_default();
        let failing = outcome.results.get(2) == Some(&Value::Bool(true));
        let timed_out = waited >= timeout;
        let mut lasting = None;
        let screen = on_screen.then_some(detail);
        went.look(parts.as_ref(), &outcome.results, screen, waited, timed_out);
        let missing = seen["missing"]["parent"]
            .as_str()
            .zip(seen["missing"]["name"].as_str());
        let mut explain = || match missing {
            Some((parent, name)) => {
                let (reason, lasting) =
                    explain_missing(bridge, target, player, parent, name, waited, false)
                        .unwrap_or_default();
                let reasons = [Some(reason), near_module.clone()];
                let reasons = reasons
                    .into_iter()
                    .flatten()
                    .filter(|said| !said.is_empty());
                (reasons.collect::<Vec<_>>(), lasting)
            }
            None if on_screen => (Vec::new(), false),
            None => match explainer.never_holds(&body) {
                Some(said) => (vec![said], true),
                None => explain_error(&mut explainer, bridge, &body, detail, waited),
            },
        };
        if !(timed_out || ended || args.strict && failing) {
            let may_last = failing || missing.is_some() || next_look == 0.0 && !on_screen;
            if may_last && !args.tolerant && waited >= next_look {
                next_look = waited * 2.0;
                let (reason, lasts) = explain();
                lasting = lasts.then_some(reason);
            }
            if lasting.is_none() {
                if waited < polled {
                    watch.look(&args.pushed, bridge, waited);
                    continue;
                }
                return Ok(json!({ "polling": true }));
            }
        }
        let result = result_body.as_deref().map(|body| {
            let read = read_result(body).map_err(|error| format!("{error:#}"));
            read.and_then(|read| observed(body, &read.unnamed, &read.results))
                .map_or_else(|error| json!({ "error": error }), |(value, _)| value)
        });
        let look = if on_screen {
            wait_parts::Stopped::default()
        } else {
            look_at_condition(bridge, target, player, parts.as_ref())
        };
        let mut reasons = lasting.unwrap_or_else(|| explain().0);
        if let Some((parent, name)) = &look.missing
            && (reasons.is_empty() || name.starts_with('@'))
        {
            let missing = explain_missing(bridge, target, player, parent, name, waited, false);
            reasons.extend(missing.map(|(reason, _)| reason));
        }
        let mut why = watch
            .said()
            .into_iter()
            .chain(look.said.filter(|_| !failing))
            .chain(went.told(waited).filter(|_| !failing))
            .chain(reasons)
            .collect::<Vec<_>>();
        let screen = (target == BridgeTarget::Client)
            .then(|| look_at_screen(bridge, player, look.element.as_deref(), &mut why))
            .flatten();
        let mut record = if ended {
            json!({
                "ok": false,
                "action": "wait",
                "condition": args.condition,
                "value": outcome.detail,
                "elapsedSeconds": waited,
                "error": format!(
                    "Stopped waiting after {waited:.1} s (last value: {detail}): a pushed script cannot go on: {}",
                    why[0]
                ),
            })
        } else if timed_out && on_screen {
            why.insert(0, format!("Timed out after {timeout}s: {detail}"));
            json!({
                "ok": false,
                "action": "wait",
                "condition": args.condition,
                "timedOut": true,
                "elapsedSeconds": waited,
                "error": why.join("; "),
            })
        } else if timed_out {
            wait_timed_out_result(&args.condition, timeout, &outcome.detail, waited, &why)
        } else {
            why.insert(
                0,
                match failing || on_screen {
                    true => format!("Wait expression failed: {detail}"),
                    false => "This condition cannot come true".to_string(),
                },
            );
            why.push(if args.strict {
                "Check it with `rbx l`".to_string()
            } else {
                "`rbx wait --tolerant EXPR` waits on regardless".to_string()
            });
            json!({
                "ok": false,
                "expressionError": true,
                "elapsedSeconds": waited,
                "error": why.join(". "),
            })
        };
        if let Some(result) = result {
            record["result"] = result;
        }
        if let Some(screen) = screen {
            record["screen"] = json!(screen);
        }
        return Ok(record);
    }
}

/// `Round.over` is a path and Luau alike. When nothing on the screen has its
/// first `name` but a module of the `place` does, the request has to run again
/// as Luau where that module is: on the server, unless the caller chose a
/// client that has it too. Answers what changes in its parameters.
fn move_to_module(args: &WaitUntilArgs, name: &str, place: &Value) -> Option<Value> {
    let path = place["paths"][0].as_str()?;
    if place["gui"] == true || place["spelled"] != true && place["anywhere"] != false {
        return None;
    }
    let condition = format!("({})", args.condition);
    validate_luau_syntax(&format!("return {condition}")).ok()?;
    let on_server = match play_names::module_side(path) {
        Some(side) => side == BridgeTarget::Server,
        None => args.client_chosen,
    };
    if !on_server {
        return Some(json!({ "condition": condition }));
    }
    Some(json!({
        "condition": condition,
        "server": true,
        "client": false,
        "player": null,
        "ranOn": format!("server: {name} is a ModuleScript there"),
    }))
}

/// What the server of the Play session a client's request belongs to answers.
fn ask_play_server(bridge: &BridgeServer, method: &str, asked: Value) -> Option<Value> {
    let owner = request_edit_runtime()?;
    let server = bridge.play_runtime_for_request(BridgeTarget::Server, None, &owner)?;
    bridge
        .call_for_runtime_with_timeout(
            method,
            asked,
            BridgeTarget::Server,
            &server,
            Some(WAIT_LOOK_LIMIT),
        )
        .ok()
}

/// Asks a client's plugin to read its screen: to keep it for a comparison
/// (`watch`), wait for a condition (`wait`), come to rest (`settle`), say what
/// an input did (`changed`) and read paths (`read`).
fn read_screen(bridge: &BridgeServer, player: Option<&str>, request: Value) -> Result<Value> {
    let limit = Duration::from_secs_f64(request["seconds"].as_f64().unwrap_or_default() + 15.0);
    let answer = bridge.call_for_selector_with_timeout(
        "readScreen",
        request,
        BridgeTarget::Client,
        player,
        Some(limit),
    )?;
    ensure_plugin_api_ok(&answer)?;
    Ok(answer)
}

/// What `--read` names on a client, once its screen is still.
pub(crate) fn screen_result(
    parameters: &Value,
    args: &UiArgs,
    bridge: &BridgeServer,
) -> Result<Value> {
    let player = args.player.as_deref();
    if let Some(player) = player {
        wait_for_player_bridge(bridge, player, args.bridge.wait_seconds)?;
    }
    let settle = parameters["noSettle"] != true;
    read_screen(
        bridge,
        player,
        json!({ "settle": settle, "read": parameters["read"] }),
    )
}

/// Adds to `result` what a client said of its screen: the readings under
/// `read` and what never stopped moving under `stillMoving`.
pub(crate) fn add_screen(result: &mut Value, answer: Result<Value>, asked: &ScreenReadArgs) {
    match answer {
        Ok(mut answer) => {
            if answer["stillMoving"].is_array() {
                result["stillMoving"] = answer["stillMoving"].take();
            }
            if !asked.read.is_empty() {
                result["read"] = answer["values"].take();
            }
        }
        Err(error) if !asked.read.is_empty() => {
            result["read"] = json!({ "error": format!("{error:#}") });
        }
        Err(_) => {}
    }
}

impl ScreenReadArgs {
    /// Whether a client is to be asked for its screen before `follows` reads it.
    pub(crate) fn asks(&self, follows: bool) -> bool {
        !self.read.is_empty() || follows && !self.no_settle
    }

    pub(crate) fn request(&self, player: Value) -> Value {
        json!({ "player": player, "read": self.read, "noSettle": self.no_settle })
    }
}

/// How long each look at what kept a wait from holding may take.
const WAIT_LOOK_LIMIT: Duration = Duration::from_secs(3);

/// Which part of the condition does not hold and on what value, as far as one
/// more run of it says.
fn look_at_condition(
    bridge: &BridgeServer,
    target: BridgeTarget,
    player: Option<&str>,
    parts: Option<&wait_parts::ConditionParts>,
) -> wait_parts::Stopped {
    parts
        .and_then(|parts| {
            let limit = WAIT_LOOK_LIMIT.as_secs_f64();
            let looked = run_luau_task(bridge, target, player, &parts.probe(), limit).ok()?;
            parts.stopped_at(&looked.results)
        })
        .unwrap_or_default()
}

/// Adds why `element` is not visible to `why` and returns what covers the
/// screen of that client.
fn look_at_screen(
    bridge: &BridgeServer,
    player: Option<&str>,
    element: Option<&str>,
    why: &mut Vec<String>,
) -> Option<String> {
    let seen = bridge
        .call_for_selector_with_timeout(
            "getGuiInventory",
            json!({ "path": element, "depth": 0, "limit": 1, "include": ["visibility", "screen"] }),
            BridgeTarget::Client,
            player,
            Some(WAIT_LOOK_LIMIT),
        )
        .ok()?;
    if let Some(element) = element
        && let Some(reason) = seen["items"][0]["reason"].as_str()
    {
        why.push(format!("{element} is not visible: {reason}"));
    }
    seen["screen"].as_str().map(str::to_string)
}

/// What an error of a condition comes from, and whether it lasts whatever the
/// game does.
fn explain_error(
    explainer: &mut play_names::Explainer,
    bridge: &BridgeServer,
    body: &str,
    error: &str,
    waited: f64,
) -> (Vec<String>, bool) {
    if wait_parts::always_fails(error) {
        let said = "The expression itself is wrong, whatever the game does";
        return (vec![said.to_string()], true);
    }
    let Some((_, parent, name)) = wait_parts::missing_member(error) else {
        return (explainer.said(body, error).into_iter().collect(), false);
    };
    if name.ends_with(']') {
        let said = "Ordinal paths like Name[2] belong to `rbx ui`; in Luau use GetChildren()";
        return (vec![said.to_string()], false);
    }
    let (target, player) = (explainer.target, explainer.player);
    explain_missing(bridge, target, player, &parent, &name, waited, false)
        .map_or_else(Default::default, |(reason, lasting)| {
            (vec![reason], lasting)
        })
}

/// Why `parent` has no child `name` where a wait runs, and whether none can
/// turn up any more, which the scripts that wait for a child `awaited` are no
/// sign of. A client's wait also asks the server of the same session.
fn explain_missing(
    bridge: &BridgeServer,
    target: BridgeTarget,
    player: Option<&str>,
    parent: &str,
    name: &str,
    waited: f64,
    awaited: bool,
) -> Option<(String, bool)> {
    let asked = [(parent.to_string(), name.to_string())];
    explain_all_missing(bridge, target, player, &asked, waited, awaited).pop()?
}

/// The same for several parents and names, for which the plugin reads the place
/// once. Without an answer there are no reasons.
fn explain_all_missing(
    bridge: &BridgeServer,
    target: BridgeTarget,
    player: Option<&str>,
    asked: &[(String, String)],
    waited: f64,
    awaited: bool,
) -> Vec<Option<(String, bool)>> {
    if asked.is_empty() {
        return Vec::new();
    }
    let method = "explainMissing";
    let limit = Some(WAIT_LOOK_LIMIT);
    let ask = |client: bool| json!({ "asked": asked, "seconds": waited, "client": client, "awaited": awaited });
    let own = bridge.call_for_selector_with_timeout(method, ask(false), target, player, limit);
    let Ok(own) = own else {
        return Vec::new();
    };
    let server = (target == BridgeTarget::Client)
        .then(|| ask_play_server(bridge, method, ask(true)).unwrap_or_default());
    let reasons = asked.iter().enumerate().map(|(index, (_, name))| {
        let server = server.as_ref().map(|server| &server["answers"][index]);
        missing_reason(name, &own["answers"][index], server)
    });
    reasons.collect()
}

fn missing_reason(name: &str, own: &Value, server: Option<&Value>) -> Option<(String, bool)> {
    let mut lasting = own["lasting"].as_bool()?;
    let mut said = Vec::new();
    said.extend(own["reason"].as_str().map(str::to_string));
    let mut elsewhere = own["elsewhere"]
        .as_str()
        .map(|path| format!("one is at {path}"));
    if let Some(server) = server {
        if server["found"] == true {
            return Some((
                server["reason"].as_str()?.to_string(),
                server["lasting"] == true,
            ));
        }
        lasting &= server["lasting"] == true;
        elsewhere = elsewhere.or_else(|| {
            Some(format!(
                "the server has one at {}",
                server["elsewhere"].as_str()?
            ))
        });
    }
    said.extend(elsewhere);
    if lasting {
        said.push(format!(
            "nothing in this place is called {name} and no script names it"
        ));
    }
    (!said.is_empty()).then(|| (said.join("; "), lasting))
}

/// The run limit of one probe slice. The condition is polled for `slice`
/// seconds and gets a margin on top. A result body runs in the same runner
/// once the condition holds, so with one the runner may use what is left of
/// the wait's timeout (`remaining`).
fn wait_probe_run_limit(slice: f64, remaining: f64, has_result: bool) -> f64 {
    let polled = slice + WAIT_PROBE_OVERRUN_SECONDS + FIRST_PLAYER_SECONDS + 1.0;
    if has_result {
        remaining.max(polled)
    } else {
        polled
    }
}

/// Takes the turn of one check among the waits of a Play runtime, after a
/// pause that lets another wait have it first.
fn wait_turn<'a>(
    bridge: &'a BridgeServer,
    lane: &str,
    clock: &TestClock,
) -> Result<Option<RuntimeGateGuard<'a>>> {
    if clock.seconds() > WAIT_TURN_PAUSE.as_secs_f64() {
        thread::sleep(WAIT_TURN_PAUSE);
    }
    let lease = bridge.active_request_lease();
    bridge.acquire_runtime_gate_within(lane, "wait", lease.as_deref(), None)
}

/// The answer a wait gives when its time ended on a Play runtime that does
/// not answer.
fn unanswered_wait_result(args: &WaitUntilArgs, elapsed: f64, error: &anyhow::Error) -> Value {
    json!({
        "ok": false,
        "action": "wait",
        "condition": args.condition,
        "timedOut": true,
        "elapsedSeconds": elapsed,
        "error": format!("Timed out after {}s: {error}", args.timeout),
    })
}

/// The answer a wait gives when its condition never held within `timeout`,
/// with what a look at it found in `why`.
fn wait_timed_out_result(
    condition: &str,
    timeout: f64,
    detail: &Value,
    elapsed: f64,
    why: &[String],
) -> Value {
    let look = if why.is_empty() {
        "read the state it depends on before waiting again, and".to_string()
    } else {
        format!("{};", why.join("; "))
    };
    json!({
        "ok": false,
        "action": "wait",
        "condition": condition,
        "timedOut": true,
        "value": detail,
        "elapsedSeconds": elapsed,
        "error": format!(
            "Timed out after {timeout}s waiting for condition (last value: {detail}); \
             {look} raise -t only when the event is still on its way"
        ),
    })
}

/// A wait polls its condition in short runs. In Play the waits of a runtime
/// take turns, one run each, so they keep one of its two connections busy and
/// leave the other to every other command.
const WAIT_PROBE_SLICE_SECONDS: f64 = 1.0;
/// How long a wait leaves its place to another one between two runs.
const WAIT_TURN_PAUSE: Duration = Duration::from_millis(5);
/// How long a check that yields may go on past the end of its slice.
const WAIT_PROBE_OVERRUN_SECONDS: f64 = 4.0;
/// How long a chunk that names `me` waits for the first player to join.
const FIRST_PLAYER_SECONDS: f64 = 5.0;

/// What a chunk of Renium's own returned: whether it held, what about, and
/// the names in it that nothing has.
#[derive(Default)]
struct LuauTaskOutcome {
    success: bool,
    detail: Value,
    results: Vec<Value>,
    unnamed: Vec<Value>,
    held: Value,
}

fn run_luau_task(
    bridge: &BridgeServer,
    target: BridgeTarget,
    player: Option<&str>,
    code: &str,
    timeout: f64,
) -> Result<LuauTaskOutcome> {
    let request = luau_request(code, "ReniumTask", target, timeout)?;
    let (mut result, _lift) =
        send_luau(bridge, target, player, request, Some(code), timeout + 10.0)?;
    ensure_luau_api_ok(&result)?;
    let list = |value: &mut Value| match value.take() {
        Value::Array(items) => Some(items),
        _ => None,
    };
    let unnamed = list(&mut result["unnamed"]).unwrap_or_default();
    // The places in Renium's own script around the code say nothing.
    own_lines::drop_places(&mut result["results"]);
    let results = list(&mut result["results"]).context("Luau task returned no results")?;
    let success = results
        .first()
        .and_then(Value::as_bool)
        .context("Luau task returned an invalid status")?;
    Ok(LuauTaskOutcome {
        success,
        detail: results.get(1).cloned().unwrap_or(Value::Null),
        results,
        unnamed,
        held: result["held"].take(),
    })
}

/// Lets a Play character go to the targets, or unless it `walks` looks for the
/// way in Edit.
pub(crate) fn goto_result(args: &GotoArgs, bridge: &BridgeServer, walks: bool) -> Result<Value> {
    let player = args.player.as_deref();
    if let Some(player) = player {
        wait_for_player_bridge(bridge, player, args.bridge.wait_seconds)?;
    }
    if !args.timeout.is_finite()
        || !args.near.is_none_or(f64::is_finite)
        || !args.speed_multiplier.is_finite()
    {
        bail!("--timeout, --near and --speed-multiplier must be finite numbers");
    }
    let mut targets = (args.targets.iter())
        .map(|target| walk_target(target))
        .collect::<Vec<_>>();
    for position in &args.pos {
        targets.push(json!(parse_point(position, "--pos")?));
    }
    let timeout = args.timeout.max(1.0);
    let mut walk = json!({
        "targets": targets,
        "near": args.near.map(|near| near.max(0.0)),
        "through": args.through,
        "tp": args.tp,
        "timeout": timeout,
        "speedMultiplier": args.speed_multiplier.clamp(0.1, 10.0),
    });
    let (method, client) = if walks {
        ("walkCharacter", BridgeTarget::Client)
    } else {
        ("planCourse", BridgeTarget::Edit)
    };
    let limit = Some(Duration::from_secs_f64(timeout + 30.0));
    let mut result =
        bridge.call_for_selector_with_timeout(method, walk.clone(), client, player, limit)?;
    if let Some(mut known) = streamed_out(&result, bridge) {
        // The server has all of the world, so it also knows what is not there.
        let lacks = known["lacks"]
            .as_object()
            .and_then(|lacks| lacks.values().next());
        if let Some(lacks) = lacks {
            result["error"] = lacks.clone();
        } else {
            walk["whereabouts"] = known["places"].take();
            result = bridge.call_for_selector_with_timeout(method, walk, client, player, limit)?;
        }
    }
    ensure_plugin_api_ok(&result)?;
    Ok(result)
}

/// A target of a walk: `X,Y,Z`, `X,Z` for the ground there, or a path.
fn walk_target(target: &str) -> Value {
    parse_point(target, "").map_or_else(|_| json!(target), |at| json!(at))
}

/// Where the server has the targets that a walk did not find on its client.
fn streamed_out(refusal: &Value, bridge: &BridgeServer) -> Option<Value> {
    let paths = refusal.get("absent").filter(|paths| paths.is_array())?;
    bridge
        .call_for_target("whereIs", json!({ "paths": paths }), BridgeTarget::Server)
        .ok()
}

pub(crate) fn goto_command(args: GotoArgs) -> Result<()> {
    run_input_command(
        op::GOTO,
        json!({
            "targets": args.targets,
            "pos": args.pos,
            "near": args.near,
            "through": args.through,
            "player": args.player,
            "tp": args.tp,
            "timeout": args.timeout,
            "speedMultiplier": args.speed_multiplier,
        }),
        &args.bridge,
        true,
    )
}

pub(crate) fn shot_result(args: &ShotArgs, bridge: &BridgeServer) -> Result<Value> {
    let player = args.player.as_deref();
    if let Some(player) = player {
        wait_for_player_bridge(bridge, player, args.bridge.wait_seconds)?;
    }
    let studio_status = studio_capture_status(bridge);
    let simulated = studio_status
        .as_ref()
        .and_then(|status| status.get("simulating"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let play_running = studio_status
        .as_ref()
        .and_then(|status| status.get("playRunning"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let client_is_in_studio = || {
        bridge
            .studio_pid_for_selector(BridgeTarget::Client, player)
            .ok()
            == bridge
                .studio_pid_for_selector(BridgeTarget::Edit, None)
                .ok()
    };
    let client_ready =
        bridge.channel_count_for_target(BridgeTarget::Client) >= bridge.expected_channel_count();
    // The edited place does not run while a test has windows of its own.
    let in_edit = !play_running && (args.studio || player.is_none() && !client_ready);
    let use_simulator = simulated && !args.client && (in_edit || client_is_in_studio());
    if use_simulator {
        let settle_seconds = studio_status
            .as_ref()
            .and_then(|status| status.get("settleSeconds"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .clamp(0.0, 5.0);
        if settle_seconds > 0.0 {
            thread::sleep(Duration::from_secs_f64(settle_seconds));
        }
    }
    let use_studio = args.studio
        || (args.preview.is_some() && !play_running)
        || use_simulator
        || (player.is_none() && !args.client && !client_ready);
    let probe_target = if play_running {
        BridgeTarget::Client
    } else {
        BridgeTarget::Edit
    };
    let gui_target = if use_studio {
        probe_target
    } else {
        BridgeTarget::Client
    };
    let (before, taken_from) = match &args.same_as {
        Some(before) => {
            let (before, view) = Picture::read(before)?;
            (Some(before), view)
        }
        None => (None, None),
    };
    let mut wanted = taken_from.unwrap_or_else(|| args.view.clone());
    wanted.level = args.view.level.or(wanted.level);
    wanted.around = args.around;
    let size = args.size.as_deref().map(device::resolution).transpose()?;
    wanted.aspect = size.map(|(width, height)| f64::from(width) / f64::from(height));
    let in_studio = || use_studio || client_is_in_studio();
    let windowless = is_windowless(bridge);
    let access = match windowless {
        true => Ok(()),
        false => input_inject::preflight_capture_access(),
    };
    let shows_client = play_running || args.client || player.is_some();
    let mut lacks = None;
    // Of the world alone: a player's screen and an interface have a size of
    // their own.
    let any_size = !play_running
        && args.preview.is_none()
        && args.like.is_none()
        && args.crop.is_none()
        && args.annotate.is_none();
    wanted.whole = windowless && any_size;
    let window = access.and_then(|()| capture_window(bridge, use_studio, gui_target, player));
    let mut source = match window {
        Ok(window) => gui_capture::Source::Window(Box::new(match size.filter(|_| any_size) {
            Some(size) => window.drawn_in(size),
            None => window,
        })),
        Err(refused) if cfg!(windows) || windowless => return Err(refused),
        Err(refused) if in_studio() => {
            #[cfg(target_os = "linux")]
            if input_inject::preflight_capture_access().is_ok() {
                input_inject::bring_back(bridge.studio_pid_for_selector(gui_target, player)?)?;
            }
            lacks = (shows_client && !args.view.no_ui).then(|| {
                let own = "Roblox's own menu, chat and player list";
                (100., format!("{own}: not in the picture, as {refused:#}"))
            });
            gui_capture::Source::View
        }
        Err(refused) if cfg!(target_os = "macos") => return Err(refused),
        Err(refused) => bail!(
            "{refused:#}. A test client in a window of its own needs that; in `rbx play -s`, which has one player in Studio's window, `rbx sc` works without it"
        ),
    };
    let settles =
        !args.no_settle && !args.view.no_ui && args.preview.is_none() && args.view.visit.is_none();
    let screen = (shows_client && settles)
        .then(|| read_screen(bridge, player, json!({ "settle": true })).ok())
        .flatten();
    let output = match &args.output {
        Some(output) => output.clone(),
        None => captures::new_file("shot", "png")?,
    };
    if View::shows_another(&wanted) || args.preview.is_some() {
        source.keep_still();
    }
    let view = View::take(bridge, gui_target, player, &wanted, None)?;
    // A picture of one thing is about that thing; another one also says what
    // is wrong on the screen and with what was built since the last one.
    let sees_ui = args.view.look_at.is_none()
        && !args.view.no_ui
        && (gui_target == BridgeTarget::Client || args.preview.is_some() || args.like.is_some());
    let thing = view.as_ref().and_then(|view| view.said["lookAt"].as_str());
    let looked = std::cell::Cell::new(Value::Null);
    let see = |token: Option<&Value>| {
        let look = json!({
            "ui": sees_ui,
            "boxes": args.like.is_some(),
            "path": args.crop_kind().1.or(args.annotate.as_deref()),
            "token": token,
            "world": args.preview.is_none() && (args.view.look_at.is_none() || thing.is_some() && args.view.play.is_empty()),
            "target": thing,
            "shaped": args.around,
        });
        let mut seen = looks::ask(bridge, gui_target, player, look);
        if let (Some(first), Some(thing)) = (args.around, thing) {
            shape::judge(
                bridge,
                (gui_target, player),
                thing,
                first as usize,
                &mut seen,
            );
        }
        looked.set(seen["looked"].take());
        if args.around.is_some() {
            seen["shown"] = json!(false);
        } else if !args.view.lit {
            seen["shown"] = json!(thing.or(args.view.look_at.as_deref()));
        }
        if play_running && args.preview.is_none() && args.view.look_at.is_none() {
            seen["edit"] = looks::ask(bridge, BridgeTarget::Edit, None, json!({ "world": true }));
        }
        let through = looks::let_through(bridge, seen["soft"].take());
        if let (Some((weight, line)), Some(world)) = (through, seen["world"].as_array_mut()) {
            world.push(json!({ "w": weight, "t": line }));
        }
        seen
    };
    let look = || {
        let (width, height, rgba) = source.pixels(bridge, gui_target, player, &Value::Null)?;
        anyhow::Ok(Picture {
            width: width as usize,
            height: height as usize,
            rgba,
        })
    };
    if let Some(before) = before {
        let token = view.as_ref().map(|view| &view.token);
        let compared = same_as((bridge, gui_target, player), &output, before, token, look);
        let said = view.map(|view| view.give_back(bridge, None)).transpose();
        source.let_go();
        said?;
        return compared;
    }
    let taken_from = view.as_ref().filter(|_| args.around.is_none());
    let taken_from = taken_from.map(|view| view.exact.as_str());
    let moved = args.view.look_at.is_some() || args.view.from.is_some();
    let picture = (args.still || taken_from.is_some() && args.output.is_some() && moved)
        .then(|| still_view(look))
        .transpose()
        .and_then(|still| {
            let source = (&source, still);
            gui_capture::capture(args, bridge, gui_target, source, &output, taken_from, see)
        });
    let said = view.map(|view| view.give_back(bridge, None)).transpose();
    source.let_go();
    let mut picture = picture?;
    picture.wrong.extend(lacks);
    let asked = args.view.look_at.is_some() || args.crop.is_some() || args.preview.is_some();
    let most = args
        .around
        .map_or(looks::MOST_LINES, |_| looks::MOST_AROUND);
    let mut result = json!({
        "ok": true,
        "action": "shot",
        "path": output.display().to_string(),
        "width": picture.width,
        "height": picture.height,
        "window": source.label(),
        "target": if use_studio { "studio" } else { "play-client" },
        "deviceSimulation": use_simulator,
    });
    if let Some(moving) =
        screen.and_then(|mut screen| screen.get_mut("stillMoving").map(Value::take))
    {
        result["stillMoving"] = moving;
    }
    if gui_target == BridgeTarget::Client && picture.shows_the_screen {
        result["clickAs"] = json!(format!("X,Y@{}", picture.width));
    }
    if let Some(info) = picture.gui {
        result["gui"] = info;
    }
    if let Some(languages) = picture.languages {
        result["languages"] = languages;
    }
    if let Some(likeness) = picture.likeness {
        result["design"] = likeness;
    }
    if let Some(mut said) = said? {
        let (wrong, motion) = looks::judged(&mut said);
        picture.wrong.extend(wrong);
        if !motion.is_null() {
            result["motion"] = motion;
        }
        let named = |path: &str| path.trim_start_matches("Workspace.").to_string();
        if said["lookAt"].as_str().map(named) == args.view.look_at.as_deref().map(named) {
            said["lookAt"].take();
        }
        let said = compact_json(said);
        if said != json!({}) {
            result["view"] = said;
        }
    }
    if let Some(wrong) = looks::told(bridge, picture.wrong, asked.then_some(most)) {
        result["looksWrong"] = json!(wrong);
    }
    let looked = looked.take();
    if !looked.is_null() {
        result["looked"] = looked;
    }
    Ok(result)
}

/// Whether the view still shows what the picture `before` does. A picture of
/// both at the places that differ is all it leaves.
fn same_as(
    (bridge, target, player): (&BridgeServer, BridgeTarget, Option<&str>),
    output: &Path,
    before: Picture,
    token: Option<&Value>,
    look: impl Fn() -> Result<Picture>,
) -> Result<Value> {
    let mut comparison = Comparison::new(before, look()?);
    for _ in 0..LOOKS_AGAIN {
        if comparison.is_same() {
            break;
        }
        comparison.look_again(look()?);
    }
    let (mut result, both) = comparison.told(|points| {
        let mut said = bridge.call_for_selector(
            "cameraCapture",
            json!({ "action": "name", "token": token, "points": points }),
            target,
            player,
        )?;
        ensure_plugin_api_ok(&said)?;
        Ok(serde_json::from_value(said["names"].take())?)
    })?;
    result["ok"] = json!(true);
    if let Some(both) = both {
        let (width, height) = (both.width as u32, both.height as u32);
        input_inject::write_png(output, width, height, &both.rgba, None)?;
        result["path"] = json!(output.display().to_string());
    }
    Ok(result)
}

/// How long it may take to bring the player to a place that is not loaded.
const VISIT_TIMEOUT: Duration = Duration::from_secs(60);

/// What the plugin watches while a view is recorded: for how many seconds at
/// most, whether also the sounds a player hears, and the size it is drawn in
/// where that is not the window's.
#[derive(Clone, Copy)]
pub(super) struct Watched {
    pub(super) seconds: f64,
    /// Whether its motion is followed, which takes time of every frame.
    pub(super) motion: bool,
    pub(super) sounds: bool,
    pub(super) size: Option<(u32, u32)>,
}

/// A camera the plugin holds, or an interface it hides, until given back.
pub(super) struct View {
    token: Value,
    exact: String,
    runtime: String,
    target: BridgeTarget,
    player: Option<String>,
    said: Value,
    /// How many seconds the game's clock is ahead of this computer's, where a
    /// game runs.
    ahead: Option<f64>,
    /// The graphics level it is drawn at, 0 where Studio chooses.
    level: Option<u8>,
    /// No device was simulated before it was drawn in a size of its own.
    undressed: bool,
}

impl View {
    /// Whether `args` ask for another view than the one Studio shows.
    fn shows_another(args: &CameraArgs) -> bool {
        let plain = !args.no_ui && !args.lit && args.level.is_none();
        args.look_at.is_some() || args.from.is_some() || !plain
    }

    /// None when `args` ask for nothing. `watched` is for a recording: the view
    /// outlives the request, up to that time, and what it shows is watched.
    pub(super) fn take(
        bridge: &BridgeServer,
        target: BridgeTarget,
        player: Option<&str>,
        args: &CameraArgs,
        watched: Option<Watched>,
    ) -> Result<Option<Self>> {
        let nothing = args.look_at.is_none() && args.from.is_none();
        anyhow::ensure!(
            args.fov.is_none() || !nothing,
            "--fov goes with --look-at or --from"
        );
        if !Self::shows_another(args) && watched.is_none() {
            return Ok(None);
        }
        let point = args
            .look_at
            .as_deref()
            .and_then(|text| parse_point(text, "--look-at").ok());
        // What names no number is a place to stand on.
        let stand = (args.from.as_deref()).filter(|text| {
            text.split(',')
                .all(|part| part.trim().parse::<f64>().is_err())
        });
        let from = (args.from.as_deref())
            .filter(|_| stand.is_none())
            .map(|text| parse_point(text, "--from"))
            .transpose()?;
        anyhow::ensure!(
            from.is_none() || args.look_at.is_some(),
            "--from X,Z needs --look-at PATH or X,Z; `--from spawn` looks the way the spawn faces"
        );
        anyhow::ensure!(
            stand.is_none() || args.play.is_empty(),
            "--from with --play takes a point: X,Y,Z"
        );
        anyhow::ensure!(
            point.is_none() || args.play.is_empty(),
            "--play moves a rig: --look-at takes its path, or R15 or R6 for a plain character"
        );
        if let Some(fov) = args.fov {
            anyhow::ensure!((1.0..=120.).contains(&fov), "Use --fov 1 to 120");
        }
        anyhow::ensure!(
            point.is_none() || point != from,
            "--from is the point --look-at names; use another one"
        );
        let visited = args.look_at.as_ref().filter(|_| args.visit.is_some());
        anyhow::ensure!(
            visited.is_none() || point.is_none(),
            "--visit takes a path or what a place is; `rbx go X,Z --tp` and then `rbx sc --look-at X,Z` show a point"
        );
        // The server has all of the world, a client only what is near.
        let known = (visited.filter(|_| target == BridgeTarget::Client))
            .and_then(|path| {
                let asked = json!({ "paths": [path] });
                let known = bridge.call_for_target("whereIs", asked, BridgeTarget::Server);
                Some((known.ok()?, path))
            })
            .map(|(mut known, path)| (known["places"][path].take(), known["lacks"][path].take()));
        let (spots, lacks) = known.unwrap_or_default();
        let runtime = bridge.runtime_pin_for_selector(target, player)?.runtime_id;
        if target == BridgeTarget::Edit {
            keeps_out_of_undo(bridge);
        }
        let mut said = bridge.call_for_selector_runtime_with_timeout(
            "cameraCapture",
            json!({
                "action": "prepare",
                "path": args.look_at.as_ref().filter(|_| point.is_none()),
                "lookAt": point,
                "position": from,
                "stand": stand,
                "fov": args.fov,
                "hideUi": args.no_ui,
                "play": Some(&args.play).filter(|play| !play.is_empty()),
                "watch": watched.map(|watched| watched.motion),
                "sounds": watched.map(|watched| watched.sounds),
                "size": watched.and_then(|watched| watched.size),
                "light": args.lit,
                "level": args.level,
                "clear": args.clear,
                "aspect": args.aspect,
                "whole": args.whole,
                "around": args.around,
                "visit": args.visit,
                "spots": spots,
                "lacks": lacks,
                "seconds": watched.map(|watched| watched.seconds),
            }),
            target,
            player,
            Some(&runtime),
            args.visit.map(|_| VISIT_TIMEOUT),
        )?;
        if let Err(error) = ensure_plugin_api_ok(&said) {
            let reason = missing_step(&error.to_string())
                .and_then(|(parent, name)| {
                    explain_missing(bridge, target, player, parent, name, 0., false)
                })
                .map(|(reason, _)| reason);
            return Err(match reason {
                Some(reason) => anyhow!("{error:#}: {reason}"),
                None => error,
            });
        }
        let token = said["token"].take();
        // A stored thing is shown by a copy, which has a path and no point.
        let point = |value: &Value, given: &Option<String>| {
            let axes = value.as_array().filter(|axes| axes.len() == 3);
            let axes = axes.map(|axes| axes.iter().map(Value::to_string).collect::<Vec<_>>());
            axes.map(|axes| axes.join(",")).or(given.clone())
        };
        let exact = CameraArgs {
            look_at: point(&said["at"], &args.look_at),
            from: point(&said["from"], &args.from),
            fov: said["fov"].as_f64().or(args.fov),
            clear: said["clear"] == true,
            visit: None,
            ..args.clone()
        };
        if said["held"] == false {
            said["note"] = json!(
                "Studio did not hold this view; look at the picture before using it. Make the 3D view the active tab and retry"
            );
        }
        let device = said["device"].take();
        let ahead = said["ahead"].as_f64();
        let level = said["level"].as_u64().map(|level| level as u8);
        for key in ["ok", "token", "held", "at", "clear", "ahead", "level"] {
            said[key].take();
        }
        if let Some(from) = said["from"].as_array_mut() {
            for value in from {
                *value = json!((value.as_f64().unwrap_or_default() * 10.).round() / 10.);
            }
        }
        let view = Self {
            token,
            exact: serde_json::to_string(&exact)?,
            runtime,
            target,
            player: player.map(str::to_string),
            said: compact_json(said),
            ahead,
            level,
            undressed: device["action"] == "stop",
        };
        if device.is_object()
            && target == BridgeTarget::Client
            && let Err(error) = device::restore_after_play(bridge, &view.runtime, &device)
        {
            let _ = view.give_back(bridge, None);
            return Err(error);
        }
        Ok(Some(view))
    }

    /// Plays the effects it shows, and tells when that began and what they do.
    pub(super) fn play(&self, bridge: &BridgeServer) -> Result<Value> {
        let answer = bridge.call_for_selector_runtime_with_timeout(
            "cameraCapture",
            json!({ "action": "play", "token": self.token }),
            self.target,
            self.player.as_deref(),
            Some(&self.runtime),
            None,
        )?;
        ensure_plugin_api_ok(&answer)?;
        Ok(answer)
    }

    /// What is wrong with the thing it shows.
    pub(super) fn faults(&self, bridge: &BridgeServer) -> Option<Vec<String>> {
        let thing = self.said["lookAt"].as_str()?;
        let look = json!({ "world": true, "target": thing });
        let seen = looks::ask(bridge, self.target, self.player.as_deref(), look);
        looks::told(bridge, looks::lines(&seen, None), Some(looks::MOST_LINES))
    }

    /// Puts the camera and the interface back and tells where it looked from,
    /// and how what it watched moved and sounded in the seconds of `video`,
    /// given when it started and how long it was at most.
    pub(super) fn give_back(
        mut self,
        bridge: &BridgeServer,
        video: Option<(u64, f64)>,
    ) -> Result<Value> {
        let mut answer = bridge.call_for_selector_runtime_with_timeout(
            "cameraCapture",
            compact_json(json!({
                "action": "restore",
                "token": self.token,
                "startedUnixMs": video.map(|(started, _)| started),
                "seconds": video.map(|(_, seconds)| seconds),
            })),
            self.target,
            self.player.as_deref(),
            Some(&self.runtime),
            None,
        )?;
        ensure_plugin_api_ok(&answer)?;
        if self.undressed {
            device::close_toolbar(bridge, self.target, &self.runtime)?;
        }
        for key in ["lines", "motion", "sounds", "soundsWrong"] {
            if !answer[key].is_null() {
                self.said[key] = answer[key].take();
            }
        }
        Ok(self.said)
    }
}

fn test_launch_clients(bridge: &BridgeServer, launch: &TestLaunch) -> Vec<Value> {
    bridge
        .clients_of(&launch.edit_runtime_id)
        .into_iter()
        .filter(|entry| {
            entry.get("launchNonce").and_then(Value::as_str) == Some(launch.nonce.as_str())
                && entry.get("launchEditRuntimeId").and_then(Value::as_str)
                    == Some(launch.edit_runtime_id.as_str())
                && (entry["role"] == BRIDGE_ROLE_PLAY_SERVER
                    || entry["role"] == BRIDGE_ROLE_PLAY_CLIENT)
        })
        .collect()
}

/// The Edit window a request works in, for what is remembered from one request
/// to the next.
fn edit_runtime(bridge: &BridgeServer) -> String {
    bridge
        .runtime_pin_for_selector(BridgeTarget::Edit, None)
        .map(|pin| pin.runtime_id)
        .unwrap_or_default()
}

/// The parent and the name in the plugin's word that a path leads nowhere.
fn missing_step(error: &str) -> Option<(&str, &str)> {
    let (_, step) = error.split_once("Path segment '")?;
    let (name, parent) = step.split_once("' not found under ")?;
    Some((parent, name))
}

/// A point `X,Y,Z`, or `X,Z` for the ground there.
fn parse_point(text: &str, label: &str) -> Result<Vec<f64>> {
    let values = text
        .split(',')
        .map(|value| value.trim().parse::<f64>().ok());
    let values = values.collect::<Option<Vec<_>>>().unwrap_or_default();
    if !matches!(values.len(), 2 | 3) || !values.iter().all(|value| value.is_finite()) {
        bail!("{label} takes X,Y,Z, or X,Z for the ground there, got {text}");
    }
    Ok(values)
}

fn compact_json(mut value: Value) -> Value {
    if let Value::Object(map) = &mut value {
        map.retain(|_, entry| !entry.is_null());
    }
    value
}

fn run_input_command(
    operation: u16,
    parameters: Value,
    bridge_args: &BridgeConnectionArgs,
    compact: bool,
) -> Result<()> {
    print_json_result(
        &input_command_result(operation, parameters, bridge_args, compact)?,
        false,
    )
}

fn input_command_result(
    operation: u16,
    parameters: Value,
    bridge_args: &BridgeConnectionArgs,
    compact: bool,
) -> Result<Value> {
    let requested_output = parameters.get("output").cloned();
    let result = daemon_result(operation, None, parameters, false, Some(bridge_args))?;
    let mut result = if compact {
        compact_json(result)
    } else {
        result
    };
    if crate::app::output::compact_text_output() {
        compact_input_result(operation, &mut result, requested_output.as_ref());
    }
    Ok(result)
}

/// A wait's record without the echo of its request, its seconds rounded to
/// one decimal where it had to wait and its `--result` value in the short form
/// of a Luau result; a timed-out wait keeps its last value and error.
fn compact_wait_record(record: &mut Map<String, Value>) {
    record.remove("action");
    record.remove("condition");
    let held = record.get("ok") == Some(&json!(true));
    if let Some(value) = record.get_mut("result") {
        *value = result_text::compact_value(value);
    }
    for key in ["elapsedSeconds", "waitedSeconds"] {
        if let Some(seconds) = record.get(key).and_then(Value::as_f64) {
            record.insert(key.to_string(), json!((seconds * 10.0).round() / 10.0));
        }
    }
    if held && record.get("elapsedSeconds") == Some(&json!(0.0)) {
        record.remove("elapsedSeconds");
    }
    leave_ok_out(record);
}

/// A failure says `"ok": false`, so what else an answer says is enough.
fn leave_ok_out(answer: &mut Map<String, Value>) {
    if answer.len() > 1 && answer.get("ok") == Some(&json!(true)) {
        answer.remove("ok");
    }
}

/// Text mode keeps a capture's verdict (`moved`, a note when the camera did
/// not hold), a wait's value and what an input sequence observed; the window,
/// device and echoed arguments stay in json mode.
pub(crate) fn compact_input_result(
    operation: u16,
    result: &mut Value,
    requested_output: Option<&Value>,
) {
    let Some(map) = result.as_object_mut() else {
        return;
    };
    if operation == op::WAIT {
        compact_wait_record(map);
        return;
    }
    if let Some(mut review) = map.remove("framesReview") {
        map.insert("framesReview".to_string(), review["path"].take());
        for key in ["video", "actionMs"] {
            let value = review[key].take();
            if !value.is_null() {
                map.insert(key.to_string(), value);
            }
        }
    }
    if map.get("ok") == Some(&Value::Bool(false)) {
        return;
    }
    match operation {
        op::SHOT => {
            for key in ["action", "window", "deviceSimulation"] {
                map.remove(key);
            }
            if std::env::var_os("RENIUM_VIA_MCP").is_none()
                && requested_output.is_some_and(|output| map.get("path") == Some(output))
            {
                map.remove("path");
            }
            // It is the picture of a client and has the width a click needs.
            if map.contains_key("clickAs") {
                for key in ["target", "width", "height"] {
                    map.remove(key);
                }
            }
            leave_ok_out(map);
        }
        op::GOTO => leave_ok_out(map),
        op::INPUT => {
            // Virtual input is the default method; `hits` and
            // `unconfirmedClicks` tell of each click that no button took; a
            // screenshot written where it was asked for is confirmed without
            // repeating the path.
            for key in ["action", "actions", "verifiedClicks"] {
                map.remove(key);
            }
            if let Some(keys) = map.get_mut("keysObserved").and_then(Value::as_object_mut) {
                keys.retain(|_, observed| *observed != json!(true));
                if keys.is_empty() {
                    map.remove("keysObserved");
                }
            }
            if map.get("inputMethod") == Some(&json!("virtual")) {
                map.remove("inputMethod");
            }
            map.retain(|_, value| !value.is_null());
            if requested_output.is_some_and(|output| map.get("shot") == Some(output)) {
                map.insert("shot".to_string(), Value::Bool(true));
            }
            leave_ok_out(map);
        }
        _ => {}
    }
}

pub(crate) fn press_command(args: PressArgs) -> Result<()> {
    run_input_command(
        op::PRESS,
        json!({
            "path": args.path,
            "id": args.id,
            "player": args.player,
            "right": args.right,
            "world": args.world,
            "hold": args.hold,
        }),
        &args.bridge,
        true,
    )
}

pub(crate) fn ui_command(args: UiArgs) -> Result<()> {
    let path = args.path();
    let stored = path
        .as_ref()
        .is_some_and(|path| path.split(['.', '/', '\\']).next() != Some("PlayerGui"));
    if stored && args.player.is_none() && args.include.is_empty() {
        return stored_ui_command(args);
    }
    let mut result = input_command_result(
        op::UI,
        json!({
            "player": args.player,
            "limit": args.limit,
            "includeOffscreen": args.include_offscreen,
            "path": path,
            "depth": args.depth.min(1000),
            "include": args.include,
        }),
        &args.bridge,
        false,
    )?;
    if path.is_some() && crate::app::output::prints_text() {
        println!("{}", live_ui_text(&result, &args.include)?);
        return Ok(());
    }
    // A path has the number of its element among its namesakes.
    if crate::app::output::prints_words() {
        let items = result["items"].as_array_mut().into_iter().flatten();
        items
            .filter_map(Value::as_object_mut)
            .for_each(|item| drop(item.remove("id")));
    }
    print_tables(&result)
}

pub(crate) fn type_command(args: TypeArgs) -> Result<()> {
    run_input_command(
        op::TYPE,
        json!({
            "text": args.text,
            "path": args.path,
            "player": args.player,
            "enter": args.enter,
        }),
        &args.bridge,
        true,
    )
}

pub(crate) fn check_wait(args: &WaitUntilArgs) -> Result<()> {
    if fixed_wait(&args.condition)?.is_none() {
        let checked = check_condition(&asked_condition(args));
        match args.server && screen_condition(&args.condition) {
            true => checked.context("--server reads no screen; leave it out for a path on one")?,
            false => checked?,
        }
    }
    if let Some(result) = &args.result {
        wait_result_body(result)?;
    }
    Ok(())
}

pub(crate) fn wait_until_command(args: WaitUntilArgs) -> Result<()> {
    let fixed = fixed_wait(&args.condition)?
        .map(|seconds| fixed_wait_result(&args.condition, seconds, &args.bridge));
    let condition = match fixed.is_some() {
        true => "true".to_string(),
        false => asked_condition(&args),
    };
    let mut result = if let Some(mut fixed) = fixed
        && args.result.is_none()
    {
        if crate::app::output::compact_text_output() {
            compact_input_result(op::WAIT, &mut fixed, None);
        }
        fixed
    } else {
        input_command_result(
            op::WAIT,
            json!({
                "condition": condition,
                "strict":args.strict,"tolerant":args.tolerant,
                "result": args.result,
                "player": args.player,
                "client": args.client,
                "server": args.server,
                "timeout": args.timeout,
                "interval": args.interval,
                "shot": args.shot.is_some(),
                "noSettle": args.screen.no_settle,
            }),
            &args.bridge,
            true,
        )?
    };
    let reads = !args.screen.read.is_empty();
    let unmet = result["ok"] == false && result["conditionMet"] != true;
    if unmet && (args.result.is_some() || args.shot.is_some() || reads) {
        result["readAt"] = json!(unmet_read_at(&result));
    }
    let player = args
        .player
        .or_else(|| condition_client(&args.condition).filter(|_| !args.client));
    if reads {
        let request = args.screen.request(json!(player));
        let screen = daemon_result(op::UI, None, request, false, Some(&args.bridge));
        add_screen(&mut result, screen, &args.screen);
    }
    if let Some(path) = args.shot {
        let shot = input_command_result(
            op::SHOT,
            json!({
                "output": path.map(absolute_from_cwd), "player": player,
                "client":args.client || player.is_some(),
                "noSettle": args.screen.no_settle,
            }),
            &args.bridge,
            true,
        )
        .unwrap_or_else(|e| json!({"ok":false, "error":format!("{e:#}")}));
        if shot["ok"] == false {
            result["ok"] = json!(false);
        }
        result["shot"] = shot;
    }
    print_json_result(&result, false)
}

/// A path argument names a file relative to where the command runs, like
/// every other path a command takes; the daemon has no cwd of its own.
pub(crate) fn absolute_from_cwd(path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

pub(crate) fn shot_command(mut args: ShotArgs) -> Result<()> {
    if let Some(times) = &args.frames_ms {
        return crate::automation::commands::shot_frames(&args, times);
    }
    let output = args.path.take().or(args.output.take());
    let output = output.map(absolute_from_cwd);
    let states = std::mem::take(&mut args.states);
    args.still = !states.is_empty();
    let ask = |args: &ShotArgs, output: Option<&Path>| {
        let asked = json!({
            "sameAs": args.same_as.clone().map(absolute_from_cwd),
            "output": output,
            "player": args.player,
            "studio": args.studio,
            "client": args.client,
            "view": args.view,
            "around": args.around,
            "preview":args.preview,"previewSet":args.preview_set,"languages":args.languages,"crop":args.crop,"size":args.size,"annotate":args.annotate,"waitAssets":args.wait_assets,"like":args.like.clone().map(absolute_from_cwd),
            "noSettle": args.no_settle,
            "still": args.still,
        });
        input_command_result(op::SHOT, asked, &args.bridge, true)
    };
    let levels = std::mem::take(&mut args.levels);
    let places = std::mem::take(&mut args.visit);
    if levels.is_empty() && places.is_empty() && states.is_empty() {
        return print_json_result(&ask(&args, output.as_deref())?, false);
    }
    let states = (states.iter())
        .map(|state| visits::State::new(state))
        .collect::<Result<Vec<_>>>()?;
    let output = match output {
        Some(output) => output,
        None => captures::new_file("shot", "png")?,
    };
    let shoot = |place: Option<(&String, u32)>| {
        let mut args = args.clone();
        if let Some((place, number)) = place {
            args.view.look_at = Some(place.clone());
            args.view.visit = Some(number);
        }
        move |level: Option<u8>| {
            let mut args = args.clone();
            args.view.level = level.or(args.view.level);
            ask(&args, None)
        }
    };
    let mut visits = visits::Visits::default();
    let mut result = Value::Null;
    let in_states = (states.iter().map(Some)).chain(states.is_empty().then_some(None));
    for state in in_states {
        if let Some(state) = state {
            let client = args.client || args.player.is_some();
            let mut run = json!({ "code": state.luau, "client": client, "player": args.player });
            if args.studio {
                run["edit"] = json!(true);
            }
            daemon_result(op::LUAU, None, run, false, Some(&args.bridge))
                .with_context(|| format!("--states {} failed", state.name))?;
        }
        let state = state.map(|state| &*state.name);
        if places.is_empty() {
            let shot = visits.show(state, &levels, shoot(None))?;
            if result.is_null() {
                result = shot;
            }
        }
        for (index, place) in places.iter().enumerate() {
            let before = places[..index].iter().filter(|other| *other == place);
            let number = before.count() as u32 + 1;
            visits.add(
                (state, place, index + 1),
                &levels,
                shoot(Some((place, number))),
            );
        }
    }
    if !places.is_empty() {
        result = visits.told()?;
    }
    visits.write(levels.len(), &output, &mut result)?;
    if !levels.is_empty() {
        result["levels"] = json!(levels);
    }
    for key in ["width", "height", "clickAs"] {
        result[key].take();
    }
    print_json_result(&compact_json(result), false)
}

pub(crate) fn record_start_command(args: RecordStartArgs) -> Result<()> {
    let mut result = daemon_result(
        op::RECORD_START,
        None,
        json!({
            "output": args.output.map(absolute_from_cwd),
            "player": args.player,
            "studio": args.studio,
            "client": args.client,
            "fps": args.fps,
            "maxSeconds": args.max_seconds,
            "when": args.when,
            "timeout": args.timeout,
            "quality": args.quality,
            "size": args.size,
            "audio": !args.no_audio,
            "view": args.view,
        }),
        false,
        None,
    )?;
    result["client"].take();
    let result = compact_json(result);
    print_json_output(&result, false)
}

pub(crate) fn record_end_command(mut args: RecordEndArgs) -> Result<()> {
    let kept = recording_review::film_path(&mut args.review, args.no_review)?;
    let mut result = try_daemon_control_request(
        op::RECORD_END,
        json!({
            "recordingId": args.recording_id,
        }),
    )?
    .context("No Renium recording is active")?;
    let put = kept.map(|kept| recording_review::put_film(&mut result, &kept));
    if result["video"] != false {
        let review = (!args.no_review).then_some(&args.review);
        recording_review::attach_review(&mut result, review);
    }
    print_tables(&result)?;
    put.unwrap_or(Ok(()))
}

pub(crate) fn list_clients_command(args: ListClientsArgs) -> Result<()> {
    let deadline = args
        .wait
        .map(|seconds| Instant::now() + Duration::from_secs_f64(seconds.clamp(0.0, 3600.0)));
    let result = loop {
        let result = daemon_result(op::STUDIOS, None, json!({}), false, Some(&args.bridge))?;
        let connected = result
            .get("clients")
            .and_then(Value::as_array)
            .is_some_and(|clients| !clients.is_empty());
        match deadline {
            Some(deadline) if !connected && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(500));
            }
            _ => break result,
        }
    };
    print_json_output(&connected_clients_output(&result), false)
}

/// Text mode lists the runtimes of one Studio without what they share or
/// only the daemon uses: the runtime and launch ids, the user id, a
/// `localFile` that is the place's own name, and the pid and place of the
/// play runtimes, which are the Edit window's. Returns whether the listing is
/// one Studio's; several Studios keep their records whole.
pub(crate) fn compact_one_studio_clients(clients: &mut [Value]) -> bool {
    let mut pids = clients.iter().map(|client| client.get("pid").cloned());
    let Some(first) = pids.next().flatten() else {
        return false;
    };
    if pids.any(|pid| pid.as_ref() != Some(&first)) {
        return false;
    }
    for client in clients.iter_mut().filter_map(Value::as_object_mut) {
        for key in [
            "runtimeId",
            "launchEditRuntimeId",
            "launchNonce",
            "playerUserId",
        ] {
            client.remove(key);
        }
        let named_like_the_place = client
            .get("localFile")
            .and_then(Value::as_str)
            .and_then(|file| Path::new(file).file_name())
            .and_then(|name| name.to_str())
            .is_some_and(|name| client.get("placeName").and_then(Value::as_str) == Some(name));
        if named_like_the_place {
            client.remove("localFile");
        }
        if client.get("role").and_then(Value::as_str) != Some("edit") {
            for key in ["pid", "placeName", "localFile"] {
                client.remove(key);
            }
        }
    }
    true
}

/// The answer `rbx cs` prints for a daemon listing of connected runtimes:
/// each client without its bridge plumbing, and the orphaned test windows.
pub(crate) fn connected_clients_output(result: &Value) -> Value {
    let mut clients = result
        .get("clients")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    // Ports and channels are daemon plumbing; a runtime id only selects
    // between several Studios.
    let single = clients.len() == 1;
    let text = !crate::app::output::global_json_output();
    for client in clients.iter_mut().filter_map(Value::as_object_mut) {
        client.remove("channels");
        client.remove("ports");
        if text {
            for key in [
                "bridgeVersion",
                "bridgeBuildUnix",
                "launchNonce",
                "launchEditRuntimeId",
            ] {
                client.remove(key);
            }
            for key in ["gameId", "placeId"] {
                if client.get(key).and_then(Value::as_i64) == Some(0) {
                    client.remove(key);
                }
            }
        }
        if single {
            client.remove("runtimeId");
        }
    }
    if text {
        compact_one_studio_clients(&mut clients);
    }
    let mut output = json!({ "clients": clients });
    if let Some(orphans) = result.get("orphans") {
        output["orphans"] = orphans.clone();
    }
    output
}

pub(crate) fn editor_review_decision_result(
    args: &EditorReviewDecisionArgs,
    bridge: &BridgeServer,
) -> Result<Value> {
    let result = bridge.call(
        "setEditorPushReviewDecision",
        json!({
            "reviewId": args.review_id,
            "decision": args.decision,
        }),
    )?;
    if result.get("accepted").and_then(Value::as_bool) != Some(true) {
        let error = result
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("Studio has no matching review awaiting a decision");
        bail!("{error}");
    }
    Ok(result)
}

pub(crate) fn editor_review_decision_command(args: EditorReviewDecisionArgs) -> Result<()> {
    let parameters = json!({
        "studioDecision": true,
        "decision": args.decision,
        "reviewId": args.review_id,
        "bridgeWaitSeconds": args.bridge.wait_seconds,
        "bridgePorts": args.bridge.ports,
    });
    let result = try_daemon_control_request(op::REVIEW_APPLY, parameters)?
        .context("No Renium review is active")?;
    print_json_output(&result, false)
}

fn single_play_launch_nonce(clients: &[Value]) -> Option<String> {
    let mut nonces = clients
        .iter()
        .filter_map(|entry| {
            entry
                .get("launchNonce")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        })
        .collect::<Vec<_>>();
    nonces.sort_unstable();
    nonces.dedup();
    (nonces.len() == 1).then(|| nonces.remove(0))
}

fn studio_play_clients(bridge: &BridgeServer, edit_runtime_id: &str) -> Vec<Value> {
    let mut clients = bridge.clients_of(edit_runtime_id);
    let edit_pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, edit_runtime_id);
    clients.retain(|entry| {
        matches!(
            entry["role"].as_str(),
            Some(BRIDGE_ROLE_PLAY_SERVER | BRIDGE_ROLE_PLAY_CLIENT)
        ) && (entry["launchEditRuntimeId"] == edit_runtime_id
            || edit_pid.as_ref().is_ok_and(|pid| entry["pid"] == *pid))
    });
    clients
}

fn play_status_is_running(status: &Value) -> bool {
    status.get("running").and_then(Value::as_bool) == Some(true)
        || status.get("starting").and_then(Value::as_bool) == Some(true)
}

/// Studio can take the next test: nothing runs, and the call that ran the last
/// one has returned.
fn play_status_is_stopped(status: &Value) -> bool {
    status["running"] == false && status["starting"] != true && status["executing"] != true
}

fn error_reports_previous_test_in_progress(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("previous test") || (lower.contains("test") && lower.contains("in progress"))
}

fn status_reports_previous_test_in_progress(status: &Value) -> bool {
    status
        .get("lastError")
        .and_then(Value::as_str)
        .is_some_and(error_reports_previous_test_in_progress)
}

/// The test of an Edit window: what the window reports, and the test's
/// connected DataModels, running or ended with close callbacks still going.
struct PlayState {
    status: Value,
    running: Vec<Value>,
    closing: Vec<Value>,
}

impl PlayState {
    fn read(bridge: &BridgeServer, edit_runtime_id: &str, limit: Option<Duration>) -> Result<Self> {
        let status = studio_play_status_for_runtime(bridge, edit_runtime_id, limit)?;
        let edit_pid = bridge
            .studio_pid_for_runtime(BridgeTarget::Edit, edit_runtime_id)
            .ok()
            .map(u64::from);
        let clients = studio_play_clients(bridge, edit_runtime_id);
        let (running, closing) = running_windows(&status, edit_pid, clients, |client| {
            play_client_is_running(bridge, client)
        });
        let mut status = status;
        if (running.iter()).any(|client| has_ended(&status, client)) {
            take_up(&mut status);
        }
        Ok(Self {
            status,
            running,
            closing,
        })
    }

    fn is_running(&self) -> bool {
        play_status_is_running(&self.status) || !self.running.is_empty()
    }

    /// Whether the running test goes on. Its server knows: the Edit window hears
    /// later that it ends, and never the mode of one a person started. One without
    /// a player may be ending where nobody knows it yet when it was `asked`.
    fn goes_on(&mut self, bridge: &BridgeServer, edit_runtime_id: &str, asked: Instant) -> bool {
        let window = |role| (self.running.iter()).find(move |client| client["role"] == role);
        let alone = window(BRIDGE_ROLE_PLAY_CLIENT).is_none();
        if let Some(server) =
            window(BRIDGE_ROLE_PLAY_SERVER).and_then(|server| play_client_status(bridge, server))
        {
            if let Some(mode) = server["mode"].as_str() {
                self.status["mode"] = json!(mode);
            }
            if !play_status_is_running(&server) {
                return false;
            }
        }
        let may_end = alone
            && self.status["mode"] != "run"
            && self.status["starting"] != true
            && asked.elapsed() < TEST_END;
        !may_end && sessions::over(bridge, edit_runtime_id).is_none()
    }

    fn into_status(mut self, bridge: &BridgeServer) -> Value {
        if !self.running.is_empty() {
            retire_play_clients(bridge, &self.closing);
            merge_play_clients_into_status(&mut self.status, self.running);
        }
        self.status
    }
}

/// Whether `client` belongs to the test that the Edit window saw end last.
fn has_ended(status: &Value, client: &Value) -> bool {
    client["launchNonce"].is_string() && client["launchNonce"] == status["endedLaunchNonce"]
}

/// Makes the status of an Edit window that took its test for ended that of the
/// running test again.
fn take_up(status: &mut Value) {
    let mut test = status["lastTest"].take();
    for key in ["mode", "players", "sessionDevice"] {
        status[key] = test[key].take();
    }
    status["launchNonce"] = status["endedLaunchNonce"].clone();
    status["running"] = json!(true);
}

/// Whether the test of a window that says it has none goes on, for the end of
/// another Studio's test was taken for its own.
pub(crate) fn test_goes_on(bridge: &BridgeServer, edit_runtime_id: &str) -> bool {
    PlayState::read(bridge, edit_runtime_id, PLAY_POLL_LIMIT)
        .is_ok_and(|state| play_status_is_running(&state.status))
}

/// The windows of a test, those that still run apart from those that close.
/// When any Edit window of the computer ends a test with windows of its own,
/// Studio tells all of them and each takes its own test for ended, so only the
/// server of that one knows whether it goes on.
fn running_windows(
    status: &Value,
    edit_pid: Option<u64>,
    clients: Vec<Value>,
    runs: impl Fn(&Value) -> bool,
) -> (Vec<Value>, Vec<Value>) {
    if play_status_is_running(status) {
        return (clients, Vec::new());
    }
    let own = |client: &Value| (client["pid"].as_u64()).is_some_and(|pid| Some(pid) != edit_pid);
    let goes_on = clients.iter().any(|client| {
        client["role"] == BRIDGE_ROLE_PLAY_SERVER
            && own(client)
            && has_ended(status, client)
            && runs(client)
    });
    clients.into_iter().partition(|client| {
        own(client)
            && if has_ended(status, client) {
                goes_on
            } else {
                runs(client)
            }
    })
}

fn play_client_target(client: &Value) -> BridgeTarget {
    if client["role"] == BRIDGE_ROLE_PLAY_CLIENT {
        BridgeTarget::Client
    } else {
        BridgeTarget::Main
    }
}

fn play_client_status(bridge: &BridgeServer, client: &Value) -> Option<Value> {
    bridge
        .call_for_runtime_with_timeout(
            "startStopPlay",
            json!({}),
            play_client_target(client),
            client["runtimeId"].as_str()?,
            Some(Duration::from_millis(500)),
        )
        .ok()
}

fn play_client_is_running(bridge: &BridgeServer, client: &Value) -> bool {
    play_client_status(bridge, client).is_some_and(|status| play_status_is_running(&status))
}

fn merge_play_clients_into_status(status: &mut Value, clients: Vec<Value>) {
    let launch_nonce = single_play_launch_nonce(&clients);
    status["running"] = Value::Bool(true);
    status["starting"] = Value::Bool(false);
    status["clients"] = json!(clients);
    if let Some(launch_nonce) = launch_nonce {
        status["launchNonce"] = Value::String(launch_nonce);
    }
}

fn retire_play_clients(bridge: &BridgeServer, clients: &[Value]) {
    for client in clients {
        if let Some(runtime_id) = client.get("runtimeId").and_then(Value::as_str) {
            bridge.retire_runtime(runtime_id);
        }
    }
}

fn play_stop_runtimes<'a>(clients: &'a [Value], edit: Option<&Value>) -> Vec<&'a Value> {
    let source = edit
        .and_then(|edit| {
            clients.iter().find(|client| {
                client["role"] == BRIDGE_ROLE_PLAY_SERVER
                    && client["placeId"] == edit["placeId"]
                    && client["gameId"] == edit["gameId"]
            })
        })
        .or_else(|| {
            let mut servers = clients
                .iter()
                .filter(|client| client["role"] == BRIDGE_ROLE_PLAY_SERVER);
            let only = servers.next()?;
            servers.next().is_none().then_some(only)
        });
    // Only the server that matches the Edit place receives EndTest. Sending it
    // from several servers concurrently completes the shared executor twice
    // and can crash Edit; a server that does not match is not this session's.
    clients
        .iter()
        .filter(|client| {
            client["role"] != BRIDGE_ROLE_PLAY_SERVER
                || source.is_some_and(|source| std::ptr::eq(*client, source))
        })
        .collect()
}

/// Has Studio itself end a test, as a person's Stop does. The server of one that
/// still comes up has no plugin to ask, nor has one that stands at a breakpoint
/// in its first lines or where Studio ended the plugin.
fn stop_in_studio(bridge: &BridgeServer, edit_runtime_id: &str, own_processes: bool) -> Result<()> {
    use crate::studio::native::serializer;

    let pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, edit_runtime_id)?;
    if let Some(session) = crate::studio::headless::of(pid) {
        return session.stop_test();
    }
    let info = bridge.cached_bridge_info_for_runtime(BridgeTarget::Edit, edit_runtime_id)?;
    let title = serializer::target_name(pid, &info.place_name)?;
    let action = if own_processes {
        "cleanupServersAndPlayersAction"
    } else {
        "simulationResetAction"
    };
    serializer::trigger_studio_action(pid, &title, action).map(drop)
}

/// Returns whether the server was among them, which ends the test for all.
fn request_play_runtimes_to_stop(
    bridge: &BridgeServer,
    edit_runtime_id: &str,
    clients: &[Value],
    request: &Value,
) -> bool {
    let players = clients
        .iter()
        .filter(|client| client["role"] == BRIDGE_ROLE_PLAY_CLIENT)
        .filter_map(|client| client["runtimeId"].as_str().map(str::to_string))
        .collect::<Vec<_>>();
    input::end_gamepads(bridge, edit_runtime_id, &players);
    let inventory = bridge.clients_of(edit_runtime_id);
    // The runtimes are told at the same time, with a short wait: a runtime
    // that is already tearing down never answers, and the Edit window's own
    // stop call is what ends the session.
    let targets = play_stop_runtimes(clients, edit_client(&inventory, edit_runtime_id))
        .into_iter()
        .filter_map(|client| Some((play_client_target(client), client["runtimeId"].as_str()?)))
        .collect::<Vec<_>>();
    thread::scope(|scope| {
        for (target, runtime_id) in &targets {
            scope.spawn(for_request(move || {
                let answer = bridge.call_for_runtime_with_timeout(
                    "startStopPlay",
                    request.clone(),
                    *target,
                    runtime_id,
                    Some(Duration::from_millis(600)),
                );
                log_global(
                    5,
                    format_args!(
                        "[renium] play stop request to {target:?} {runtime_id}: {}",
                        match &answer {
                            Ok(value) => serde_json::to_string(value).unwrap_or_default(),
                            Err(error) => format!("error {error:#}"),
                        }
                    ),
                );
            }));
        }
    });
    targets
        .iter()
        .any(|(target, _)| *target == BridgeTarget::Main)
}

fn stop_studio_play_with_bridge_result(
    bridge: &BridgeServer,
    ends: Ends<'_>,
    wait: PollWait<'_>,
) -> Result<Value> {
    let edit_runtime_id = bridge
        .runtime_pin_for_selector(BridgeTarget::Edit, None)?
        .runtime_id;
    keep_behind(bridge, &edit_runtime_id)?;
    stop_play_session(bridge, &edit_runtime_id, ends, wait)
}

// BindToClose gets 30 seconds; Studio's own teardown gets a further 10.
const STOP_TIMEOUT: Duration = Duration::from_secs(40);
/// A server of a test that has answered nothing for this long does not run
/// its BindToClose: it is frozen or stands at a breakpoint.
const SERVER_IS_FROZEN: Duration = Duration::from_secs(35);
/// A stop that takes this long says what it waited for.
const SLOW_STOP: Duration = Duration::from_secs(3);
/// One in which nothing of the game took long is only told from here on.
const VERY_SLOW_STOP: Duration = Duration::from_secs(10);

fn stop_waited_for(waits: &[String], game_ran: bool, began: SystemTime) -> Option<String> {
    if !waits.is_empty() {
        return Some(waits.join("; "));
    }
    let took = began.elapsed().unwrap_or_default();
    let seconds = took.as_secs();
    match game_ran {
        false => Some(format!(
            "the test was still starting; Studio took {seconds} s to end it"
        )),
        true => {
            (took >= VERY_SLOW_STOP).then(|| format!("Studio took {seconds} s to end the test"))
        }
    }
}

/// Which test a stop may end.
#[derive(Clone, Copy)]
pub(crate) enum Ends<'a> {
    Any,
    /// Only one that Renium started, for the user plays in any other.
    Renium,
    Launch(&'a str),
}

impl<'a> Ends<'a> {
    fn by(args: &'a StartStopPlayArgs) -> Self {
        let by_agent = crate::daemon::request_caller().is_some_and(|caller| caller.is_agent);
        match args.owned_launch.as_deref() {
            Some(launch) => Self::Launch(launch),
            None if by_agent && !args.users_play => Self::Renium,
            None => Self::Any,
        }
    }
}

const USERS_PLAY: &str = "The user started this Play in Studio: read in it, change nothing and leave it running. `-w 300` waits until they end it. Only when they asked you to end it: `rbx play -x --users-play`";

/// Ends the test of an Edit window and returns once its DataModels are gone.
/// A test DataModel drops its bridge channels when Studio unloads its plugins,
/// after the game's close callbacks and data saves have finished. A test that
/// is already ending is only waited for: another stop would cut them short.
/// Answers with the status when nothing ran.
pub(crate) fn stop_play_session(
    bridge: &BridgeServer,
    edit_runtime_id: &str,
    ends: Ends<'_>,
    wait: PollWait<'_>,
) -> Result<Value> {
    let began = SystemTime::now();
    let deadline = Instant::now() + STOP_TIMEOUT;
    let mut state = PlayState::read(bridge, edit_runtime_id, None)?;
    let session_device = state.status["sessionDevice"].clone();
    let engine = bridge.studio_pid_for_runtime(BridgeTarget::Edit, edit_runtime_id);
    let engine = engine.ok();
    let session = engine.and_then(crate::studio::headless::of);
    let own_processes = state.status["mode"] == "multi";
    let mut ask_runtimes = state.is_running();
    let mut ask_edit = ask_runtimes
        || state.closing.is_empty() && status_reports_previous_test_in_progress(&state.status);
    let launch_nonce = state.status["launchNonce"]
        .as_str()
        .filter(|nonce| !nonce.is_empty())
        .map(str::to_string)
        .or_else(|| single_play_launch_nonce(&state.running));
    match ends {
        Ends::Launch(launch) => anyhow::ensure!(
            !ask_runtimes || launch_nonce.as_deref() == Some(launch),
            "A different Play session is active. Check `rbx cs` before stopping it"
        ),
        Ends::Renium => anyhow::ensure!(!ask_runtimes || launch_nonce.is_some(), USERS_PLAY),
        Ends::Any => {}
    }
    recording::judge_ending(bridge, &state.running);
    let runtimes = state.running.iter().map(|client| &client["runtimeId"]);
    (runtimes.filter_map(Value::as_str)).for_each(fps::put_back_in);
    let outlived = (state.running.iter()).any(|client| has_ended(&state.status, client));
    let mut connected = HashSet::new();
    let mut players = HashSet::new();
    let mut frozen = None;
    let mut result = if !ask_edit && state.closing.is_empty() {
        state.status
    } else {
        let request = json!({ "stop": true, "launchNonce": launch_nonce });
        loop {
            for client in state.running.iter().chain(&state.closing) {
                let Some(pid) = client["pid"].as_u64().and_then(|pid| pid.try_into().ok()) else {
                    continue;
                };
                connected.insert(pid);
                if client["role"] == BRIDGE_ROLE_PLAY_CLIENT {
                    players.insert(pid);
                }
            }
            let tests = connected.iter().filter(|pid| Some(**pid) != engine);
            tests.copied().for_each(shortage::closes);
            if ask_runtimes {
                ask_runtimes = !request_play_runtimes_to_stop(
                    bridge,
                    edit_runtime_id,
                    &state.running,
                    &request,
                ) && stop_in_studio(bridge, edit_runtime_id, own_processes)
                    .inspect_err(|error| {
                        log_global(
                            5,
                            format_args!("[renium] Studio's own Stop did not run: {error:#}"),
                        );
                    })
                    .is_err();
            }
            if ask_edit
                && let Ok(answer) = bridge.call_for_runtime_with_timeout(
                    "startStopPlay",
                    request.clone(),
                    BridgeTarget::Edit,
                    edit_runtime_id,
                    Some(Duration::from_secs(2)),
                )
            {
                ensure_plugin_api_ok(&answer)?;
                ask_edit = false;
            }
            let unread = match PlayState::read(bridge, edit_runtime_id, PLAY_POLL_LIMIT) {
                Ok(current) => {
                    state = current;
                    None
                }
                Err(error) if bridge.studio_ended(edit_runtime_id) => return Err(error),
                Err(error) => Some(error),
            };
            if own_processes && frozen.is_none() {
                frozen = close_frozen_test(bridge, edit_runtime_id, &state);
            }
            close_deserted_players(bridge, edit_runtime_id, &state);
            let out_of_time = Instant::now() >= deadline;
            if !ask_edit && !state.is_running() && (state.closing.is_empty() || out_of_time) {
                retire_play_clients(bridge, &state.closing);
                break json!({ "ok": true, "action": "stop", "status": state.status });
            }
            if out_of_time {
                let reason = match unread {
                    Some(error) => format!("{error:#}"),
                    None => {
                        let closing =
                            crate::studio::diagnosis::closing(session.as_ref(), &connected, began);
                        stop_waited_for(&closing.waits, !connected.is_empty(), began)
                            .unwrap_or_default()
                    }
                };
                bail!(
                    "Studio did not finish stopping within {} s: {reason}",
                    STOP_TIMEOUT.as_secs()
                );
            }
            wait(PLAY_POLL);
        }
    };
    let mut closing = crate::studio::diagnosis::closing(session.as_ref(), &connected, began);
    let launch = launch_nonce.unwrap_or_default();
    play_news::drop_told(edit_runtime_id, &launch, &mut closing.errors);
    if let Some(silent) = frozen {
        result["waitedFor"] = json!(format!(
            "the server had answered nothing for {} s (at a breakpoint or frozen), so its windows were closed without BindToClose",
            silent.as_secs()
        ));
    } else if outlived && closing.waits.is_empty() {
        result["waitedFor"] = json!(
            "another Studio's test had ended, and Studio's Edit window had taken this one for ended too; its server waits 4 s for the window then"
        );
    } else if began.elapsed().unwrap_or_default() >= SLOW_STOP
        && let Some(reason) = stop_waited_for(&closing.waits, !connected.is_empty(), began)
    {
        result["waitedFor"] = json!(reason);
    }
    if !closing.errors.is_empty() {
        result["closeErrors"] = json!(closing.errors);
    }
    // Time enough for BindToClose: what still runs now does not end by itself.
    if Instant::now() < deadline
        && let Ok(edit) = bridge.studio_pid_for_runtime(BridgeTarget::Edit, edit_runtime_id)
    {
        note_ended_windows(edit, connected, |pid| players.contains(&pid));
    }
    let closed =
        close_leftover_test_processes(bridge, edit_runtime_id, Duration::from_secs(5), wait);
    if let Some(session) = session {
        while session.in_test() == Some(true) && Instant::now() < deadline {
            wait(PLAY_POLL);
        }
    }
    let had_device = session_device.is_object();
    let restores_device = had_device && !own_processes;
    let leaves_level =
        [&result, &result["status"]].map(|status| status["restoringDevice"] == true) != [false; 2];
    if restores_device || leaves_level {
        match device::restore(bridge, edit_runtime_id) {
            Ok(()) if restores_device => result["device"] = json!("restored"),
            Ok(()) => {}
            Err(error) => {
                result["deviceError"] = json!(format!(
                    "Studio's own device is not back: {error:#}. `rbx dev off` ends the simulation"
                ));
            }
        }
    }
    if had_device {
        result["sessionDevice"] = session_device;
    }
    bridge.clear_runtime_pins();
    if !closed.is_empty() {
        result["closedProcesses"] = json!(closed);
    }
    Ok(result)
}

/// How long one status read of a loop that polls Studio waits.
const PLAY_POLL_LIMIT: Option<Duration> = Some(Duration::from_millis(1_100));

fn studio_play_status_for_runtime(
    bridge: &BridgeServer,
    runtime_id: &str,
    limit: Option<Duration>,
) -> Result<Value> {
    let status = bridge.call_for_runtime_with_timeout(
        "startStopPlay",
        json!({}),
        BridgeTarget::Edit,
        runtime_id,
        limit,
    )?;
    ensure_plugin_api_ok(&status)?;
    Ok(status)
}

/// How long the players of a test that ends are gone before its server, and
/// that before its Edit window knows.
const PLAY_END: Duration = Duration::from_secs(1);
/// The same on a busy computer.
const TEST_END: Duration = Duration::from_secs(5);

/// What the Edit window tells of its last test once that has ended.
fn ended_play_status(bridge: &BridgeServer, runtime_id: &str) -> Option<Value> {
    let gone = Instant::now();
    loop {
        let status = studio_play_status_for_runtime(bridge, runtime_id, PLAY_POLL_LIMIT).ok()?;
        if play_status_is_stopped(&status) {
            return Some(status);
        }
        if status["starting"] == true
            || gone.elapsed() >= PLAY_END
            || sessions::has_server(bridge, runtime_id)
        {
            return None;
        }
        thread::sleep(PLAY_POLL);
    }
}

/// Waits until Studio has ended the previous test. Returns the status of a
/// session that is still active instead.
fn wait_for_studio_play_ready(
    bridge: &BridgeServer,
    runtime_id: &str,
    wait: PollWait<'_>,
) -> Result<Option<Value>> {
    let asked = Instant::now();
    let deadline = asked + STOP_TIMEOUT;
    let mut restored = false;
    loop {
        let mut state = PlayState::read(bridge, runtime_id, None)?;
        close_deserted_players(bridge, runtime_id, &state);
        let out_of_time = Instant::now() >= deadline;
        if state.is_running() && (state.goes_on(bridge, runtime_id, asked) || out_of_time) {
            return Ok(Some(state.into_status(bridge)));
        }
        if play_status_is_stopped(&state.status) && (state.closing.is_empty() || out_of_time) {
            if state.status["restoringDevice"] != true || out_of_time {
                retire_play_clients(bridge, &state.closing);
                return Ok(None);
            }
            // The plugin restores the device of a test that ended in Studio
            // only after a pause.
            if !std::mem::replace(&mut restored, true)
                && device::restore(bridge, runtime_id).is_ok()
            {
                continue;
            }
        }
        if out_of_time {
            bail!(
                "Studio did not finish the previous Play within {} s, so this one did not start. Run the command again; if that repeats, save and reopen this Studio with `rbx ro`",
                STOP_TIMEOUT.as_secs()
            );
        }
        wait(PLAY_POLL);
    }
}

pub(crate) struct TestLaunch {
    pub(crate) nonce: String,
    pub(crate) edit_runtime_id: String,
    pub(crate) every: Every,
    /// Whether this is the first try of its command.
    pub(crate) first: bool,
    /// Whether an ordinary Play has a server of its own for what it tries.
    pub(crate) lent: bool,
}

#[cfg(test)]
mod play_state_tests {
    use super::*;
    use crate::studio::bridge::BridgeInfoPayload;
    use crate::studio::bridge::routing_tests::{
        connect_from, edit_info, fixture, play_info, runs_in,
    };
    use std::net::TcpStream;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    #[test]
    fn a_list_of_studios_names_the_plugins_build_in_json_alone() {
        use crate::app::output::{CaptureMode, capture_output};
        let client = |runtime: &str, pid: u32| {
            json!({
                "runtimeId": runtime, "role": "edit", "pid": pid, "placeId": 0, "gameId": 7,
                "bridgeVersion": "1.2.3", "bridgeBuildUnix": 9, "ports": [1], "channels": 2,
            })
        };
        let listed = json!({ "clients": [client("one", 1), client("two", 2)] });
        let of = |mode| {
            let mut output = Value::Null;
            let (result, ..) = capture_output(mode, || {
                output = connected_clients_output(&listed);
                Ok(())
            });
            result.unwrap();
            output["clients"][0].clone()
        };
        let text = json!({ "runtimeId": "one", "role": "edit", "pid": 1, "gameId": 7 });
        assert_eq!(of(CaptureMode::Text), text);
        let mut whole = text;
        whole["placeId"] = json!(0);
        whole["bridgeVersion"] = json!("1.2.3");
        whole["bridgeBuildUnix"] = json!(9);
        assert_eq!(of(CaptureMode::Json), whole);
    }

    #[test]
    fn a_start_on_a_busy_computer_waits_as_long_as_its_server_needed() {
        let start = Instant::now();
        let load = Duration::from_secs(30);
        let plan = PlayLaunchPlan::Play;
        assert!(plan.start_was_ignored(load, false));
        assert!(!plan.start_was_ignored(load, true));
        for (server, gives_up) in [(0, 60), (5, 40), (39, 117)] {
            let after = |seconds| start + Duration::from_secs(seconds);
            assert_eq!(plan.start_deadline(start, after(server)), after(gives_up));
        }
    }

    #[test]
    fn a_start_on_an_overloaded_computer_gets_more_time() {
        let started = Instant::now();
        let after = |seconds| started + Duration::from_secs(seconds);
        for (now, overloaded, looks_again) in [
            (60, true, Some(80)),
            (60, false, None),
            (230, true, Some(240)),
            (240, true, None),
        ] {
            let next = more_time(started, after(now), || overloaded);
            assert_eq!(next, looks_again.map(after));
        }
    }

    #[test]
    fn a_studio_that_stands_still_has_not_dropped_the_start() {
        let started = Instant::now();
        let plan = PlayLaunchPlan::Multi(2);
        // Asks as the start does until it is taken for dropped.
        let dropped_after = |answers: &dyn Fn(f64) -> (f64, bool)| {
            let (mut now, mut unseen) = (started, started);
            loop {
                let (took, answered) = answers((now - started).as_secs_f64());
                let asked = now;
                now += Duration::from_secs_f64(took);
                unseen = unseen_since(unseen, asked, now, answered);
                if plan.start_was_ignored(now - unseen, false) {
                    return (now - started).as_secs();
                }
                now += PLAY_POLL.max((now - asked) * 2);
            }
        };
        assert_eq!(dropped_after(&|_| (0.0, true)), 30);
        assert_eq!(dropped_after(&|_| (1.0, true)), 46);
        let stands = |at: f64| (8.0..32.5).contains(&at);
        let still = dropped_after(&|at| {
            if stands(at) {
                (1.1, false)
            } else {
                (0.0, true)
            }
        });
        assert!((60..66).contains(&still), "{still}");
    }

    #[test]
    fn every_limit_takes_an_hour_and_refuses_more_before_anything_runs() {
        use clap::Parser;
        for command in [
            "l true -t",
            "lc true 1 -t",
            "l true --detach sampler --lifetime",
            "wait true -t",
            "go Part -t",
            "play -s --until true -t",
            "test --until true -t",
        ] {
            let parse = |limit: &str| {
                let line = format!("rbx {command} {limit}");
                crate::cli::Cli::try_parse_from(line.split(' '))
            };
            assert!(parse("3600").is_ok(), "{command}");
            let refused = parse("3601").err().unwrap().to_string();
            assert!(refused.contains("3600 seconds"), "{command}: {refused}");
        }
    }

    #[test]
    fn a_start_waits_for_the_loading_screen_unless_it_waits_for_the_screen() {
        for (line, kept, seconds) in [
            ("play -s", None, 30),
            ("play -s", Some("DataService.get(me)"), 10),
            ("play -s", Some("Main.Loading"), 0),
            ("play -s --until DataService.get(me)", None, 10),
            ("play -s --until-console loaded", None, 10),
            ("play -s --until Main.Loading", None, 0),
            ("play -s --client-until Main.Loading", None, 0),
        ] {
            let args = <StartStopPlayArgs as clap::Parser>::try_parse_from(line.split(' '));
            assert_eq!(
                cover_seconds(&args.unwrap(), kept),
                seconds,
                "{line} {kept:?}"
            );
        }
    }

    #[test]
    fn limits_past_two_minutes_are_kept_whole() {
        assert_eq!(default_luau_run_timeout("task.wait(150) return 1"), 160.0);
        assert_eq!(default_luau_run_timeout("return saved('Ann')"), 60.0);
        let won = "return till(function() return Round.over end, 45)";
        assert!(default_luau_run_timeout(won) > 50.0);
        assert!(default_luau_run_timeout("stand(me, a) stand(me, b)") >= 24.0);
        assert_eq!(
            default_luau_run_timeout("for _ = 1, 3 do task.wait(200) end"),
            210.0
        );
        assert_eq!(
            default_luau_run_timeout("workspace:WaitForChild('Map', 9e9)"),
            DEFAULT_LUAU_TIMEOUT_SECONDS
        );
        for (code, seconds) in [
            ("workspace:WaitForChild('Map', 15)", 25.0),
            (
                "local started = os.clock() while os.clock() - started < 40 do task.wait() end",
                50.0,
            ),
            ("return 1 -- task.wait(90)", DEFAULT_LUAU_TIMEOUT_SECONDS),
            ("repeat task.wait(0.1) until workspace.Ready.Value", 30.0),
            ("for _ = 1, 9 do print(1) end", DEFAULT_LUAU_TIMEOUT_SECONDS),
        ] {
            assert_eq!(default_luau_run_timeout(code), seconds, "{code}");
        }
        assert_eq!(result_run_seconds(400.0, 50.0), 350.0);
        assert_eq!(wait_probe_run_limit(5.0, 300.0, true), 300.0);
        assert_eq!(fixed_wait_seconds("5000s"), Some(5000.0));
        for (said, seconds) in [
            ("30", 30.0),
            ("3500", 3.5),
            ("3500ms", 3.5),
            ("90s", 90.0),
            ("2m", 120.0),
        ] {
            assert_eq!(fixed_wait(said).unwrap(), Some(seconds));
        }
        for said in ["90", "999", "90000", "5000s"] {
            assert!(fixed_wait(said).is_err(), "{said}");
        }
    }

    #[test]
    fn wait_observes_and_captures_the_same_client() {
        use clap::Parser;
        let args = [
            "wait",
            "-p",
            "2",
            "shared.Ready",
            "--result",
            "shared.Score",
            "--shot",
        ];
        let unnamed = WaitUntilArgs::try_parse_from(args).unwrap();
        let named = WaitUntilArgs::try_parse_from(args.into_iter().chain(["ready.png"])).unwrap();
        crate::daemon::TEST_DAEMON.set(Some(|operation, params| {
            assert_eq!(params["player"], "2");
            match operation {
                op::WAIT => {
                    assert_eq!(params["result"], "shared.Score");
                    json!({"ok":true,"result":42})
                }
                op::SHOT => {
                    assert_eq!(params["client"], true);
                    let path = params["output"].as_str().unwrap_or("kept.png");
                    json!({"ok":true,"path":path})
                }
                _ => panic!("unexpected operation {operation}"),
            }
        }));
        let output = [unnamed, named]
            .map(|args| crate::app::output::capture_json_output(|| wait_until_command(args)));
        crate::daemon::TEST_DAEMON.set(None);
        let [unnamed, named] = output.map(Result::unwrap);
        assert_eq!(unnamed["result"], 42);
        assert_eq!(unnamed["shot"]["path"], "kept.png");
        let here = std::env::current_dir().unwrap().join("ready.png");
        assert_eq!(named["shot"]["path"], json!(here));
    }

    #[test]
    fn a_wait_that_runs_out_is_still_captured_where_it_ran() {
        use crate::app::output::{CaptureMode, capture_output};
        use clap::Parser;
        crate::daemon::TEST_DAEMON.set(Some(|operation, params| match operation {
            op::WAIT => json!({"ok":false,"timedOut":true,"result":7}),
            op::SHOT => {
                assert_eq!(
                    (&params["player"], &params["client"]),
                    (&json!("Ann"), &json!(true))
                );
                json!({"ok":true,"path":"late.png"})
            }
            _ => panic!("unexpected operation {operation}"),
        }));
        let line = "wait game.Players.Ann.PlayerGui.Main.Visible --result 7 --shot";
        let args = WaitUntilArgs::try_parse_from(line.split(' ')).unwrap();
        let (outcome, output, _) =
            capture_output(CaptureMode::Structured, || wait_until_command(args));
        crate::daemon::TEST_DAEMON.set(None);
        assert!(outcome.is_err());
        let output = output.unwrap();
        assert_eq!(output["result"], 7);
        assert_eq!(output["readAt"], "timeout");
        assert_eq!(output["shot"]["path"], "late.png");
    }

    #[test]
    fn go_sends_every_target_in_order() {
        use clap::Parser;
        let args = GotoArgs::try_parse_from([
            "go",
            "Obby.Stage1",
            "Obby.Finish",
            "--pos",
            "-3,4,5",
            "--pos",
            "6,7,8",
            "--near",
            "2",
            "--through",
            "characters",
            "-p",
            "1",
        ])
        .unwrap();
        crate::daemon::TEST_DAEMON.set(Some(|operation, params| {
            assert_eq!(operation, op::GOTO);
            assert_eq!(params["targets"], json!(["Obby.Stage1", "Obby.Finish"]));
            assert_eq!(params["pos"], json!(["-3,4,5", "6,7,8"]));
            assert_eq!(params["near"], 2.0);
            assert_eq!(params["through"], json!(["characters"]));
            assert_eq!(params["player"], "1");
            json!({"ok":true,"reached":["on Workspace.Obby.Finish"]})
        }));
        let output = crate::app::output::capture_json_output(|| goto_command(args));
        crate::daemon::TEST_DAEMON.set(None);
        assert_eq!(output.unwrap()["reached"][0], "on Workspace.Obby.Finish");
    }

    #[test]
    fn test_push_keeps_named_scripts_and_restarts() {
        use clap::Parser;
        let args = crate::cli::TestPlayArgs::try_parse_from([
            "test",
            "--push",
            "A",
            "B",
            "--device",
            "iPhone 16 Pro",
            "--until",
            "true",
        ])
        .unwrap()
        .into_play_args();
        assert_eq!(
            args.push.as_deref().unwrap(),
            [PathBuf::from("A"), PathBuf::from("B")]
        );
        assert!(args.start && args.restart && args.stop_after);
        use PlayLaunchPlan::{Multi, Play, Run};
        assert_eq!(restart_plan(&args, Some(Run), false).0, Play);
        assert_eq!(restart_plan(&args, Some(Multi(2)), false).0, Multi(2));
        for (typed, plan) in [
            (&["play", "-s", "-p", "1"][..], Some(Play)),
            (&["play", "-s", "-p", "1", "--mode", "play"], Some(Multi(1))),
            (&["play", "-s", "-p", "2"], Some(Multi(2))),
            (&["play", "-s", "--mode", "run"], Some(Run)),
            (&["play", "-s"], None),
        ] {
            let args = StartStopPlayArgs::try_parse_from(typed).unwrap();
            assert!(validate_play_args(&args).is_ok(), "{typed:?}");
            assert_eq!(asked_plan(&args), plan, "{typed:?}");
        }
        assert!(ensure_room(None, 0, 8).is_ok() && ensure_room(None, 7, 1).is_ok());
        assert!(ensure_room(None, 0, 9).is_err() && ensure_room(None, 7, 2).is_err());
        assert_eq!([1, 8, 9, 16, 50].map(first_players), [1, 8, 1, 8, 2]);
        let leave = ["play", "--leave", "-p", "Player3"];
        let leave = StartStopPlayArgs::try_parse_from(leave).unwrap();
        assert_eq!(leave.players, Some(3));
        let off = crate::cli::TestPlayArgs::try_parse_from(["test", "--device", "off"])
            .unwrap()
            .into_play_args();
        assert_eq!(restart_plan(&off, Some(Run), false).0, Run);
        let all = crate::cli::TestPlayArgs::try_parse_from(["test", "--push"]).unwrap();
        assert_eq!(all.push, Some(Vec::new()));
    }

    #[test]
    fn a_restart_after_a_trial_keeps_the_process_a_player_asked_for() {
        use PlayLaunchPlan::{Multi, Play};
        let window = "tried-window";
        let saves = Saves {
            mode: SavesMode::Copy,
            block_http: false,
        };
        let args = |words: &[&str]| <StartStopPlayArgs as clap::Parser>::parse_from(words);
        let again = args(&["play", "-r"]);
        let slower = |times: f64| {
            let settings = json!({ "inDelay": 0, "outDelay": 0, "slower": times });
            sessions::connects(window, "Player1".into(), Some(settings));
        };
        for (lent, kept) in [(false, Multi(1)), (true, Play)] {
            sessions::began(Instant::now(), 0, window, Multi(1), saves, Every::default());
            sessions::tries(window, "--with try", "Main", lent);
            assert_eq!(kept_plan(Some(Multi(1)), window, &again), Some(kept));
            slower(1.0);
            assert_eq!(kept_plan(Some(Multi(1)), window, &again), Some(kept));
            slower(4.0);
            assert_eq!(kept_plan(Some(Multi(1)), window, &again), Some(Multi(1)));
            let plain = args(&["play", "-r", "--plain"]);
            assert_eq!(kept_plan(Some(Multi(1)), window, &plain), Some(kept));
            assert_eq!(kept_plan(Some(Multi(2)), window, &again), Some(Multi(2)));
        }
    }

    #[test]
    fn a_start_for_other_players_names_the_command_that_gets_them() {
        use clap::Parser;
        let session = |mode: &str, players: usize| json!({ "mode": mode, "clients": vec![json!({ "role": BRIDGE_ROLE_PLAY_CLIENT }); players] });
        let start = |running: Value, players| {
            ensure_same_players(&running, Some(players)).map_err(|error| error.to_string())
        };
        assert!(ensure_same_players(&session("multi", 2), None).is_ok());
        let slow = StartStopPlayArgs::try_parse_from(["play", "-s", "--net", "high"]).unwrap();
        assert_eq!(
            ensure_same_session(&session("play", 1), &slow, "no-window")
                .unwrap_err()
                .to_string(),
            "--net goes with a start, and a session is running: `rbx play -r --net high` restarts it with that network, and `rbx net set -p 1 --preset high` changes client 1 without a restart"
        );
        assert!(start(session("multi", 2), 2).is_ok());
        assert!(start(session("play", 1), 1).is_ok());
        for (running, players, error) in [
            (
                session("play", 1),
                2,
                "A session with 1 client is running: `rbx play -r -p 2` restarts it with 2",
            ),
            (
                session("multi", 2),
                1,
                "A session with 2 clients is running: `rbx play -r -p 1` restarts it with 1",
            ),
            (
                session("multi", 3),
                2,
                "A session with 3 clients is running: `rbx play -r -p 2` restarts it with 2",
            ),
            (
                session("multi", 2),
                3,
                "A session with 2 clients is running: `rbx play -r -p 3` restarts it with 3, and `rbx play --add-players 1` adds to it",
            ),
        ] {
            assert_eq!(start(running, players).unwrap_err(), error);
        }
    }

    #[test]
    fn a_start_names_its_saves_and_a_restart_keeps_them() {
        use clap::Parser;
        let play = |args: &[&str]| StartStopPlayArgs::try_parse_from(args);
        let test = crate::cli::TestPlayArgs::try_parse_from(["test", "--saves", "fresh"])
            .unwrap()
            .into_play_args();
        assert_eq!(test.saves, Some(SavesMode::Fresh));
        assert!(play(&["play", "-x", "--saves", "copy"]).is_err());
        let status = play(&["play", "--saves", "copy"]).unwrap();
        assert!(validate_play_args(&status).is_err());
        let real = play(&["play", "-p", "2", "--saves", "real"]).unwrap();
        assert!(validate_play_args(&real).is_ok());
        assert_eq!(play(&["play", "-s"]).unwrap().saves, None);
        for (words, starts) in [
            (&["play", "-s", "--net", "high"][..], true),
            (&["play", "-r", "-p", "2", "--net", "off"], true),
            (&["play", "--net", "high"], false),
            (&["play", "-s", "--mode", "run", "--net", "high"], false),
            (&["play", "-s", "--join", "--net", "high"], true),
            (&["play", "-s", "--pf", "galaxy-a14"], true),
            (&["play", "-r", "--pf", "off", "--join"], true),
            (&["play", "--pf", "4x"], false),
            (&["play", "-s", "--mode", "run", "--pf", "4x"], false),
            (&["play", "-s", "--join", "--pf", "4x"], false),
            (&["play", "-r", "-p", "1", "--join"], true),
            (&["play", "-s", "-p", "2", "--join"], false),
            (&["play", "--join"], false),
            (&["play", "--leave", "-p", "1"], true),
            (&["play", "--leave"], false),
        ] {
            let checked = validate_play_args(&play(words).unwrap());
            assert_eq!(checked.is_ok(), starts, "{words:?}");
        }
        for saves in [&["--saves", "real"][..], &[]] {
            let blocked = play(&[&["play", "-s", "--block-http"][..], saves].concat()).unwrap();
            assert!(validate_play_args(&blocked).is_err());
        }
        for (line, valid) in [
            (&["play", "-s"][..], true),
            (&["play"], false),
            (&["play", "-s", "--saves", "real"], false),
        ] {
            let seeded = play(&[line, &["--seed", "Main/7=null"]].concat()).unwrap();
            assert_eq!(validate_play_args(&seeded).is_ok(), valid, "{line:?}");
        }

        let saves = |mode| Saves {
            mode,
            block_http: true,
        };
        sessions::began(
            Instant::now(),
            0,
            "saves-window",
            PlayLaunchPlan::Run,
            saves(SavesMode::Fresh),
            Every::default(),
        );
        assert_eq!(
            sessions::launched_as("saves-window"),
            Some((PlayLaunchPlan::Run, saves(SavesMode::Copy)))
        );
    }

    #[test]
    fn an_older_daemon_is_never_asked_for_separate_saves() {
        use clap::Parser;
        crate::daemon::TEST_DAEMON.set(Some(|operation, _| {
            assert_eq!(operation, op::CAP);
            json!({})
        }));
        let answers = [
            &["play", "-s", "--saves", "copy"][..],
            &["play", "-r", "--saves", "fresh"],
        ]
        .map(|args| {
            start_stop_play_command(StartStopPlayArgs::try_parse_from(args).unwrap())
                .unwrap_err()
                .to_string()
        });
        crate::daemon::TEST_DAEMON.set(None);
        for answer in answers {
            assert!(answer.contains("older than this rbx"), "{answer}");
        }
    }

    #[test]
    fn play_stop_completes_only_the_source_executor_and_still_stops_orphaned_servers() {
        let edit = json!({"placeId":11,"gameId":7});
        let source = json!({"role":"play-server","placeId":11,"gameId":7});
        let destination = json!({"role":"play-server","placeId":12,"gameId":7});
        let client = json!({"role":"play-client","placeId":12,"gameId":7});
        let multi = [destination.clone(), client.clone(), source.clone()];
        assert_eq!(play_stop_runtimes(&multi, Some(&edit)), [&client, &source]);
        let solo = [destination.clone(), client.clone()];
        assert_eq!(
            play_stop_runtimes(&solo, Some(&edit)),
            [&destination, &client]
        );
        let third = json!({"role":"play-server","placeId":13,"gameId":7});
        let disconnected_source = [destination, client.clone(), third];
        assert_eq!(
            play_stop_runtimes(&disconnected_source, Some(&edit)),
            [&client]
        );
    }

    #[test]
    fn stopped_edit_status_with_previous_test_error_or_play_clients_does_not_hide_running_session()
    {
        let mut status = json!({ "ok": true, "running": false, "starting": false });
        let client = json!({
            "role": BRIDGE_ROLE_PLAY_CLIENT,
            "runtimeId": "client-1",
            "launchNonce": "play-1",
        });
        merge_play_clients_into_status(&mut status, vec![client]);
        assert_eq!(status["running"], true);
        assert_eq!(status["starting"], false);
        assert_eq!(status["launchNonce"], "play-1");
        assert_eq!(status["clients"].as_array().map(Vec::len), Some(1));

        assert!(status_reports_previous_test_in_progress(&json!({
            "lastError": "StudioTestService:ExecutePlayModeAsync() cannot run while a previous test is in progress",
        })));
    }

    #[test]
    fn the_server_tells_whether_a_test_its_edit_window_saw_end_goes_on() {
        let ended = json!({ "running": false, "endedLaunchNonce": "play-1" });
        for (nonce, pid, server_runs, goes_on) in [
            (json!("play-1"), 2, true, true),
            // The windows of the players close after the server.
            (json!("play-1"), 2, false, false),
            (json!("play-1"), 1, true, false),
            (json!("play-2"), 2, true, true),
            (Value::Null, 2, true, true),
        ] {
            let window = |role| json!({ "role": role, "launchNonce": nonce, "pid": pid });
            let windows = [BRIDGE_ROLE_PLAY_SERVER, BRIDGE_ROLE_PLAY_CLIENT].map(window);
            let runs = |window: &Value| server_runs || window["role"] == BRIDGE_ROLE_PLAY_CLIENT;
            let (running, closing) = running_windows(&ended, Some(1), windows.to_vec(), runs);
            let expected = if goes_on { [2, 0] } else { [0, 2] };
            assert_eq!([running.len(), closing.len()], expected, "{nonce} {pid}");
        }
    }

    /// Answers every plugin call of a fixture DataModel. Shutting the
    /// returned stream down closes that DataModel.
    pub(super) fn data_model(
        bridge: &BridgeServer,
        info: BridgeInfoPayload,
        answer: impl Fn(&Value) -> Value + Send + 'static,
    ) -> TcpStream {
        answering(std::process::id(), bridge, info, move |_, params| {
            answer(params)
        })
    }

    /// A `data_model` in the Studio `pid` that answers by method and params.
    pub(super) fn answering(
        pid: u32,
        bridge: &BridgeServer,
        info: BridgeInfoPayload,
        answer: impl Fn(&str, &Value) -> Value + Send + 'static,
    ) -> TcpStream {
        use tungstenite::{Message, WebSocket, protocol::Role};
        let stream = connect_from(pid, bridge, 0, info);
        let window = stream.try_clone().unwrap();
        thread::spawn(move || {
            let mut peer = WebSocket::from_raw_socket(stream, Role::Client, None);
            while let Ok(message) = peer.read() {
                let Message::Text(text) = message else {
                    continue;
                };
                let request: Value = serde_json::from_str(&text).unwrap();
                let method = request["method"].as_str().unwrap_or_default();
                let reply = json!({
                    "id": request["id"],
                    "ok": true,
                    "result": answer(method, &request["params"]),
                });
                if peer.send(Message::Text(reply.to_string().into())).is_err() {
                    break;
                }
            }
        });
        window
    }

    const CLOSE_CALLBACKS: Duration = Duration::from_millis(200);

    /// A solo session whose game needs `CLOSE_CALLBACKS` to close, and the
    /// windows that were asked to stop it, in order. An already ending one
    /// ended when its Edit window is first asked about it.
    fn solo_session(already_ending: bool) -> (BridgeServer, Arc<Mutex<Vec<&'static str>>>) {
        let bridge = fixture();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let ended = Arc::new(Mutex::new(None::<Instant>));
        let (server_asked, server_ended) = (Arc::clone(&asked), Arc::clone(&ended));
        let server = data_model(
            &bridge,
            play_info("server", "edit", BRIDGE_ROLE_PLAY_SERVER, "", 20),
            move |params| {
                if params["stop"] == true {
                    server_asked.lock().unwrap().push("server");
                    server_ended
                        .lock()
                        .unwrap()
                        .get_or_insert_with(Instant::now);
                }
                json!({ "ok": true })
            },
        );
        let (edit_asked, edit_ended) = (Arc::clone(&asked), Arc::clone(&ended));
        data_model(&bridge, edit_info("edit", 20), move |params| {
            if params["stop"] == true {
                edit_asked.lock().unwrap().push("edit");
            }
            let mut ended = edit_ended.lock().unwrap();
            if already_ending {
                ended.get_or_insert_with(Instant::now);
            }
            json!({
                "ok": true,
                "running": ended.is_none(),
                "starting": false,
                "executing": ended.is_none_or(|at| at.elapsed() < CLOSE_CALLBACKS),
            })
        });
        thread::spawn(move || {
            loop {
                let ended = *ended.lock().unwrap();
                if ended.is_some_and(|at| at.elapsed() >= CLOSE_CALLBACKS) {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
            let _ = server.shutdown(std::net::Shutdown::Both);
        });
        (bridge, asked)
    }

    #[test]
    fn an_agent_ends_only_a_play_that_renium_started() {
        for (launch, ends, ended) in [
            (Some("play-1"), Ends::Renium, true),
            (None, Ends::Renium, false),
            (None, Ends::Any, true),
        ] {
            let bridge = fixture();
            let runs = Arc::new(AtomicBool::new(true));
            let running = Arc::clone(&runs);
            data_model(&bridge, edit_info("edit", 20), move |params| {
                if params["stop"] == true {
                    running.store(false, Ordering::Relaxed);
                }
                json!({
                    "ok": true,
                    "running": running.load(Ordering::Relaxed),
                    "mode": "play",
                    "launchNonce": launch,
                })
            });
            let result = stop_play_session(&bridge, "edit", ends, &thread::sleep);
            assert_eq!(runs.load(Ordering::Relaxed), !ended, "{launch:?}");
            match result {
                Ok(result) => assert_eq!(result["action"], "stop"),
                Err(error) => assert_eq!(error.to_string(), USERS_PLAY),
            }
        }
        let note = |status| already_running_result(status, "users-play")["startNote"].take();
        let note = |status| note(status).as_str().unwrap().to_string();
        assert!(!note(json!({ "running": true })).contains("play -r"));
        assert!(note(json!({ "launchNonce": "play-1" })).contains("play -r"));
    }

    #[test]
    fn a_stop_ends_the_test_once_and_returns_when_its_close_callbacks_have() {
        let (bridge, asked) = solo_session(false);
        let began = Instant::now();
        let result = stop_play_session(&bridge, "edit", Ends::Any, &thread::sleep).unwrap();
        assert!(began.elapsed() >= CLOSE_CALLBACKS);
        assert_eq!(result["action"], "stop");
        assert!(studio_play_clients(&bridge, "edit").is_empty());
        assert_eq!(*asked.lock().unwrap(), ["server", "edit"]);
    }

    #[test]
    fn the_windows_of_a_test_that_was_stopped_are_closed_by_renium() {
        if !crate::tests::support::runs_in_its_own_process(
            "studio::automation::play_state_tests::the_windows_of_a_test_that_was_stopped_are_closed_by_renium",
        ) {
            return;
        }
        let bridge = Arc::new(solo_session(false).0);
        runs_in(&bridge, 0, "edit", std::process::id());
        shortage::watch(Arc::clone(&bridge));
        let told_of_end = |stop: &dyn Fn()| {
            let mut window = crate::tests::support::sleeper();
            shortage::connects(window.id());
            runs_in(&bridge, 0, "server", window.id());
            stop();
            window.kill().unwrap();
            window.wait().unwrap();
            shortage::before_end(window.id())
        };
        // It can tell of one once it has looked at the memory.
        let deadline = Instant::now() + Duration::from_secs(20);
        while told_of_end(&|| ()).is_none() {
            assert!(Instant::now() < deadline, "one that nobody stopped");
            thread::sleep(Duration::from_millis(50));
        }
        let told = told_of_end(&|| {
            stop_play_session(&bridge, "edit", Ends::Any, &thread::sleep).unwrap();
        });
        assert_eq!(told, None);
    }

    /// Only a player whose line was made slow needs the server for that.
    #[test]
    fn a_delay_for_a_player_at_full_speed_does_not_ask_for_its_server() {
        // The values of Studio's own settings are held meanwhile.
        if !crate::tests::support::runs_for_a_new_user(
            "studio::automation::play_state_tests::a_delay_for_a_player_at_full_speed_does_not_ask_for_its_server",
        ) {
            return;
        }
        let bridge = fixture();
        let info = play_info("player", "edit", BRIDGE_ROLE_PLAY_CLIENT, "Player1", 20);
        data_model(
            &bridge,
            info,
            |asked| json!({ "ok": true, "settings": asked["values"] }),
        );
        // An earlier Renium may have changed this one, as it is no newer.
        runs_in(&bridge, 0, "player", std::process::id());
        let set = |values: Value| {
            let asked = json!({ "action": "set", "player": "Player1", "values": values });
            network::result(&asked, &bridge, 1.0)
        };
        let told = set(json!({ "inDelay": 50.0, "slower": 1.0 })).unwrap();
        assert_eq!(told["settings"]["inDelay"], 50.0);
        let limited = set(json!({ "inRate": 64.0 })).unwrap_err().to_string();
        assert!(limited.contains("server of this player"), "{limited}");
    }

    #[test]
    fn a_stop_ends_when_studio_crashes() {
        let mut studio = crate::tests::support::sleeper();
        let bridge = fixture();
        let running = |_: &Value| json!({ "ok": true, "running": true, "mode": "play" });
        let window = data_model(&bridge, edit_info("edit", 20), running);
        runs_in(&bridge, 0, "edit", studio.id());
        let began = Instant::now();
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(200));
                studio.kill().unwrap();
                studio.wait().unwrap();
                window.shutdown(std::net::Shutdown::Both).unwrap();
            });
            assert!(stop_play_session(&bridge, "edit", Ends::Any, &thread::sleep).is_err());
        });
        assert!(began.elapsed() < STOP_TIMEOUT / 4);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_test_without_a_plugin_to_ask_is_ended_by_studio_itself() {
        use std::io::{BufRead, BufReader, Write};

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let file = std::env::temp_dir().join(format!("renium-stop-{}", std::process::id()));
        let ready = json!({ "port": port, "token": "secret", "pid": 1 });
        fs::write(&file, ready.to_string()).unwrap();
        let mut studio = std::process::Command::new("sleep")
            .arg("60")
            .env(crate::studio::headless::SESSION_VARIABLE, &file)
            .spawn()
            .unwrap();
        let runs = Arc::new(AtomicBool::new(true));
        let bridge = fixture();
        let running = Arc::clone(&runs);
        data_model(
            &bridge,
            edit_info("edit", 20),
            move |_| json!({ "ok": true, "running": running.load(Ordering::Relaxed), "mode": "play" }),
        );
        runs_in(&bridge, 0, "edit", studio.id());
        thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let request = BufReader::new(&stream).lines().nth(1).unwrap().unwrap();
                if request.contains(r#""method":"stop""#) {
                    runs.store(false, Ordering::Relaxed);
                }
                writeln!(stream, r#"{{"result":{{"play":"Stopped"}}}}"#).unwrap();
            }
        });
        let result = stop_play_session(&bridge, "edit", Ends::Any, &thread::sleep);
        studio.kill().unwrap();
        studio.wait().unwrap();
        fs::remove_file(&file).unwrap();
        assert_eq!(result.unwrap()["action"], "stop");
    }

    #[test]
    fn a_stop_restores_only_a_device_the_edit_window_itself_showed() {
        let stopped = |mode: &'static str| {
            let bridge = fixture();
            let restores = Arc::new(AtomicUsize::new(0));
            let (counted, running) = (Arc::clone(&restores), AtomicUsize::new(1));
            data_model(&bridge, edit_info("edit", 20), move |params| {
                if params["action"] == "restore" {
                    counted.fetch_add(1, Ordering::Relaxed);
                }
                if params["stop"] == true {
                    running.store(0, Ordering::Relaxed);
                }
                json!({
                    "ok": true,
                    "running": running.load(Ordering::Relaxed) == 1,
                    "starting": false,
                    "mode": mode,
                    "sessionDevice": { "action": "set", "device": "iphone_7" },
                })
            });
            let result = stop_play_session(&bridge, "edit", Ends::Any, &thread::sleep).unwrap();
            assert_eq!(result["sessionDevice"]["device"], "iphone_7");
            (result["device"].clone(), restores.load(Ordering::Relaxed))
        };
        assert_eq!(stopped("play"), (json!("restored"), 1));
        assert_eq!(stopped("multi"), (Value::Null, 0));
    }

    #[test]
    fn a_recording_makes_way_once_the_command_that_stops_it_has_ended() {
        let bridge = fixture();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let told = Arc::clone(&asked);
        data_model(&bridge, edit_info("edit", 20), move |params| {
            let action = params["action"].as_str().unwrap_or_default();
            told.lock().unwrap().push(action.to_string());
            json!({ "ok": true, "runtimeId": "edit" })
        });
        let ended = json!(0);
        for (stopped_by, expected) in [
            (ended, &["start"][..]),
            (json!(std::process::id()), &["stop", "start"]),
            (Value::Null, &["start"]),
        ] {
            let start = json!({ "action": "start", "stoppedBy": stopped_by });
            monitor::result(&start, &bridge, 1.0, Some("edit")).unwrap();
            assert_eq!(std::mem::take(&mut *asked.lock().unwrap()), expected);
        }
    }

    #[test]
    fn a_test_that_is_already_ending_is_only_waited_for() {
        let (bridge, asked) = solo_session(true);
        let running = wait_for_studio_play_ready(&bridge, "edit", &thread::sleep).unwrap();
        assert!(running.is_none(), "an ending test is not a running one");
        assert!(studio_play_clients(&bridge, "edit").is_empty());
        assert!(asked.lock().unwrap().is_empty());

        let (bridge, asked) = solo_session(true);
        let result = stop_play_session(&bridge, "edit", Ends::Any, &thread::sleep).unwrap();
        assert_eq!(result["action"], "stop");
        assert_eq!(result.get("sessionDevice"), None, "it had none of its own");
        assert!(studio_play_clients(&bridge, "edit").is_empty());
        assert!(asked.lock().unwrap().is_empty());
    }

    #[test]
    fn players_whose_server_crashed_are_closed_instead_of_waited_for() {
        let start = |bridge: &BridgeServer| {
            let running = wait_for_studio_play_ready(bridge, "edit", &thread::sleep).unwrap();
            assert!(running.is_none(), "{running:?}");
        };
        let stop = |bridge: &BridgeServer| {
            stop_play_session(bridge, "edit", Ends::Any, &thread::sleep).unwrap();
        };
        for through in [&start as &dyn Fn(&BridgeServer), &stop] {
            let bridge = fixture();
            let ended = |_: &Value| json!({ "ok": true, "running": false });
            data_model(&bridge, edit_info("edit", 20), ended);
            let (program, words) = if cfg!(windows) {
                ("ping", ["-n", "60", "127.0.0.1"].as_slice())
            } else {
                ("sleep", ["60"].as_slice())
            };
            let mut process = crate::system::tools::hidden_command(program)
                .args(words)
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let info = play_info("player", "edit", BRIDGE_ROLE_PLAY_CLIENT, "", 20);
            let window = data_model(&bridge, info, ended);
            runs_in(&bridge, 0, "player", process.id());
            thread::spawn(move || {
                let _ = process.wait();
                let _ = window.shutdown(std::net::Shutdown::Both);
            });
            let began = Instant::now();
            through(&bridge);
            assert!(began.elapsed() < Duration::from_secs(20));
        }
    }

    #[test]
    fn a_start_waits_for_a_test_whose_edit_window_does_not_know_yet_that_it_ends() {
        let bridge = fixture();
        let looks = AtomicUsize::new(0);
        data_model(
            &bridge,
            edit_info("edit", 20),
            move |_| json!({ "ok": true, "running": looks.fetch_add(1, Ordering::Relaxed) < 3 }),
        );
        let looks = AtomicUsize::new(0);
        let server = data_model(
            &bridge,
            play_info("server", "edit", BRIDGE_ROLE_PLAY_SERVER, "", 20),
            move |_| json!({ "ok": true, "running": looks.fetch_add(1, Ordering::Relaxed) < 2 }),
        );
        let wait = |pause| {
            let _ = server.shutdown(std::net::Shutdown::Both);
            thread::sleep(pause);
        };
        let running = wait_for_studio_play_ready(&bridge, "edit", &wait).unwrap();
        assert!(running.is_none(), "{running:?}");

        let bridge = fixture();
        data_model(
            &bridge,
            edit_info("edit", 20),
            |_| json!({ "ok": true, "running": true }),
        );
        data_model(
            &bridge,
            play_info("server", "edit", BRIDGE_ROLE_PLAY_SERVER, "", 20),
            |_| json!({ "ok": true, "running": true, "mode": "run" }),
        );
        let running = wait_for_studio_play_ready(&bridge, "edit", &thread::sleep).unwrap();
        assert_eq!(running.unwrap()["mode"], "run", "no player joins it");
    }

    #[test]
    fn a_start_waits_for_a_busy_studio_and_a_poll_says_what_to_do() {
        let bridge = fixture();
        data_model(&bridge, edit_info("edit", 20), |_| {
            thread::sleep(Duration::from_millis(2_200));
            json!({ "ok": true, "running": false, "starting": false })
        });
        let running = wait_for_studio_play_ready(&bridge, "edit", &thread::sleep).unwrap();
        assert!(running.is_none());
        let polled = studio_play_status_for_runtime(&bridge, "edit", PLAY_POLL_LIMIT);
        let error = polled.unwrap_err().to_string();
        assert!(
            error.contains("has not answered for 1 s. It is busy")
                && error.contains("`rbx status`"),
            "{error}"
        );
    }

    #[test]
    fn a_start_is_ready_once_the_server_runs_and_lists_the_player() {
        let bridge = fixture();
        data_model(&bridge, edit_info("edit", 20), |_| json!({ "ok": true }));
        let looks = AtomicUsize::new(0);
        let kicked = Arc::new(AtomicBool::new(false));
        let kick = Arc::clone(&kicked);
        data_model(
            &bridge,
            play_info("server", "edit", BRIDGE_ROLE_PLAY_SERVER, "", 20),
            move |_| {
                let look = looks.fetch_add(1, Ordering::Relaxed);
                let kicked = kick.load(Ordering::Relaxed);
                let players = if look > 1 && !kicked {
                    vec!["Player1"]
                } else {
                    Vec::new()
                };
                let left = if kicked { vec!["Player1"] } else { Vec::new() };
                json!({
                    "ok": true, "action": "players", "running": look > 0, "players": players,
                    "left": left, "spawns": false,
                })
            },
        );
        let falling = Arc::new(AtomicUsize::new(3));
        let polls = Arc::clone(&falling);
        data_model(
            &bridge,
            play_info("client", "edit", BRIDGE_ROLE_PLAY_CLIENT, "Player1", 20),
            move |params| {
                assert_ne!(params["spawns"], true, "the server tells that");
                let left = polls.load(Ordering::Relaxed);
                polls.store(left.saturating_sub(1), Ordering::Relaxed);
                json!({ "ok": true, "waiting": (left > 0).then_some("is in the air") })
            },
        );
        let ready = |mode: &str, no_ready: bool| {
            let mut result = json!({ "mode": mode });
            let args = ["play", "-s", "--no-ready"];
            let args = &args[..if no_ready { 3 } else { 2 }];
            let args = <StartStopPlayArgs as clap::Parser>::try_parse_from(args).unwrap();
            attach_play_readiness(
                &bridge,
                "edit",
                PlayLaunchPlan::Play,
                &args,
                &thread::sleep,
                &mut result,
            );
            if let Some(error) = result["readyError"].as_str() {
                return (json!(true), json!(error));
            }
            (
                result["serverReady"].clone(),
                result["playersReady"].clone(),
            )
        };
        assert_eq!(ready("play", true), (json!(true), Value::Null));
        assert_eq!(
            falling.load(Ordering::Relaxed),
            3,
            "--no-ready asks no player"
        );
        assert_eq!(ready("play", false), (json!(true), json!(true)));
        assert_eq!(
            falling.load(Ordering::Relaxed),
            0,
            "a start waits for the landing"
        );
        assert_eq!(ready("run", false), (json!(true), Value::Null));
        kicked.store(true, Ordering::Relaxed);
        assert_eq!(
            ready("play", false).1,
            "Player1 joined and left again; the console says why (a kick)"
        );
    }

    #[test]
    fn a_start_waits_for_a_character_that_roblox_loads_slowly() {
        let start = |known: usize, comes: usize| {
            let bridge = fixture();
            data_model(&bridge, edit_info("edit", 20), |_| json!({ "ok": true }));
            let looks = Arc::new(AtomicUsize::new(0));
            let seen = Arc::clone(&looks);
            data_model(
                &bridge,
                play_info("server", "edit", BRIDGE_ROLE_PLAY_SERVER, "", 20),
                move |_| {
                    let comes = if seen.load(Ordering::Relaxed) < known {
                        vec!["Player1"]
                    } else {
                        Vec::new()
                    };
                    json!({
                        "ok": true, "action": "players", "running": true, "players": ["Player1"],
                        "spawns": true, "comes": comes,
                    })
                },
            );
            let seen = Arc::clone(&looks);
            data_model(
                &bridge,
                play_info("client", "edit", BRIDGE_ROLE_PLAY_CLIENT, "Player1", 20),
                move |_| json!({ "ok": true, "isLate": seen.fetch_add(1, Ordering::Relaxed) < comes }),
            );
            let args = <StartStopPlayArgs as clap::Parser>::try_parse_from(["play", "-s"]).unwrap();
            let mut result = json!({ "mode": "play" });
            let plan = PlayLaunchPlan::Play;
            attach_play_readiness(&bridge, "edit", plan, &args, &thread::sleep, &mut result);
            assert_eq!(result["notReady"], Value::Null);
            looks.load(Ordering::Relaxed)
        };
        assert_eq!(start(9, 4), 5, "it comes at last");
        assert_eq!(start(0, 4), 1, "the game took it away");
    }

    #[test]
    fn a_test_that_ended_by_itself_is_told_with_its_value_and_not_waited_for() {
        let told = |last: Value| {
            let bridge = fixture();
            for window in ["ends-itself", "a-person-s"] {
                let last = last.clone();
                data_model(
                    &bridge,
                    edit_info(window, 20),
                    move |_| json!({ "ok": true, "running": false, "lastResult": last }),
                );
            }
            let saves = Saves {
                mode: SavesMode::Real,
                block_http: false,
            };
            let plan = PlayLaunchPlan::Play;
            sessions::began(
                Instant::now(),
                0,
                "ends-itself",
                plan,
                saves,
                Every::default(),
            );
            let args = <StartStopPlayArgs as clap::Parser>::try_parse_from(["play", "-s"]).unwrap();
            for window in ["ends-itself", "a-person-s"] {
                let mut result = json!({ "mode": "play" });
                let wait = |_| panic!("it waited");
                attach_play_readiness(&bridge, window, plan, &args, &wait, &mut result);
                assert!(sessions::over(&bridge, window).is_some());
            }
            let window = "runs-again";
            data_model(
                &bridge,
                edit_info(window, 20),
                |_| json!({ "ok": true, "running": true, "starting": true }),
            );
            sessions::began(Instant::now(), 0, window, plan, saves, Every::default());
            sessions::ended(window, false);
            assert!(sessions::over(&bridge, window).is_none());
            let window = "stopped-meanwhile";
            data_model(&bridge, edit_info(window, 20), move |_| {
                sessions::ended(window, false);
                json!({ "ok": true, "running": false, "lastResult": true })
            });
            sessions::began(Instant::now(), 0, window, plan, saves, Every::default());
            let stopped = sessions::how_it_ended(&bridge, window).unwrap();
            let at_once = sessions::at_once;
            assert_eq!(at_once(&stopped), "Play was stopped 0 s ago by `rbx `");
            let window = "ends-itself";
            let stopping = sessions::stopping(window, false);
            let stopped = sessions::over(&bridge, window).unwrap();
            assert_eq!(at_once(&stopped), "Play was stopped 0 s ago by `rbx `");
            drop(stopping);
            let ended = sessions::over(&bridge, window).unwrap();
            let _bound = crate::studio::bridge::bind_request_edit_runtime(window);
            assert_eq!(
                at_once(&bridge.no_client(&[], Some("1"))),
                at_once(&format!("{ended}. `rbx play -s` starts one"))
            );
            ended.split_once(" by `rbx ` ").unwrap().1.to_string()
        };
        assert_eq!(
            told(json!(3)),
            "ended by itself: `EndTest` was called with 3"
        );
        assert_eq!(
            told(json!({ "_type": "Nil" })),
            "was ended in Studio, not by `EndTest`"
        );
    }

    #[test]
    fn a_start_studio_returned_from_is_requested_again_and_an_ended_one_is_not() {
        let launch = TestLaunch {
            nonce: "launch".into(),
            edit_runtime_id: "edit".into(),
            every: Every::default(),
            first: true,
            lent: false,
        };
        let outcome = |status: Value, begun| {
            launch_status_outcome(&status, &launch, PlayLaunchPlan::Play, begun, false)
        };
        assert!(matches!(
            outcome(json!({ "ok": true, "launchNonce": "launch" }), false),
            Ok(None)
        ));
        assert!(matches!(
            outcome(json!({ "ok": true, "executing": false }), false),
            Ok(Some(LaunchOutcome::Ignored(_)))
        ));
        assert!(matches!(
            outcome(json!({ "ok": true, "executing": true }), true),
            Ok(None)
        ));
        assert!(outcome(json!({ "ok": true, "executing": false }), true).is_err());
        let ended = outcome(json!({ "ok": true, "lastResult": "3 passed" }), false);
        assert_eq!(
            ended.err().unwrap().to_string(),
            "The play session ended by itself while it was starting: `EndTest` was called with \"3 passed\""
        );
        for (nonce, goes_on) in [("launch", true), ("an earlier one", false)] {
            let ended = json!({ "ok": true, "endedLaunchNonce": nonce });
            let plan = PlayLaunchPlan::Multi(2);
            let outcome = launch_status_outcome(&ended, &launch, plan, true, true);
            assert_eq!(matches!(outcome, Ok(None)), goes_on, "{nonce}");
        }
    }

    #[test]
    fn a_start_out_of_time_tells_how_far_studio_came_and_how_to_go_on() {
        for (status, came) in [
            (json!({ "error": "no place" }), "Edit controller: no place"),
            (
                json!({ "engineStarted": true }),
                "Studio started the engine but",
            ),
            (json!({}), "Studio did not finish launching Play"),
        ] {
            let plan = PlayLaunchPlan::Multi(2);
            let told = start_timeout_error(plan, (true, 1), &status).to_string();
            assert!(told.contains(came), "{told}");
            assert!(told.contains("clients connected: 1/2"), "{told}");
            assert!(told.contains("`rbx play -x`"), "{told}");
        }
    }

    #[test]
    fn a_failed_start_is_told_of_instead_of_the_stop_before_it() {
        let window = "fails";
        let bridge = fixture();
        let looks = AtomicUsize::new(0);
        data_model(&bridge, edit_info(window, 20), move |request| {
            let starts = usize::from(request["start"] == true);
            let seen = looks.load(Ordering::Relaxed);
            looks.store(if seen == 0 { starts } else { seen + 1 }, Ordering::Relaxed);
            let goes_on = starts == 1 || seen == 1;
            json!({ "ok": true, "launchNonce": goes_on.then_some("late"), "engineStarted": goes_on, "running": false })
        });
        let saves = Saves {
            mode: SavesMode::Real,
            block_http: false,
        };
        sessions::began(
            Instant::now(),
            0,
            window,
            PlayLaunchPlan::Run,
            saves,
            Every::default(),
        );
        sessions::ended(window, false);
        let launch = TestLaunch {
            nonce: "late".into(),
            edit_runtime_id: window.into(),
            every: Every::default(),
            first: true,
            lent: false,
        };
        let error = start_fixture_launch(&bridge, &launch, &thread::sleep).unwrap_err();
        assert!(
            error.to_string().contains("ended while it was starting"),
            "{error}"
        );
        let told = sessions::how_it_ended(&bridge, window).unwrap();
        assert!(told.ends_with("never got ready"), "{told}");
    }

    #[test]
    fn players_get_longer_where_the_server_needed_long() {
        let started = Instant::now();
        for (server, gives_up) in [(10, 90), (40, 160), (90, 240)] {
            let after = |seconds| started + Duration::from_secs(seconds);
            assert_eq!(
                multiplayer_start_deadline(started, after(server)),
                after(gives_up)
            );
        }
    }

    #[test]
    fn a_window_of_the_last_test_ends_only_once_it_may_go_on() {
        use std::io::Write;
        let shell = if cfg!(windows) { "cmd" } else { "/bin/sh" };
        let mut window = crate::system::tools::hidden_command(shell)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let still = StandingStill::new(vec![window.id()]);
        writeln!(window.stdin.take().unwrap(), "exit").unwrap();
        thread::sleep(Duration::from_millis(500));
        assert!(window.try_wait().unwrap().is_none());
        drop(still);
        assert!(window.wait().unwrap().success());
    }

    #[test]
    fn a_start_waits_for_a_window_that_ends_already() {
        let (stands, ends) = (0x7fff_fff0, 0x7fff_fff4);
        let looks = std::cell::Cell::new(0);
        let remains = |pid| {
            looks.set(looks.get() + 1);
            pid == ends && looks.get() < 4
        };
        let still = StandingStill::by(vec![stands, ends], |pid| pid == stands, remains);
        assert_eq!((&still.0, looks.get()), (&vec![stands], 4));

        let shell = if cfg!(windows) { "cmd" } else { "/bin/sh" };
        let mut window = crate::system::tools::hidden_command(shell)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        while crate::daemon::is_process_alive(window.id()) {
            thread::sleep(PLAY_POLL);
        }
        assert!(!crate::studio::input::hold_studio_process(
            window.id(),
            true
        ));
        window.wait().unwrap();
    }

    #[test]
    fn a_start_leaves_the_windows_of_an_ended_test_alone_while_they_go() {
        let (going, gone, new) = (std::process::id(), 0x7fff_fff0, 0x7fff_fff4);
        // An ordinary Play runs in the Edit window, which nobody may hold.
        note_ended_windows(going, [going], |_| false);
        assert!(ended_servers(going).is_empty());
        note_ended_windows(1, [going, gone], |_| false);
        assert_eq!(without_ended(vec![going, gone, new]), [gone, new]);
    }

    #[test]
    fn a_start_does_not_wait_for_the_players_of_the_last_test() {
        let (edit, here) = (0x7fff_fff1, std::process::id());
        for (is_player, awaited) in [(true, &[][..]), (false, &[here])] {
            note_ended_windows(edit, [here], |_| is_player);
            assert_eq!(ended_servers(edit), awaited);
        }
    }

    #[test]
    fn a_window_that_crashed_ends_the_wait_for_a_test() {
        let process = |pid, parent| test_processes::StudioProcess {
            pid,
            parent,
            studio: true,
            test_role: None,
        };
        let windows = [(11, BRIDGE_ROLE_PLAY_SERVER), (12, BRIDGE_ROLE_PLAY_CLIENT)];
        let another = (13, BRIDGE_ROLE_PLAY_CLIENT);
        let (no_time, a_while) = (Duration::ZERO, Duration::from_secs(60));
        for (windows, patience, running, told) in [
            (&windows[..], no_time, &[10, 11, 12][..], None),
            (&windows, no_time, &[10, 11], Some("a player (pid 12)")),
            (&windows, a_while, &[10, 11], None),
            (
                &windows,
                no_time,
                &[10, 12],
                Some("the test server (pid 11)"),
            ),
            (
                &windows,
                a_while,
                &[10, 12],
                Some("the test server (pid 11)"),
            ),
            (&windows, no_time, &[10], None),
            (&windows, no_time, &[], None),
            // Studio ended a player and started another one in its place.
            (
                &[windows[0], windows[1], another],
                no_time,
                &[10, 11, 13],
                None,
            ),
        ] {
            let mut windows = TestWindows {
                roles: windows.iter().copied().collect(),
                players: 1,
                gone: None,
            };
            let table = running.iter().map(|pid| process(*pid, 10));
            let error = windows
                .check(&table.collect::<Vec<_>>(), 10, patience)
                .err();
            let error = error.map(|error| error.to_string());
            assert_eq!(
                error.as_ref().map(|error| error.contains(told.unwrap())),
                told.map(|_| true),
                "{running:?}: {error:?}"
            );
        }
    }

    #[test]
    fn a_refusal_tells_that_the_look_before_it_missed() {
        let said = |view: Value| {
            let failure = VirtualInputFailure {
                message: "Workspace.Shop is not on screen".into(),
                step: Some(2),
            };
            let before = json!({ "looks": [{ "step": 1, "view": view }] });
            after_missed_look(failure, Some(&before)).message
        };
        assert_eq!(
            said(json!("on Workspace.Shop")),
            "Workspace.Shop is not on screen"
        );
        assert_eq!(said(Value::Null), "Workspace.Shop is not on screen");
        assert_eq!(
            said(json!(
                "its middle is on Workspace.Wall, not on Workspace.Shop"
            )),
            "Workspace.Shop is not on screen. The look before it: its middle is on Workspace.Wall, not on Workspace.Shop"
        );
    }

    #[test]
    fn a_window_that_writes_or_works_does_not_stand_still() {
        let mut idle = Idle::default();
        let mut looks = |count, grows: u64, works: u64| {
            (0..count).any(|_| {
                let worked = idle.worked + Duration::from_millis(works);
                idle.look(idle.length + grows, worked)
            })
        };
        assert!(!looks(100, 1, 0), "it writes");
        assert!(!looks(100, 0, 200), "it works");
        assert!(!looks(LOOKS_AT_STANDSTILL - 1, 0, 20));
        assert!(!looks(1, 1, 0), "it goes on");
        assert!(!looks(LOOKS_AT_STANDSTILL - 1, 0, 20));
        assert!(looks(1, 0, 20));
        let mut began_before = Idle::default();
        let stands =
            (0..=LOOKS_AT_STANDSTILL).any(|_| began_before.look(5, Duration::from_secs(3)));
        assert!(stands, "it did nothing since the first look");
        let own = std::process::id();
        let before = crate::daemon::worked(own).unwrap();
        let began = Instant::now();
        while began.elapsed() < Duration::from_millis(60) {
            std::hint::spin_loop();
        }
        let spent = crate::daemon::worked(own).unwrap() - before;
        assert!(spent > Duration::ZERO, "{spent:?}");
        assert!(crate::daemon::worked(0x7fff_fff0).is_none());
    }

    #[test]
    fn stale_bridge_failure_does_not_count_as_running() {
        assert!(!play_status_is_running(&json!({
            "ok": false,
            "error": "DataModel stopped",
        })));
        assert!(play_status_is_running(&json!({ "running": true })));
    }

    #[test]
    fn players_come_and_go_only_in_a_test_that_runs() {
        let bridge = crate::studio::bridge::routing_tests::fixture();
        let told = add_test_players_result(&bridge, 1, &|_| {}).unwrap_err();
        assert!(
            (told.to_string()).starts_with("No play test is running; start one"),
            "{told}"
        );
        let told = leave_test_result(&bridge, 1, 0.0).unwrap_err();
        assert!(
            (told.to_string()).starts_with("No play server is connected; --leave"),
            "{told}"
        );
    }

    #[test]
    fn what_is_left_of_a_test_is_closed_for_its_place_only() {
        use crate::studio::bridge::routing_tests::{connect, connect_from, fixture};
        let bridge = fixture();
        let mut left = [(); 3].map(|()| crate::tests::support::sleeper());
        let window = |runtime: &str, role: &str, place: &str| BridgeInfoPayload {
            runtime_id: runtime.into(),
            bridge_role: role.into(),
            place_name: place.into(),
            ..Default::default()
        };
        let server = |runtime, place| window(runtime, BRIDGE_ROLE_PLAY_SERVER, place);
        let table = [0, 1, 2].map(|at: usize| test_processes::StudioProcess {
            pid: left[at].id(),
            parent: 0,
            studio: true,
            test_role: Some(BRIDGE_ROLE_PLAY_SERVER),
        });
        let _windows = [
            connect_from(table[0].pid, &bridge, 0, server("shop", "Shop.rbxl")),
            connect_from(table[1].pid, &bridge, 0, server("park", "Park.rbxl")),
            connect(&bridge, 0, window("edit", BRIDGE_ROLE_EDIT, "Park.rbxl")),
        ];
        let closed = |pid: u32| json!({"ok": true, "action": "killOrphans", "closed": [pid]});

        let told = kill_orphans_of(&bridge, Some("/games/Shop.rbxl"), &table);
        assert_eq!(told, closed(table[0].pid));
        left[0].wait().unwrap();
        assert!(!bridge.is_connected("shop") && bridge.is_connected("park"));

        let told = close_same_place_orphans(&bridge, "edit", &table[1..]);
        assert_eq!(told, (vec![table[1].pid], vec![]));
        left[1].wait().unwrap();
        assert!(left[2].try_wait().unwrap().is_none());

        // One that never connected has no place to go by.
        let told = kill_orphans_of(&bridge, None, &table[2..]);
        assert_eq!(told, closed(table[2].pid));
        left[2].wait().unwrap();
    }

    #[test]
    fn orphans_match_a_place_path_by_its_file_name() {
        let orphan = json!({ "placeName": "Scenario.rbxl", "placeId": 0 });
        assert!(client_place_matches(
            &orphan,
            r"E:\runs\small-1\Scenario.rbxl"
        ));
        assert!(client_place_matches(
            &orphan,
            "E:/runs/small-1/scenario.RBXL"
        ));
        assert!(client_place_matches(&orphan, "Scenario.rbxl"));
        assert!(!client_place_matches(
            &orphan,
            r"E:\runs\small-1\Other.rbxl"
        ));
        let documented = json!({ "placeName": r"E:\runs\small-1\Scenario.rbxl", "placeId": 0 });
        assert!(client_place_matches(
            &documented,
            r"E:\runs\small-1\Scenario.rbxl"
        ));
        assert!(!client_place_matches(
            &documented,
            r"E:\runs\small-2\Scenario.rbxl"
        ));
        let published = json!({ "placeName": "Scenario", "placeId": 20, "gameId": 10 });
        assert!(client_place_matches(&published, "10:20"));
        assert!(!client_place_matches(
            &published,
            r"E:\runs\small-1\Scenario.rbxl"
        ));
    }
}

#[cfg(test)]
mod compact_result_tests {
    use super::*;

    #[test]
    fn a_push_that_was_not_applied_keeps_play_from_starting() {
        let held = json!({ "ok": false, "heldForReview": true, "review": [] });
        let refusal = play_push_refusal(&held).unwrap();
        assert_eq!(refusal["push"], held);
        assert_eq!(
            refusal["error"],
            "The push was not applied and waits for approval. Play did not start."
        );
        for push in [
            json!({ "ok": false, "skippedByReview": true }),
            json!({ "ok": true, "verified": false }),
        ] {
            assert_eq!(
                play_push_refusal(&push).unwrap()["error"],
                "Push incomplete. Play did not start."
            );
        }
        for push in [
            json!({ "ok": true, "verified": true }),
            json!({ "ok": true, "unchanged": true }),
        ] {
            assert_eq!(play_push_refusal(&push), None);
        }
    }

    #[test]
    fn a_restart_names_the_players_like_the_start_did() {
        use crate::app::output::{CaptureMode, capture_output};
        use clap::Parser as _;
        let clients = |words: &[&str], mode: &str| {
            let args = crate::cli::TestPlayArgs::try_parse_from(words).unwrap();
            let args = args.into_play_args();
            let result = json!({
                "ok": true, "action": "start", "mode": mode,
                "clients": [
                    {"role": "play-server"},
                    {"role": "play-client", "playerName": "Player1"},
                    {"role": "play-client", "playerName": "Player2"},
                ],
            });
            let (done, told, _) =
                capture_output(CaptureMode::Text, || print_play_result(result, &args, None));
            done.unwrap();
            told.unwrap()["clients"].clone()
        };
        let named = json!(["Player1", "Player2"]);
        assert_eq!(clients(&["test", "-p", "2"], "multi"), named);
        assert_eq!(clients(&["test", "-r"], "multi"), named);
        assert_eq!(clients(&["test"], "multi"), json!(2));
        assert_eq!(clients(&["test", "-r"], "play"), json!(2));
    }

    #[test]
    fn an_expression_is_returned_and_a_mistake_stays_as_it_is_written() {
        use clap::Parser as _;
        for (written, runs) in [
            ("1 + 1", "return 1 + 1"),
            ("game.Name", "return game.Name"),
            ("return 1", "return 1"),
            ("local x = 1", "local x = 1"),
            ("local x =", "local x ="),
            ("1 +", "1 +"),
        ] {
            let mut args = ExecuteLuauArgs::try_parse_from(["l", written]).unwrap();
            take_inline_luau(&mut args).unwrap();
            assert_eq!(args.code.as_deref(), Some(runs));
        }
    }

    #[test]
    fn a_play_start_answers_with_what_the_next_step_needs() {
        let started = |extra: Value, named_players: bool| {
            let mut result = json!({
                "ok": true, "action": "start", "mode": "play", "launchNonce": "play-1",
                "editRuntimeId": "edit-1", "editPid": 7,
                "serverReady": true, "playersReady": true, "readySeconds": 0.4,
                "waitedForStudioMs": 812, "retriedAfterMs": 1000,
                "startAttempts": 2, "retryReason": "busy", "restarted": false,
                "appliedPending": {"pendingChanges": 0, "settled": true},
                "clients": [{"role": "play-server"}, {"role": "play-client", "playerName": "Player1"}],
            });
            for (key, value) in extra.as_object().unwrap() {
                result[key] = value.clone();
            }
            compact_play_result(&mut result, named_players);
            result
        };
        assert_eq!(started(json!({}), false), json!({"clients": 1, "ok": true}));
        let run = json!({"mode": "run", "clients": [{"role": "play-server"}]});
        assert_eq!(
            started(run, false),
            json!({"clients": 0, "mode": "run", "ok": true})
        );
        assert_eq!(
            started(
                json!({
                    "shot": {
                        "ok": true, "action": "shot", "path": "a.png", "width": 1654, "height": 760,
                        "window": "Studio", "target": "studio", "deviceSimulation": true,
                        "clickAs": "X,Y@1654",
                    },
                }),
                false
            ),
            json!({
                "clients": 1, "ok": true,
                "shot": {
                    "path": "a.png", "clickAs": "X,Y@1654",
                },
            })
        );
        let multi = |players: u32| {
            let clients = (1..=players)
                .map(|n| json!({"role": "play-client", "playerName": format!("Player{n}")}))
                .collect::<Vec<_>>();
            started(
                json!({
                    "mode": "multi", "players": players, "note": multi_client_note(players),
                    "clients": clients,
                }),
                true,
            )
        };
        assert_eq!(
            multi(2),
            json!({"clients": ["Player1", "Player2"], "ok": true})
        );
        assert_eq!(
            multi(1),
            json!({"clients": ["Player1"], "note": multi_client_note(1), "ok": true})
        );
        assert_eq!(
            started(
                json!({
                    "ok": false, "playersReady": false, "error": "no player", "restarted": true,
                    "appliedPending": {"pendingChanges": 3, "settled": false},
                }),
                false
            ),
            json!({
                "clients": 1, "ok": false, "playersReady": false, "error": "no player",
                "restarted": true, "appliedPending": {"pendingChanges": 3, "settled": false},
            })
        );
    }

    #[test]
    fn captures_and_recorded_inputs_keep_what_the_next_click_needs() {
        let mut shot = json!({
            "ok": true, "action": "shot", "path": "a.png", "width": 2199, "height": 886,
            "window": "Studio", "target": "play-client", "deviceSimulation": false,
            "clickAs": "X,Y@2199",
        });
        compact_input_result(op::SHOT, &mut shot, None);
        assert_eq!(shot, json!({ "path": "a.png", "clickAs": "X,Y@2199" }));
        let mut studio = json!({
            "ok": true, "path": "a.png", "width": 2199, "height": 886, "target": "studio",
        });
        compact_input_result(op::SHOT, &mut studio, None);
        assert_eq!(
            studio,
            json!({ "path": "a.png", "width": 2199, "height": 886, "target": "studio" })
        );

        let mut keys = json!({
            "ok": true, "action": "input", "actions": 3, "inputMethod": "virtual",
            "verifiedClicks": 1, "unconfirmedClicks": 1, "keysObserved": { "W": true, "E": false },
        });
        compact_input_result(op::INPUT, &mut keys, None);
        assert_eq!(
            keys,
            json!({ "unconfirmedClicks": 1, "keysObserved": { "E": false } })
        );
        let mut pause = json!({ "ok": true, "actions": 1, "verifiedClicks": 0 });
        compact_input_result(op::INPUT, &mut pause, None);
        assert_eq!(pause, json!({ "ok": true }));

        for ok in [true, false] {
            let mut input = json!({
                "ok": ok, "actions": 1,
                "framesReview": {
                    "path": "a.mp4.review/selection.png", "video": "a.mp4", "actionMs": 210,
                    "frames": [{"frame": 12, "timestampMs": 210, "relativeMs": 0}],
                    "phasesMs": {"start": 4}, "inspect": {"pageArgs": ["rf"]},
                },
            });
            compact_input_result(op::INPUT, &mut input, None);
            let mut expected = json!({
                "framesReview": "a.mp4.review/selection.png", "video": "a.mp4", "actionMs": 210,
            });
            if !ok {
                expected["ok"] = json!(false);
                expected["actions"] = json!(1);
            }
            assert_eq!(input, expected);
        }
    }

    #[test]
    fn a_long_run_shows_its_first_and_last_lines() {
        let output = (1..=3000)
            .map(|line| json!({ "type": "print", "message": format!("row {line}") }))
            .chain([json!({ "type": "warn", "values": ["left", { "Coins": 3 }] })])
            .collect::<Vec<_>>();
        let body = luau_body(&json!({ "ok": true, "output": output, "results": ["done"] }));
        assert!(body.ends_with("[warn] left\t{\"Coins\":3}\ndone"), "{body}");
        let mut kept = String::new();
        let shown = shown_luau_text(&body, &["hint: x".to_string()], |all| {
            kept = all.to_string();
            Some("a.txt".to_string())
        });
        assert_eq!(kept, body);
        assert!(shown.chars().count() < LUAU_TEXT_LIMIT + 300);
        assert!(shown.starts_with("[print] row 1\n") && shown.ends_with("\ndone\nhint: x"));
        let lines = shown.lines().collect::<Vec<_>>();
        let cut = lines
            .iter()
            .position(|line| line.starts_with("... ("))
            .unwrap();
        let left = lines[cut]["... (".len()..].split(' ').next().unwrap();
        assert_eq!(lines.len() - 2 + left.parse::<usize>().unwrap(), 3002);
        assert!(lines.iter().all(|line| !line.is_empty()));
        assert_eq!(shown_luau_text("short", &[], |_| None), "short");
    }

    #[test]
    fn what_costs_a_caller_tokens_is_said_now_and_then() {
        let mut advice = TokenAdvice::default();
        let chunk = |name: &str, number: u32| {
            format!(
                "local door = workspace:FindFirstChild(\"{name}\")\nlocal near = {{}}\n\
                 for _, part in workspace:GetDescendants() do if part:IsA(\"BasePart\") and \
                 (part.Position - door.Position).Magnitude < {number} then table.insert(near, part.Name) end end\n\
                 return near, #near, door:GetFullName(), door.Position, door.Size, door.Transparency"
            )
        };
        let told = (1..=12)
            .map(|run| advice.resent(&chunk(&format!("Door{run}"), run)))
            .collect::<Vec<_>>();
        let said = told.iter().flatten().copied().collect::<Vec<_>>();
        assert_eq!(
            said,
            [3, 6, 12],
            "the third time, then each time it doubles"
        );
        assert!(
            (0..9).all(|_| advice.resent("return 1").is_none()),
            "a short one costs nothing"
        );
        let digits = json!({"results": ["1.23456789 2.34567891 3.45678912 4.56789123"]});
        let few = json!({"results": [1.234_567_89, "1.5 2.25"]});
        assert!(!advice.long_floats(&digits) && !advice.long_floats(&few));
        assert!(advice.long_floats(&digits), "the second run of its kind");
        assert!(resent_chunk_hint(3, true).contains("rbx lc -f FILE"));
    }

    #[test]
    fn a_file_holds_what_was_returned_in_one_form() {
        let long = "a line that is long enough to be printed on its own, as text ".repeat(3);
        let returned = json!({ "times": { "1": 0.25 }, "said": [long, long] });
        let result =
            json!({ "output": [{ "type": "print", "message": "hi" }], "results": [returned] });
        assert!(luau_body(&result).contains("said:\n"));
        let several = json!({ "results": [[{ "a": 1 }, { "a": 2 }], 5] });
        assert_eq!(luau_body(&several), "[{\"a\":1},{\"a\":2}]\n5");
        let (printed, text) = luau_file(&result);
        assert_eq!(printed, ["[print] hi"]);
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), returned);
        let written = |results: Value| luau_file(&json!({ "results": results })).1;
        assert_eq!(written(json!(["{\"a\": 1}\nnil"])), "{\"a\": 1}\nnil");
        assert_eq!(
            written(json!([[{ "a": 1 }, { "a": 2 }], null])),
            "[{\"a\":1},{\"a\":2}]\nnil"
        );
        assert_eq!(written(json!([])), "ok");
        assert_eq!(exact_values(Some(json!([[1]]))), json!([1]));
        assert_eq!(exact_values(Some(json!([1, 2]))), json!([1, 2]));
        let told = ["one", "one\ntwo"].map(|body| written_line(body, Path::new("out.txt")));
        assert_eq!(
            told,
            [
                "1 line (3 characters) written to out.txt",
                "2 lines (7 characters) written to out.txt"
            ]
        );
    }

    #[test]
    fn a_held_studio_warning_comes_without_its_measurements() {
        assert_eq!(
            luau_notes(&json!({
                "ok": true, "context": "server", "warning": "Chunk held Studio for 2.10s",
                "watchdog": {"longestSliceSeconds": 2.1, "autoYields": 0},
            })),
            [r#"note: {"warning":"Chunk held Studio for 2.10s"}"#]
        );
    }

    /// What the chunk returns when it runs with these `-a` values.
    fn run_with_arguments(code: &str, values: &[&str]) -> Value {
        use mlua::LuaSerdeExt;
        let values = values
            .iter()
            .map(|value| value.to_string())
            .collect::<Vec<_>>();
        let wrapped = luau_with_arguments(code, &values, None).unwrap();
        let lua = mlua::Lua::new();
        let returned: mlua::MultiValue = lua.load(wrapped).eval().unwrap();
        Value::Array(
            returned
                .into_iter()
                .map(|value| lua.from_value(value).unwrap())
                .collect(),
        )
    }

    #[test]
    fn equal_answers_of_runs_at_once_are_counted() {
        let answers = |code: &str| {
            let wrapped = luau_with_arguments(code, &["2".to_string()], Some(3)).unwrap();
            let lua = mlua::Lua::new();
            lua.load(
                "left, waiting = 2, {} task = {
                    spawn = function(run, ...)
                        local thread = coroutine.create(run)
                        coroutine.resume(thread, ...)
                        table.insert(waiting, 1, thread)
                    end,
                    wait = function() for _, thread in waiting do coroutine.resume(thread) end end,
                }
                function buy(price)
                    local had = left
                    coroutine.yield()
                    if had < price then error('too late', 0) end
                    left -= price
                    return true, left
                end",
            )
            .exec()
            .unwrap();
            let returned: mlua::MultiValue = lua.load(wrapped).eval().unwrap();
            let returned = returned.into_iter().map(|value| {
                use mlua::LuaSerdeExt;
                lua.from_value::<Value>(value).unwrap()
            });
            let mut result = json!({"results": returned.collect::<Vec<_>>()});
            count_answers(&mut result);
            result["results"].take()
        };
        assert_eq!(answers("buy(...)"), json!([]));
        assert_eq!(
            answers("return ... -- all"),
            json!([[{"answer": 2, "times": 3}]])
        );
        assert_eq!(
            answers("local ok, now = buy(...) return ok, now // 2"),
            json!([[
                {"answer": [true, -2], "times": 1},
                {"answer": [true, -1], "times": 1},
                {"answer": [true, 0], "times": 1},
            ]])
        );
        assert_eq!(
            answers("left -= 1 return buy(...)"),
            json!([[{"answer": "\u{1}error: too late", "times": 3}]])
        );
    }

    #[test]
    fn a_value_on_the_server_is_told_by_what_changed() {
        for (before, after, line) in [
            (json!(500), json!(400), "server: 500 -> 400"),
            (json!(500), json!(500), "server: 500 (unchanged)"),
            (
                json!({"Coins": 5, "Level": 2, "Items": ["Dog"]}),
                json!({"Coins": 4, "Level": 2, "Items": ["Dog", "Cat"]}),
                "server: Coins 5 -> 4, Items.2 nil -> Cat",
            ),
        ] {
            let watched = json!({"before": before, "after": after});
            assert_eq!(watched_value::line(&watched), line);
        }
    }

    #[test]
    fn arguments_reach_a_chunk_as_its_varargs() {
        assert_eq!(
            run_with_arguments(
                "local name, n, text, none, table, odd = ...\nreturn name, n * 2, text, none == nil, table.at[2], table.on, odd, select(\"#\", ...) -- done",
                &[
                    "Door",
                    "5",
                    "\"5\"",
                    "null",
                    "{\"at\":[1,2.5],\"on\":true}",
                    "say \"hi\"\\\n\t\u{7}"
                ]
            ),
            json!(["Door", 10, "5", true, 2.5, true, "say \"hi\"\\\n\t\u{7}", 6])
        );
        // A chunk that returns nothing, one that ends in a comment, and a
        // value that is not JSON and is taken as text.
        assert_eq!(run_with_arguments("local a = ...", &["1"]), json!([]));
        assert_eq!(
            run_with_arguments("return ... -- all", &["-7", "a b"]),
            json!([-7, "a b"])
        );
        assert_eq!(
            run_with_arguments("return ...", &["1e400", "nil", "Car 2"]),
            json!(["1e400", "nil", "Car 2"])
        );
        // An error keeps the line of the chunk as it was written.
        let wrapped = luau_with_arguments(
            "local a = ...\nerror(\"boom \" .. a)",
            &["x".to_string()],
            None,
        )
        .unwrap();
        let error = mlua::Lua::new()
            .load(wrapped)
            .set_name("Renium")
            .exec()
            .unwrap_err()
            .to_string();
        assert!(error.contains(":2: boom x"), "{error}");
        // Text that opens like a table or a string must be one.
        for broken in ["{y:2.5}", "{\"y\":2.5", "[1,", "\"open"] {
            let error = luau_with_arguments("return ...", &[broken.to_string()], None)
                .unwrap_err()
                .to_string();
            assert!(
                error.starts_with(&format!("-a {broken}: not valid JSON")),
                "{error}"
            );
        }
    }
}

#[cfg(test)]
mod wait_condition_tests {
    use super::*;

    #[test]
    fn a_timed_out_wait_offers_no_other_way_to_wait() {
        for (why, look) in [
            (
                Vec::new(),
                "read the state it depends on before waiting again, and",
            ),
            (vec!["Ready is nil".to_string()], "Ready is nil;"),
        ] {
            assert_eq!(
                wait_timed_out_result("Ready", 5., &Value::Null, 5., &why)["error"],
                format!(
                    "Timed out after 5s waiting for condition (last value: null); {look} \
                     raise -t only when the event is still on its way"
                )
            );
        }
    }

    /// One 10 s slice with a check each second of a fake clock: whether the
    /// condition held, its value, whether one error lasted, and the end time.
    fn probed(setup: &str, body: &str, strict: bool) -> (bool, String, Option<bool>, f64) {
        let lua = mlua::Lua::new();
        lua.load(format!(
            "now = 0 loaded = true server = false
            task = {{
                wait = function(seconds) now += seconds or 0.5 end,
                spawn = function(run)
                    local thread = coroutine.create(run)
                    coroutine.resume(thread)
                    return thread
                end,
                cancel = coroutine.close,
            }}
            os = {{ clock = function() return now end }}
            game = {{
                IsLoaded = function() return loaded end,
                GetService = function() return {{ IsServer = function() return server end }} end,
            }}
            {setup}"
        ))
        .exec()
        .unwrap();
        let code = wait_probe_code(body, None, None, 10., 1., strict);
        let (met, value, lasted) = lua.load(code).eval().unwrap();
        (met, value, lasted, lua.globals().get("now").unwrap())
    }

    #[test]
    fn a_slice_tells_one_lasting_error_from_everything_else() {
        let missing = "error('missing', 0)";
        let error = |lasted, end| (false, "missing".to_string(), Some(lasted), end);
        assert_eq!(probed("", missing, true), error(true, 0.));
        assert_eq!(probed("", missing, false), error(true, 10.));
        assert_eq!(probed("loaded = false", missing, false), error(false, 10.));
        let on_server = "loaded = false server = true";
        assert_eq!(probed(on_server, missing, false), error(true, 10.));
        assert_eq!(
            probed("", "if now > 3 then error('missing', 0) end", false),
            error(false, 10.)
        );
        for changing in ["return false", "error('missing ' .. now, 0)"] {
            assert_eq!(probed("", changing, false).2, Some(false), "{changing}");
        }
        assert_eq!(
            probed(
                "",
                "if now < 7 then error('missing', 0) end return true",
                false
            ),
            (true, "true".to_string(), None, 7.)
        );
        assert_eq!(
            probed("", "coroutine.yield() return true", false),
            (
                false,
                "the condition has not returned yet".to_string(),
                Some(false),
                14.
            )
        );
    }

    #[test]
    fn a_slice_ends_with_a_look_at_what_the_condition_compares() {
        let lua = mlua::Lua::new();
        lua.load(
            "now = 0 state = 'Idle'
            task = {
                wait = function(seconds) now += seconds or 0.5 end,
                spawn = function(run)
                    local thread = coroutine.create(run)
                    coroutine.resume(thread)
                    return thread
                end,
                cancel = coroutine.close,
            }
            os = { clock = function() return now end }
            game = { GetService = function() return { IsServer = function() return true end } end }",
        )
        .exec()
        .unwrap();
        for (body, value) in [
            ("return state == 'InRound'", Some("`state` is Idle")),
            ("coroutine.yield() return state == 'InRound'", None),
        ] {
            let parts = wait_parts::ConditionParts::read(body).unwrap();
            let look = parts.probe();
            let code = wait_probe_code(body, Some(&look), None, 1., 0.5, false);
            let results: mlua::Table = lua
                .load(format!("return table.pack((function() {code} end)())"))
                .eval()
                .unwrap();
            let count: usize = results.get("n").unwrap();
            let seen = (4..=count)
                .map(|at| match results.get::<mlua::Value>(at).unwrap() {
                    mlua::Value::Table(sides) => {
                        json!(
                            sides
                                .sequence_values()
                                .collect::<mlua::Result<Vec<String>>>()
                                .unwrap()
                        )
                    }
                    value => serde_json::to_value(value).unwrap(),
                })
                .collect::<Vec<_>>();
            let stopped = parts.stopped_at(&seen).unwrap_or_default();
            assert_eq!(stopped.values.as_deref(), value, "{body}");
        }
    }

    /// A Play session whose client and server answer as `play(client, request)`,
    /// in a place with four modules.
    fn play_session(play: impl Fn(bool, &Value) -> Value + Clone + Send + 'static) -> BridgeServer {
        use crate::studio::bridge::routing_tests::{edit_info, fixture, play_info};
        // Reasons for several missing children are asked for at once.
        let play = move |client: bool, request: &Value| {
            let Some(asked) = request["asked"].as_array() else {
                return play(client, request);
            };
            let one =
                |asked: &Value| play(client, &json!({ "parent": asked[0], "name": asked[1] }));
            json!({ "ok": true, "answers": asked.iter().map(one).collect::<Vec<_>>() })
        };
        let bridge = fixture();
        play_state_tests::data_model(&bridge, edit_info("edit", 20), |request| {
            let path = match request["name"].as_str() {
                Some("Round") => "ServerScriptService.Round",
                Some("Menu") => "StarterPlayer.StarterPlayerScripts.Menu",
                Some("Shared") => "ReplicatedStorage.Shared",
                Some("Wallet") => "ReplicatedStorage.Wallet",
                _ => return json!({ "ok": true, "paths": [], "names": ["Wallet", "Round"] }),
            };
            let anywhere = request["member"] != "getCions";
            json!({ "ok": true, "paths": [path], "spelled": anywhere, "anywhere": anywhere })
        });
        let server = play.clone();
        play_state_tests::data_model(
            &bridge,
            play_info("server", "edit", BRIDGE_ROLE_PLAY_SERVER, "", 20),
            move |request| server(false, request),
        );
        play_state_tests::data_model(
            &bridge,
            play_info("client", "edit", BRIDGE_ROLE_PLAY_CLIENT, "Ann", 20),
            move |request| play(true, request),
        );
        bridge
    }

    fn client_wait(bridge: &BridgeServer, condition: &str, options: &str) -> Value {
        use crate::studio::bridge::{bind_request_edit_runtime, bind_request_play_runtime};
        use clap::Parser;
        let _edit = bind_request_edit_runtime("edit");
        let _play = bind_request_play_runtime(BridgeTarget::Client, None, "client");
        let mut args = WaitUntilArgs::try_parse_from(
            ["wait", "-c", condition]
                .into_iter()
                .chain(options.split(' ').filter(|option| *option != "--chosen")),
        )
        .unwrap();
        args.client_chosen = options.ends_with("--chosen");
        wait_until_result(&args, bridge).unwrap()
    }

    #[test]
    fn a_client_goes_by_its_name_or_number_and_an_unknown_one_fails_at_once() {
        use crate::studio::bridge::routing_tests::play_info;
        let bridge = play_session(|_, _| json!({ "ok": true }));
        play_state_tests::data_model(
            &bridge,
            play_info("second", "edit", BRIDGE_ROLE_PLAY_CLIENT, "bob", 20),
            |_| json!({ "ok": true }),
        );
        for (player, runtime) in [
            (None, Some("client")),
            (Some("1"), Some("client")),
            (Some("p2"), Some("second")),
            (Some("Bob"), Some("second")),
            (Some("p3"), None),
            (Some("eve"), None),
        ] {
            let found = bridge.play_runtime_for_request(BridgeTarget::Client, player, "edit");
            assert_eq!(found.as_deref(), runtime, "{player:?}");
            let started = Instant::now();
            let ready = wait_for_player_bridge(&bridge, player.unwrap_or("p1"), 30.0);
            assert_eq!(ready.is_ok(), runtime.is_some(), "{player:?}");
            if let Err(error) = ready {
                let has = format!(
                    "No client of this Play is {}; it has Ann (-p 1), bob (-p 2).",
                    player.unwrap()
                );
                assert!(error.to_string().starts_with(&has), "{error}");
                assert!(started.elapsed() < Duration::from_secs(5));
            }
        }
    }

    #[test]
    fn an_unmet_wait_reads_its_result_and_says_what_is_in_the_way() {
        let bridge = play_session(|client, request| {
            let Some(code) = request["code"].as_str() else {
                return if request["name"].is_null() {
                    let items = if request["path"] == "Main.News" {
                        json!([{ "reason": "Main has Enabled=false" }])
                    } else {
                        json!([])
                    };
                    json!({ "ok": true, "items": items, "screen": "Main.Daily is open" })
                } else if client {
                    json!({ "ok": true, "reason": "Workspace.Lobby has Spawn, no Ads", "lasting": true })
                } else {
                    json!({ "ok": true, "elsewhere": "ServerStorage.Ads", "lasting": false })
                };
            };
            let lobby = code.contains("Lobby");
            let results = if code.contains("local deadline") && lobby {
                json!([
                    false,
                    "Runner:9: Ads is not a valid member of Folder \"Workspace.Lobby\"",
                    true
                ])
            } else if code.contains("local deadline") {
                json!([false, "false", false])
            } else if code.contains("__read") && lobby {
                json!([true, 0])
            } else if code.contains("__read") {
                let element =
                    json!({ "_type": "Instance", "path": "game.Players.Ann.PlayerGui.Main.News" });
                json!([true, 1, "false", Value::Null, element, false])
            } else {
                json!([true, { "daily": true }])
            };
            json!({ "ok": true, "results": results })
        });
        let hidden = client_wait(
            &bridge,
            "game.Players.Ann.PlayerGui.Main.News.Visible",
            "-t 0.1 --result state",
        );
        assert_eq!(hidden["timedOut"], true);
        assert_eq!(hidden["result"]["daily"], true);
        assert_eq!(hidden["screen"], "Main.Daily is open");
        let error = hidden["error"].as_str().unwrap();
        assert!(
            error.contains("; Main.News is not visible: Main has Enabled=false; raise -t"),
            "{error}"
        );
        let parked = client_wait(&bridge, "workspace.Lobby.Ads.Open", "-t 0.1");
        assert_eq!(parked["timedOut"], true);
        let error = parked["error"].as_str().unwrap();
        assert!(
            error.contains("; Workspace.Lobby has Spawn, no Ads; the server has one at ServerStorage.Ads; raise -t"),
            "{error}"
        );
    }

    #[test]
    fn a_wait_in_paths_is_read_from_the_screen_and_its_result_once_that_is_still() {
        let bridge = play_session(|client, request| {
            if let Some(condition) = request["wait"].as_str() {
                assert!(client);
                if request["first"] == true && !condition.starts_with("Main") {
                    let name = condition.split('.').next().unwrap();
                    return json!({ "ok": true, "met": false, "unrooted": { "name": name, "member": "x" } });
                }
                let (met, state) = match condition {
                    "Main.Shop" => (true, "Main.Shop is there"),
                    "Main.News" => (false, "Main.News is not visible: it has Visible=false"),
                    _ => (false, "Path segment 'Typo' matched nothing under Main"),
                };
                let missing = match condition {
                    "Main.Typo" => {
                        json!({ "parent": "Players.Ann.PlayerGui.Main", "name": "Typo" })
                    }
                    "Wallte.Limit==1" => {
                        json!({ "parent": "Players.Ann.PlayerGui", "name": "Wallte" })
                    }
                    _ => Value::Null,
                };
                return json!({ "ok": true, "met": met, "state": state, "missing": missing });
            }
            if request["settle"] == true {
                return json!({ "ok": true, "stillMoving": ["Main.Timer"] });
            }
            if request["code"].is_string() {
                return json!({ "ok": true, "results": [true, 5] });
            }
            json!({ "ok": true, "items": [], "lasting": true })
        });
        let met = client_wait(&bridge, "Main.Shop", "-t 5 --result coins()");
        assert_eq!((&met["ok"], &met["result"]), (&json!(true), &json!(5)));
        assert_eq!(met["value"], "Main.Shop is there");
        assert_eq!(met["stillMoving"], json!(["Main.Timer"]));
        let at_once = client_wait(&bridge, "Main.Shop", "-t 5 --result coins() --no-settle");
        assert_eq!(at_once["result"], 5);
        assert!(at_once["stillMoving"].is_null());
        let unmet = client_wait(&bridge, "Main.News", "-t 0.1");
        assert_eq!(unmet["timedOut"], true);
        assert_eq!(
            unmet["error"],
            "Timed out after 0.1s: Main.News is not visible: it has Visible=false"
        );
        for (condition, said) in [
            ("Main.Typo", "nothing in this place is called Typo"),
            (
                "Wallte.Limit==1",
                "no script names it. nearest ModuleScript: Wallet. ",
            ),
        ] {
            let lost = client_wait(&bridge, condition, "-t 60");
            assert_eq!(lost["expressionError"], true, "{lost}");
            let error = lost["error"].as_str().unwrap();
            assert!(error.contains(said), "{error}");
        }
        let on_server = json!({
            "condition": "(Round.over)", "server": true, "client": false, "player": null,
            "ranOn": "server: Round is a ModuleScript there",
        });
        for (condition, chosen, run_with) in [
            ("Round.over", false, on_server.clone()),
            ("Round.over", true, on_server),
            (
                "Menu.isOpen and Main.Shop",
                true,
                json!({ "condition": "(Menu.isOpen and Main.Shop)" }),
            ),
            (
                "Shared.state==1",
                false,
                json!({ "condition": "(Shared.state==1)" }),
            ),
            (
                "Shared.state==1",
                true,
                json!({
                    "condition": "(Shared.state==1)", "server": true, "client": false, "player": null,
                    "ranOn": "server: Shared is a ModuleScript there",
                }),
            ),
        ] {
            let options = if chosen { "-t 5 --chosen" } else { "-t 5" };
            assert_eq!(
                client_wait(&bridge, condition, options),
                json!({ "runWith": run_with })
            );
        }
        let luau = "game.Players.LocalPlayer:GetAttribute('Ready')";
        let settled = client_wait(&bridge, luau, "-t 5 --result coins()");
        assert_eq!(settled["stillMoving"], json!(["Main.Timer"]));
        assert_eq!(settled["result"], 5);
    }

    #[test]
    fn a_wait_finds_names_and_keeps_every_value_of_its_result() {
        let bridge = play_session(|_, request| {
            let code = request["code"].as_str().unwrap();
            let results = if code.contains("local at = game") {
                assert!(request["names"].is_null(), "{request}");
                json!([true, ["Door", "Window"]])
            } else {
                assert_eq!(request["names"], json!(["DataService", "me"]));
                json!([true, "4", true, 4, {
                    "door": "\u{1}error: __ReniumClientRunner_3:12: Dor is not a valid member of Folder \"Workspace.Lobby\"",
                    "fine": "error: kept as the game wrote it",
                }])
            };
            json!({ "ok": true, "results": results })
        });
        let met = client_wait(
            &bridge,
            "DataService.get(me) > 3",
            "-t 1 --no-settle --result DataService.get(me),{door=workspace.Lobby.Dor}",
        );
        assert_eq!(
            met["error"],
            "The condition was met, but 1 returned value raised an error"
        );
        assert_eq!(met["result"][0], 4);
        assert_eq!(
            met["result"][1]["door"],
            "error: Dor is not a valid member of Folder \"Workspace.Lobby\"; nearest: Door"
        );
        assert_eq!(met["result"][1]["fine"], "error: kept as the game wrote it");
    }

    #[test]
    fn a_wait_for_a_death_that_is_over_ends_at_once() {
        let past = "Ann died 6 s ago and has respawned";
        let dead = "Ann died 40 s ago and has not respawned";
        for (after, respawned, condition, told) in [
            (6.2, true, "hum(me).Health <= 0", past),
            (
                6.2,
                true,
                "LocalPlayer.Character.Humanoid.Health == 0",
                past,
            ),
            (6.2, true, "p2.Character.Humanoid.Health <= 0", "later"),
            (6.2, true, "workspace.Boss.Humanoid.Health <= 0", "later"),
            (6.2, true, "hum(me).Health > 0", "later"),
            (40., true, "hum(me).Health <= 0", "later"),
            (40., false, "hum(me).Health <= 0", dead),
        ] {
            let bridge = play_session(move |_, request| match request["code"].as_str() {
                Some(_) => json!({ "ok": true, "results": [true, "later"] }),
                None => json!({
                    "ok": true,
                    "died": { "name": "Ann", "after": after, "respawned": respawned },
                }),
            });
            let met = client_wait(&bridge, condition, "-t 1 --no-settle");
            assert_eq!(met["value"], told, "{condition}: {met}");
        }
    }

    #[test]
    fn a_failed_chunk_says_what_it_could_have_meant() {
        use crate::studio::bridge::{bind_request_edit_runtime, bind_request_play_runtime};
        let bridge = play_session(|_, request| {
            let code = request["code"].as_str().unwrap();
            let results = if code.contains("look(Wallet") {
                json!([true, [true, [1, ["getCoins", "Limit"]]]])
            } else if code.contains("GetChildren") {
                json!([true, ["Map", "Shop"]])
            } else {
                json!([true, [false]])
            };
            json!({ "ok": true, "results": results })
        });
        let _edit = bind_request_edit_runtime("edit");
        let _play = bind_request_play_runtime(BridgeTarget::Server, None, "server");
        let code = "local pet = Pets.of(me)\nlocal need = print(Wallet.getCions(5))\nreturn pet.Owner.Name, workspace:WaitForChild('Shopp')";
        let at = |line: u32| format!("ServerScriptService.__ReniumServerRunner_4:{line}: ");
        let explained = |mut run: Value| {
            let mut explainer = play_names::Explainer::new(&bridge, BridgeTarget::Server, None);
            explainer.explain_run(code, &mut run);
            own_lines::name_own_lines(&mut run);
            assert!(run["unnamed"].is_null() && run["standing"].is_null());
            run["error"].as_str().unwrap_or_default().to_string()
        };
        let member = "Vault is not a valid member of Folder \"Workspace.Lobby\"";
        let unnamed =
            json!([{ "name": "Pets" }, { "name": "me", "why": "is nil: nobody is here" }]);
        for (error, told) in [
            (
                format!("{}{member}\nstack", at(3)),
                format!("line 3: {member}; it has Map, Shop\nstack"),
            ),
            (
                format!("{}attempt to index nil with 'of'", at(1)),
                "line 1: attempt to index nil with 'of'; `Pets` is nil: no local, global, service or ModuleScript has that name".to_string(),
            ),
            (
                format!("{}attempt to call a nil value", at(2)),
                "line 2: attempt to call a nil value; `Wallet` has no `getCions`; nearest: getCoins".to_string(),
            ),
            (
                format!("{}attempt to index nil with 'Name'", at(3)),
                "line 3: attempt to index nil with 'Name'; `pet.Owner` is nil".to_string(),
            ),
            (format!("{}no pets", at(1)), "line 1: no pets".to_string()),
            (
                "ServerScriptService.Shop:9: attempt to index nil with 'of'".to_string(),
                "ServerScriptService.Shop:9: attempt to index nil with 'of'".to_string(),
            ),
        ] {
            assert_eq!(
                explained(json!({ "ok": false, "error": error, "unnamed": unnamed })),
                told
            );
        }
        for (frames, call, told) in [
            (
                json!([at(3).trim_end_matches(": ")]),
                json!(""),
                "stopped on line 3, still in `workspace:WaitForChild('Shopp')`; nearest: Shop",
            ),
            (
                json!(["ServerScriptService.Shop:9 function buy", at(2)]),
                Value::Null,
                "stopped on line 2, in ServerScriptService.Shop:9 function buy: `local need = print(Wallet.getCions(5))`",
            ),
        ] {
            let standing = json!({ "frames": frames, "call": call });
            assert_eq!(
                explained(json!({ "ok": false, "error": "stopped", "standing": standing })),
                told
            );
        }
        let mut good = json!({ "ok": true, "results": [1], "unnamed": [unnamed[1]] });
        play_names::Explainer::new(&bridge, BridgeTarget::Server, None)
            .explain_run(code, &mut good);
        assert_eq!(good["note"], "`me` is nil: nobody is here");
        let met = json!({
            "name": "stand",
            "why": "on Coin: Coin was removed after 0.1 s; it took 0.5 s",
            "returned": "Coin was removed after 0.1 s",
        });
        for (result, noted) in [
            (json!([{ "gone": "Coin was removed after 0.1 s" }]), false),
            (json!([19]), true),
        ] {
            let mut stood = json!({ "ok": true, "results": result, "unnamed": [met] });
            play_names::Explainer::new(&bridge, BridgeTarget::Server, None)
                .explain_run("stand(me, workspace.Coin)", &mut stood);
            let note = "`stand` on Coin: Coin was removed after 0.1 s; it took 0.5 s";
            assert_eq!(stood["note"] == note, noted, "{stood}");
        }
        let mut half = json!({ "ok": true, "results": [{
            "coins": "\u{1}error: __ReniumServerRunner_4:1: no coins", "log": "error: written by the game",
        }] });
        play_names::Explainer::new(&bridge, BridgeTarget::Server, None)
            .explain_run(code, &mut half);
        assert_eq!(half["ok"], false);
        assert_eq!(half["error"], "1 returned value raised an error");
        assert_eq!(
            half["results"][0],
            json!({ "coins": "error: no coins", "log": "error: written by the game" })
        );
    }

    #[test]
    fn only_an_error_that_cannot_go_away_ends_a_wait_early() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let late = Arc::new(AtomicUsize::new(0));
        let bridge = play_session(move |client, request| {
            let Some(code) = request["code"].as_str() else {
                return match request["name"].as_str() {
                    None => json!({ "ok": true, "items": [] }),
                    Some("Vault") if !client => json!({
                        "ok": true, "found": true, "lasting": true,
                        "reason": "only the server has ServerStorage.Vault",
                    }),
                    Some("Vault") => json!({ "ok": true, "lasting": false }),
                    Some(name) => json!({ "ok": true, "lasting": client || name == "Typo" }),
                };
            };
            let missing = |name: &str| {
                format!("Runner:9: {name} is not a valid member of Folder \"Workspace.Lobby\"")
            };
            if code.contains("Rund") && code.contains("local deadline") {
                return json!({
                    "ok": true, "unnamed": [{ "name": "Rund" }],
                    "results": [false, "attempt to index nil with 'over'", true],
                });
            }
            let results = if code.contains("look(Wallet") {
                json!([true, [[1, ["getCoins"]]]])
            } else if !code.contains("local deadline") {
                json!([true, 0])
            } else if code.contains("Wallet") {
                json!([false, "attempt to call a nil value", true])
            } else if code.contains("Vault") {
                json!([false, missing("Vault"), true])
            } else if code.contains("Typo") {
                json!([false, missing("Typo"), true])
            } else if late.fetch_add(1, Ordering::Relaxed) < 50 {
                json!([false, missing("Late"), true])
            } else {
                json!([true, "true"])
            };
            json!({ "ok": true, "results": results })
        });
        for (condition, reason) in [
            (
                "(Rund.over)",
                "ModuleScript has that name; nearest ModuleScript: Round",
            ),
            (
                "Wallet.getCions(5) >= 0",
                "`Wallet` has no `getCions`; nearest: getCoins",
            ),
            (
                "game.ServerStorage.Vault.Open",
                "only the server has ServerStorage.Vault",
            ),
            (
                "workspace.Lobby.Typo.Open",
                "nothing in this place is called Typo",
            ),
        ] {
            let ended = client_wait(&bridge, condition, "-t 60");
            assert_eq!(ended["expressionError"], true, "{ended}");
            let error = ended["error"].as_str().unwrap();
            assert!(
                error.contains(reason) && error.contains("--tolerant"),
                "{error}"
            );
            let whole = client_wait(&bridge, condition, "-t 0.1 --tolerant");
            assert_eq!(whole["timedOut"], true);
            assert!(whole["error"].as_str().unwrap().contains(reason));
        }
        assert_eq!(
            client_wait(&bridge, "workspace.Lobby.Late.Open", "-t 60")["ok"],
            true
        );
        let strict = client_wait(&bridge, "workspace.Lobby.Typo.Open", "-t 60 --strict");
        assert_eq!(strict["expressionError"], true);
    }

    #[test]
    fn ordinary_play_ends_a_wait_for_a_second_player() {
        use crate::studio::bridge::routing_tests::{edit_info, fixture};
        let saves = Saves {
            mode: SavesMode::Real,
            block_http: false,
        };
        for (window, plan, ends) in [
            ("alone", PlayLaunchPlan::Play, true),
            ("together", PlayLaunchPlan::Multi(1), false),
        ] {
            let bridge = fixture();
            play_state_tests::data_model(&bridge, edit_info(window, 20), |_| json!({ "ok": true }));
            sessions::began(Instant::now(), 20, window, plan, saves, Every::default());
            let mut explainer = play_names::Explainer::new(&bridge, BridgeTarget::Server, None);
            explainer.unnamed =
                vec![json!({ "name": "p2", "why": "is nil: this Play has Ann (p1) now" })];
            let never = explainer.never_holds("return p2.Name");
            assert_eq!(never.is_some(), ends, "{window}: {never:?}");
        }
    }

    #[test]
    fn an_edit_wait_goes_on_in_slices_until_its_own_timeout() {
        use crate::studio::bridge::routing_tests::{edit_info, fixture};
        use clap::Parser;
        let bridge = fixture();
        play_state_tests::data_model(
            &bridge,
            edit_info("edit", 20),
            |_| json!({ "ok": true, "results": [false, "nil", false] }),
        );
        let _edit =
            crate::studio::bridge::bind_request_play_runtime(BridgeTarget::Main, None, "edit");
        let mut args = WaitUntilArgs::try_parse_from(["wait", "workspace.Go", "-t", "60"]).unwrap();
        args.slice = Some(0.05);
        assert_eq!(
            wait_until_result(&args, &bridge).unwrap(),
            json!({ "polling": true })
        );
        args.waited = 60.0;
        let ended = wait_until_result(&args, &bridge).unwrap();
        assert_eq!(ended["timedOut"], true);
        assert!(ended["elapsedSeconds"].as_f64().unwrap() >= 60.0);
    }

    #[test]
    fn a_stop_tells_an_error_of_the_closing_game_once() {
        let mut closed = json!({
            "stopped": true,
            "console": [{ "level": "error", "message": "Main:3: no Coins" }],
            "closeErrors": [{ "level": "error", "message": "Main:3: no Coins" }],
        });
        let told = take_play_consoles(&mut closed).join("\n");
        assert!(!told.contains("while the game closed"), "{told}");
        closed["closeErrors"] = json!([{ "level": "error", "message": "Data:9: no store" }]);
        let told = take_play_consoles(&mut closed).join("\n");
        assert!(
            told.contains("while the game closed:\n[error] Data:9: no store"),
            "{told}"
        );
    }

    #[test]
    fn a_play_start_returns_its_readings_and_the_open_menu_after_an_unmet_wait() {
        use crate::app::output::{CaptureMode, capture_output};
        use clap::Parser;
        thread_local! {
            static ASKED: std::cell::RefCell<Vec<u16>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        crate::daemon::TEST_DAEMON.set(Some(|operation, params| {
            ASKED.with_borrow_mut(|asked| asked.push(operation));
            match operation {
                op::WAIT => {
                    assert!(params["tolerant"].is_null());
                    if params["result"] == "Gone" {
                        return json!({ "ok": false, "conditionMet": true, "error": "no Gone" });
                    }
                    assert!(params["result"].is_null());
                    let condition = params["condition"].as_str().unwrap();
                    let met = !condition.starts_with("unmet");
                    json!({ "ok": met, "timedOut": true, "error": "it is 0" })
                }
                op::LUAU if params["code"].as_str().unwrap().contains("Gone") => Value::Null,
                op::LUAU => json!({ "ok": true, "results": [1] }),
                op::UI if params["read"].is_array() => {
                    json!({ "ok": true, "values": { "Coins": 5 }, "stillMoving": ["Main.Timer"] })
                }
                op::UI => {
                    assert_eq!(params["include"], json!(["screen", "player"]));
                    json!({ "ok": true, "screen": "Main.Daily is open", "player": "Ann is at 0,3,0" })
                }
                _ => json!({ "ok": true, "entries": [] }),
            }
        }));
        let check = |line: &str| {
            ASKED.take();
            let words = line.split(' ');
            let args = match line.starts_with("test") {
                true => crate::cli::TestPlayArgs::try_parse_from(words)
                    .unwrap()
                    .into_play_args(),
                false => StartStopPlayArgs::try_parse_from(words).unwrap(),
            };
            let started = json!({
                "ok": true, "action": "start", "launchNonce": "play-1",
                "clients": [{ "role": BRIDGE_ROLE_PLAY_CLIENT, "playerName": "Ann" }],
            });
            let (held, output, _) = capture_output(CaptureMode::Structured, || {
                check_play_start(args, started, None, json!({}), None)
            });
            (held.is_ok(), output.unwrap(), ASKED.take())
        };
        for waits in [
            "--until unmet --client-until met",
            "--client-until unmet",
            "--until unmet.LocalPlayer",
        ] {
            let (held, output, asked) = check(&format!(
                "play -s {waits} --result 1 --client-result 1 --read Coins --shot --console 5"
            ));
            assert!(!held, "{waits}");
            assert_eq!(output["ok"], false);
            assert_eq!(output["readAt"], "timeout", "{output}");
            assert_eq!(output["screen"], "Main.Daily is open");
            assert_eq!(
                (&output["result"], &output["clientResult"]),
                (&json!(1), &json!(1))
            );
            assert_eq!(output["read"], json!({ "Coins": 5 }));
            assert_eq!(output["stillMoving"], json!(["Main.Timer"]));
            assert!(output["console"].is_array() && output["shot"]["ok"] == true);
            use op::{CONSOLE, LUAU, SHOT, UI, WAIT};
            assert_eq!(
                asked,
                [WAIT, LUAU, UI, LUAU, UI, SHOT, CONSOLE, CONSOLE, UI],
                "{waits}"
            );
        }
        let (held, output, mut asked) =
            check("test --until met --client-result 1 --result 2 --rejoin 3");
        assert!(held, "{output}");
        asked.retain(|asked| *asked != op::CONSOLE);
        assert_eq!(output["rejoined"], 1);
        let steps = [
            op::WAIT,
            op::UI,
            op::LUAU,
            op::LUAU,
            op::PLAY_STOP,
            op::PLAY_START,
            op::WAIT,
            op::LUAU,
            op::PLAY_STOP,
        ];
        assert_eq!(asked, steps);
        let (held, output, _) = check("play -s --join --client-until met");
        assert!(held && output["readAt"].is_null());
        assert_eq!(output["screen"], "Main.Daily is open");
        assert_eq!(
            (&output["ready"], &output["join"]),
            (
                &json!(["Ann is at 0,3,0"]),
                &json!("not measured: Studio recorded no frames, so nothing was timed: ")
            )
        );
        let mut covered = json!({ "notReady": "Ann is behind Load, which covers the screen" });
        let args = StartStopPlayArgs::try_parse_from(["play", "-s"]).unwrap();
        describe_players(&mut covered, &args);
        assert!(covered["screen"].is_null() && covered["ready"].is_array());
        for quiet in ["--no-ready", "--client-until met --stop-after"] {
            let (held, _, asked) = check(&format!("play -s {quiet}"));
            assert!(held && !asked.contains(&op::UI), "{quiet}: {asked:?}");
        }
        for target in ["Workspace.Lobby.Old Pad", "0,5,0"] {
            validate_luau_syntax(&stand_player_code(target).unwrap()).unwrap();
        }
        for (line, error, reads) in [
            ("--until unmet", "--until: it is 0", 0),
            ("--client-until unmet", "--client-until: it is 0", 0),
            (
                "--until-console never -t 0.1",
                "--until-console: no console line contained \"never\" in 0.",
                0,
            ),
            ("--at Gone --result 1", "--at Gone: ", 1),
            (
                "--until workspace.Met --result Gone",
                "--server: no Gone\nHint: the session is still running; ",
                0,
            ),
            (
                "--result Gone --client-result 1",
                "--server: Renium daemon did not accept the command\nHint: the session is still running; ",
                2,
            ),
        ] {
            let (held, output, asked) = check(&format!("play -s {line}"));
            assert!(!held && output["ok"] == false, "{output}");
            let said = output["error"].as_str().unwrap();
            assert!(said.starts_with(error), "{said}");
            let ran = asked.iter().filter(|asked| **asked == op::LUAU).count();
            assert_eq!(ran, reads, "{line}");
        }
        crate::daemon::TEST_DAEMON.set(None);
    }

    #[test]
    fn a_start_that_asks_for_its_turn_begins_after_every_other_play() {
        use crate::app::output::{CaptureMode, capture_output};
        use clap::Parser;
        thread_local! {
            static ASKED: std::cell::RefCell<Vec<&'static str>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        crate::daemon::TEST_DAEMON.set(Some(|operation, _| {
            let name = match operation {
                op::STUDIO_STATUS => "status",
                op::PLAY_START => "start",
                op::TURN => "turn",
                _ => return json!({ "ok": true, "entries": [] }),
            };
            let first = ASKED.with_borrow_mut(|asked| {
                asked.push(name);
                asked.iter().filter(|other| **other == name).count() == 1
            });
            json!({
                "ok": true, "action": "start", "alreadyRunning": first, "yours": !first,
                "playState": if first { "running" } else { "stopped" },
            })
        }));
        let start = |line: &str| {
            ASKED.take();
            let args = StartStopPlayArgs::try_parse_from(line.split(' ')).unwrap();
            let (outcome, ..) =
                capture_output(CaptureMode::Structured, || start_stop_play_command(args));
            outcome.unwrap();
            ASKED.take().join(" ")
        };
        assert_eq!(start("play -s -w 60"), "turn turn status status start turn");
        assert_eq!(start("play -s"), "start", "it joins the running one");

        thread_local!(static RUNNING: Cell<bool> = const { Cell::new(true) });
        crate::daemon::TEST_DAEMON.set(Some(|operation, params| match operation {
            op::PLAY_START if params["probe"] == true => json!({ "ended": "It ended" }),
            op::PLAY_START => json!({
                "ok": true, "action": "start", "alreadyRunning": RUNNING.replace(false),
                "clients": [{ "role": BRIDGE_ROLE_PLAY_CLIENT, "playerName": "Ann" }],
            }),
            _ => Value::Null,
        }));
        let args = StartStopPlayArgs::try_parse_from(["play", "-s"]).unwrap();
        let (outcome, output, _) =
            capture_output(CaptureMode::Structured, || start_stop_play_command(args));
        let output = output.unwrap();
        assert!(outcome.is_err() && output["alreadyRunning"] == false);
        assert!(output["error"] == "It ended" && output["ready"].is_null());
        assert_eq!(output["clients"], json!([]));

        crate::daemon::TEST_DAEMON.set(Some(|operation, _| match operation {
            op::PLAY_START => json!({
                "ok": true, "action": "start", "alreadyRunning": true, "mode": "run",
                "clients": [{ "role": BRIDGE_ROLE_PLAY_SERVER }],
            }),
            _ => json!({ "ok": true, "entries": [] }),
        }));
        let args = StartStopPlayArgs::try_parse_from(["play", "-s"]).unwrap();
        let (outcome, output, _) =
            capture_output(CaptureMode::Structured, || start_stop_play_command(args));
        assert!(outcome.is_ok() && output.unwrap()["ready"].is_null());
        crate::daemon::TEST_DAEMON.set(None);
    }

    #[test]
    fn the_list_of_studios_waits_for_the_first_one() {
        use crate::app::output::{CaptureMode, capture_output};
        use clap::Parser;
        thread_local!(static ASKED: Cell<usize> = const { Cell::new(0) });
        crate::daemon::TEST_DAEMON.set(Some(|_, _| {
            let connected = ASKED.replace(ASKED.get() + 1) > 0;
            let studio = json!([{ "role": "edit", "pid": 7 }]);
            json!({ "clients": if connected { studio } else { json!([]) } })
        }));
        #[derive(Parser)]
        struct List {
            #[command(flatten)]
            args: ListClientsArgs,
        }
        let list = |line: &[&str]| {
            ASKED.set(0);
            let args = List::try_parse_from(line).unwrap().args;
            let (outcome, listed, _) =
                capture_output(CaptureMode::Structured, || list_clients_command(args));
            outcome.unwrap();
            (
                listed.unwrap()["clients"].as_array().unwrap().len(),
                ASKED.get(),
            )
        };
        assert_eq!(list(&["cs"]), (0, 1));
        assert_eq!(list(&["cs", "--wait", "5"]), (1, 2));
        crate::daemon::TEST_DAEMON.set(None);
    }

    #[test]
    fn a_failed_start_ends_the_recording_of_its_join() {
        use crate::app::output::{CaptureMode, capture_output};
        use clap::Parser;
        thread_local! {
            static ASKED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        crate::daemon::TEST_DAEMON.set(Some(|operation, params| {
            let asked = match operation {
                op::PLAY_START => "play".to_owned(),
                op::PERFORMANCE_MONITOR => format!("{} {}", params["action"], params["outputPath"]),
                _ => return json!({ "ok": true, "entries": [] }),
            };
            ASKED.with_borrow_mut(|list| list.push(asked));
            match operation {
                op::PLAY_START => Value::Null,
                _ => json!({ "ok": true }),
            }
        }));
        let root = crate::tests::support::temp_dir("failed-join");
        fs::write(root.join("renium.project.jsonc"), "{}").unwrap();
        let _project = crate::app::context::select_automation_for_thread(None, root, None);
        let args = StartStopPlayArgs::try_parse_from(["play", "-s", "--join"]).unwrap();
        let (outcome, ..) =
            capture_output(CaptureMode::Structured, || start_stop_play_command(args));
        assert!(outcome.is_err());
        assert_eq!(ASKED.take(), [r#""start" null"#, "play", r#""stop" null"#]);
    }

    #[test]
    fn a_project_start_condition_comes_first_and_a_restart_repeats_the_last_start() {
        use crate::app::output::{CaptureMode, capture_output};
        use clap::Parser;
        thread_local! {
            static ASKED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
            static SYNCS: Cell<bool> = const { Cell::new(false) };
        }
        crate::daemon::TEST_DAEMON.set(Some(|operation, params| {
            let asked = match operation {
                op::LIVE_STATUS if SYNCS.get() => {
                    return json!({
                        "pendingChanges": 3, "daemon": { "running": true, "settled": false },
                    });
                }
                op::WAIT => format!("wait {}", params["condition"].as_str().unwrap()),
                op::LUAU if params["code"].as_str().unwrap().contains("stand, me") => "at".into(),
                op::LUAU => params["code"].as_str().unwrap().to_string(),
                op::PLAY_START => format!(
                    "start {} {} {}",
                    params["device"], params["saves"], params["mode"]
                ),
                op::PLAY_STOP => "stop".into(),
                _ => return json!({ "ok": true, "entries": [] }),
            };
            ASKED.with_borrow_mut(|list| list.push(asked.clone()));
            json!({
                "ok": asked != "wait workspace.Broken", "action": "start", "launchNonce": "play-1",
                "editRuntimeId": "edit", "results": [true], "clients": [],
            })
        }));
        let root = crate::tests::support::temp_dir("start-condition-run");
        fs::write(root.join("renium.project.jsonc"), "{}").unwrap();
        let _project = crate::app::context::select_automation_for_thread(None, root.clone(), None);
        let run = |line: &[&str]| {
            ASKED.take();
            let args = StartStopPlayArgs::try_parse_from(line).unwrap();
            let (outcome, output, _) =
                capture_output(CaptureMode::Structured, || start_stop_play_command(args));
            (outcome.is_ok(), output.unwrap_or_default(), ASKED.take())
        };

        let (ok, output, _) = run(&["play", "-s", "--until", "workspace.Broken", "--remember"]);
        assert!(
            !ok && output["remembered"]
                .as_str()
                .unwrap()
                .starts_with("nothing")
        );
        let (_, output, _) = run(&["play", "-s", "--until", "workspace.Loaded", "--remember"]);
        assert!(
            output["remembered"]
                .as_str()
                .unwrap()
                .starts_with(START_CONDITION_FILE)
        );

        let (_, output, asked) = run(&[
            "play",
            "-s",
            "--until",
            "workspace.Go",
            "--setup",
            "shared.x = 1",
            "--at",
            "0,5,0",
            "--device",
            "iphone_7",
        ]);
        let start = r#"start "iphone_7" null null"#;
        let rest = [
            "wait workspace.Loaded",
            "at",
            "shared.x = 1",
            "wait workspace.Go",
        ];
        assert_eq!(asked[0], start);
        assert_eq!(asked[1..], rest, "{output}");
        let (_, output, asked) = run(&["play", "-r"]);
        assert_eq!(asked[..2], ["stop", start]);
        assert_eq!(asked[2..], rest);
        assert!(
            output["repeated"]
                .as_str()
                .unwrap()
                .contains("--until workspace.Go")
        );
        assert!(output["appliedPending"].is_null(), "Live Sync is off");
        SYNCS.set(true);
        let (_, output, _) = run(&["play", "-r"]);
        SYNCS.set(false);
        let pending = json!({ "pendingChanges": 3, "settled": false });
        assert_eq!(output["appliedPending"], pending);
        let (_, output, asked) = run(&["play", "-r", "--plain"]);
        assert_eq!(asked, ["stop", r#"start null "real" null"#]);
        assert!(output["repeated"].is_null());
        let test = crate::cli::TestPlayArgs::try_parse_from(["test", "-r", "--result", "1"])
            .unwrap()
            .into_play_args();
        ASKED.take();
        let (outcome, ..) =
            capture_output(CaptureMode::Structured, || start_stop_play_command(test));
        outcome.unwrap();
        assert_eq!(
            ASKED.take(),
            [
                "stop",
                r#"start null null "play""#,
                "wait workspace.Loaded",
                "return (1\n)",
                "stop"
            ],
            "with nothing running, a test is ordinary Play without the last start's parts"
        );
        let line = "play -s --plain --mode run --until RoundService.over";
        let (ok, _, asked) = run(&line.split(' ').collect::<Vec<_>>());
        assert!(ok);
        assert_eq!(asked[1..], ["wait (RoundService.over)"]);

        fs::write(root.join(START_CONDITION_FILE), "workspace.Broken").unwrap();
        let (ok, output, asked) = run(&["play", "-s", "--setup", "shared.x = 1", "--at", "0,5,0"]);
        assert!(!ok);
        assert_eq!(
            asked[1..],
            ["wait workspace.Broken"],
            "nothing runs in a game that is not ready"
        );
        assert!(
            output["startCondition"]["note"]
                .as_str()
                .unwrap()
                .contains("--plain")
        );
        crate::daemon::TEST_DAEMON.set(None);
    }

    #[test]
    fn fixtures_require_valid_chunks_and_a_new_session() {
        use clap::Parser;
        let args = crate::cli::TestPlayArgs::try_parse_from([
            "test",
            "--setup",
            "shared.x = 1",
            "--teardown",
            "shared.x = nil",
        ])
        .unwrap()
        .into_play_args();
        let fixture = PlayFixture::load(&args).unwrap().unwrap();
        assert_eq!(fixture.teardown.as_deref(), Some("shared.x = nil"));
        let mut running = json!({"alreadyRunning":true});
        assert!(
            fixture
                .run(&args, &mut running, false)
                .unwrap_err()
                .to_string()
                .contains("fresh Play")
        );
        crate::daemon::TEST_DAEMON.set(Some(|_, _| json!({ "ok": true, "results": [false, 5] })));
        let mut started = json!({ "editRuntimeId": "edit", "launchNonce": "play-1" });
        let failed = fixture.run(&args, &mut started, false).unwrap_err();
        crate::daemon::TEST_DAEMON.set(None);
        assert_eq!(failed.to_string(), "Fixture setup failed: false");
        let invalid = crate::cli::TestPlayArgs::try_parse_from(["test", "--setup", "local = 1"])
            .unwrap()
            .into_play_args();
        assert!(PlayFixture::load(&invalid).is_err());
    }

    #[test]
    fn probe_code_returns_the_observation_only_after_the_condition_holds() {
        let plain = wait_probe_code("return (ready\n)", None, None, 100.0, 0.25, false);
        validate_luau_syntax(&plain).unwrap();
        assert!(plain.contains("return true, (type(value) == 'table' and game:GetService('HttpService'):JSONEncode(value) or tostring(value))"));
        assert_eq!(plain.matches("pcall(function()").count(), 1);

        let typed = wait_probe_code(
            "return (ready\n)",
            None,
            Some("return (shared.RoundHandler:Snapshot()\n)"),
            100.0,
            0.25,
            false,
        );
        validate_luau_syntax(&typed).unwrap();
        let condition = typed.find("return (ready").unwrap();
        let observation = typed
            .find("return (shared.RoundHandler:Snapshot()")
            .unwrap();
        assert!(condition < observation);
        assert!(typed.contains("return true, (type(value) == 'table' and game:GetService('HttpService'):JSONEncode(value) or tostring(value)), pcall(function()"));
    }
}

#[cfg(test)]
mod virtual_input_tests {
    use super::*;

    #[test]
    fn a_batch_goes_on_from_the_input_the_client_hands_back() {
        let key = |down: bool| json!({ "type": "key", "key": "One", "down": down });
        let wait = |ms: u64| json!({ "type": "wait", "ms": ms });
        let native = json!({ "index": 1, "code": 49, "down": true });
        let rest = after_native_input(
            vec![wait(5), key(true), wait(60), key(false)],
            1,
            native.clone(),
        );
        assert_eq!(rest.len(), 3);
        assert_eq!(
            (&rest[0]["key"], &rest[0]["sent"]),
            (&json!("One"), &native)
        );
        assert!(rest[1..].iter().all(|action| action["sent"].is_null()));

        let mut measured = vec![wait(5), key(true), wait(60), key(true)];
        assert!(!starts_measuring_at(&measured, 1));
        measured[0]["timed"] = json!(true);
        assert!(starts_measuring_at(&measured, 1));
        assert!(!starts_measuring_at(&measured, 3));
    }

    #[test]
    fn a_click_starts_its_own_call_unless_something_is_held() {
        let click = |path: &str, step: u64| json!({ "type": "click", "path": path, "step": step });
        let wait = json!({ "type": "wait", "ms": 300 });
        let text = json!({ "type": "text", "text": "abc" });
        let timed = split_virtual_input(vec![
            json!({"type":"wait-for", "ms":3000, "timed":true}),
            json!({"type":"click","path":"Shop.Buy","step":2}),
        ]);
        assert_eq!(timed[1][0]["timed"], true);
        let batches = split_virtual_input(vec![
            wait.clone(),
            click("Open", 2),
            wait.clone(),
            click("Box", 4),
            text.clone(),
            click("Redeem", 6),
        ]);
        let shape = |batches: &[Vec<Value>]| batches.iter().map(Vec::len).collect::<Vec<_>>();
        assert_eq!(shape(&batches), [1, 2, 2, 1]);
        let result = merge_virtual_input_results(
            json!({"actionUnixMs":123,"hits":[{"path":"Shop"}]}),
            json!({"hits":[{"path":"Buy"}]}),
        );
        assert_eq!(result["actionUnixMs"], 123);
        assert_eq!(result["hits"], json!([{"path":"Shop"},{"path":"Buy"}]));
        for (last, told) in [(Value::Null, "menu"), (json!("chat"), "chat")] {
            let merged = merge_virtual_input_results(
                json!({ "coreGui": "menu" }),
                json!({ "coreGui": last }),
            );
            assert_eq!(merged["coreGui"], told);
        }
        assert!(batches[1..].iter().all(|batch| batch[0]["type"] == "click"));

        for mut hold in [
            json!({ "type": "key", "key": "W", "down": true }),
            json!({ "type": "touch", "finger": 1, "down": true }),
        ] {
            let down = hold.clone();
            hold["down"] = json!(false);
            let held = split_virtual_input(vec![down, click("A", 2), hold, click("B", 4)]);
            assert_eq!(
                shape(&held),
                [3, 1],
                "a click under a held key or finger stays in its call"
            );
        }

        let hidden = "GUI element Main.Shop.Redeem is not visible: Main.Shop has Visible=false";
        let covered = "GUI element A.B is covered by A.Popup";
        let later = |message: &str| click_target_may_appear(message, Some(2), &json!({}));
        let first = |message: &str| click_target_may_appear(message, Some(1), &json!({}));
        let undrawn = "GUI element A.B is not drawn yet: its window shows nothing of it at 5,9";
        assert!(target_wait(undrawn) > target_wait(covered));
        for message in [hidden, covered, undrawn] {
            assert!(later(message) && first(message));
            let open = json!({ "open": "A is open; inp click A.Close closes it" });
            assert!(click_target_may_appear(message, Some(2), &open));
            assert!(
                !click_target_may_appear(message, Some(1), &open),
                "nothing was sent that closes the menu"
            );
        }
        for message in [
            "Path segment 'Shop' not found under Players.A.PlayerGui.Main",
            "Path segment 'Redeem' matched nothing under Main.Shop. Nearby: Main.Shop.Close",
            "Workspace.Door is not on screen; look at it or go there first (look Workspace.Door, rbx go)",
        ] {
            assert!(later(message) && !first(message));
        }
        for message in [
            "Expected one Activated and MouseButton1Click event, got 0 and 0",
            "GUI element Main.Buy is disabled (Interactable is false); nothing was pressed",
        ] {
            assert!(!later(message) && !first(message));
        }

        let press = [json!({ "type": "press", "label": "E" })];
        let nothing =
            "No visible Roblox button is labelled or named 'E'; the open Roblox prompts have 'OK'";
        assert_eq!(named_key(&press, nothing), Some("E"));
        let lost = |name: &str| format!("Path segment '{name}' matched nothing under PlayerGui.");
        for (name, key) in [("Tab", Some("Tab")), ("Shop", None)] {
            let click = [input::click_command(name, false, 30)];
            assert_eq!(named_key(&click, &lost(name)), key);
        }

        let refused = "Path 'Workspace.Crate' matched no GuiObject";
        let click = |path| [input::click_command(path, false, 30)];
        assert!(predates_input(&click("Workspace.Crate"), refused));
        assert!(!predates_input(&click("Shop.Buy"), refused));
        assert!(predates_input(
            &click("Shop.Buy"),
            "Unknown virtual input action right-click"
        ));
    }
}
