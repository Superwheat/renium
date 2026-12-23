use std::cell::OnceCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use rayon::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};
use walkdir::WalkDir;

use crate::app::output::print_json_output;
use crate::automation::luau_outline::{LuauFunction, luau_functions};
use crate::automation::{BoundContext, Failure, op};
use crate::cli::{
    AssetInsertArgs, AssetSearchArgs, BridgeConnectionArgs, GenerateModelArgs, JobStatusArgs,
    ScriptGrepArgs, ScriptReadArgs, ScriptSearchArgs,
};
use crate::project::config;
use crate::project::sourcemap::{
    SourcemapNode, build_project_sourcemap_with_loaded, load_existing_sourcemap_root,
};
use crate::system::files::canonical_path;

use super::commands::daemon_result;

const MAX_SCRIPT_BYTES: u64 = 2 * 1024 * 1024;

/// In text mode a script of this many lines or more, read without lines,
/// prints as its outline.
const OUTLINE_FROM_LINES: usize = 120;

/// In text mode a function grep prints a function longer than this many lines
/// as its hits with `EXCERPT_CONTEXT` lines around each.
const EXCERPT_FROM_LINES: usize = 60;
const EXCERPT_CONTEXT: usize = 3;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ScriptSearch {
    keywords: Value,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ScriptRead {
    #[serde(alias = "target_file", alias = "file_path")]
    path: String,
    #[serde(alias = "start_line_one_indexed")]
    start_line: Option<usize>,
    #[serde(alias = "end_line_one_indexed_inclusive")]
    end_line: Option<usize>,
    #[serde(alias = "should_read_entire_file")]
    _entire: Option<bool>,
    #[serde(default)]
    outline: bool,
    #[serde(default, rename = "fn")]
    functions: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ScriptGrep {
    query: String,
    #[serde(default)]
    case_insensitive: bool,
    #[serde(default)]
    regex: bool,
    #[serde(default)]
    count: bool,
    context: Option<usize>,
    before_context: Option<usize>,
    after_context: Option<usize>,
    #[serde(default, deserialize_with = "one_or_several")]
    scope: Vec<String>,
    limit: Option<usize>,
    #[serde(default, rename = "fn")]
    functions: bool,
    #[serde(default)]
    body: bool,
    offset: Option<usize>,
    #[serde(default, deserialize_with = "one_or_several")]
    not: Vec<String>,
    #[serde(default)]
    only_matching: bool,
}

/// A search scope or an excluded text given as one string or as a list of
/// them.
fn one_or_several<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Texts {
        One(String),
        Several(Vec<String>),
    }
    Ok(match Option::<Texts>::deserialize(deserializer)? {
        Some(Texts::One(text)) => vec![text],
        Some(Texts::Several(texts)) => texts,
        None => Vec::new(),
    })
}

pub(crate) fn asset_search_command(args: AssetSearchArgs) -> anyhow::Result<()> {
    let mut result = crate::cloud::assets::search(
        &json!({
            "scope": "creator-store",
            "query": args.query,
            "assetType": args.asset_type,
            "maxResults": args.limit,
            "cursor": args.cursor,
        }),
        None,
    )
    .map_err(|failure| anyhow::anyhow!(failure.0.m))?;
    result["assetType"] = json!(args.asset_type);
    if !args.details {
        let compact = result
            .get("results")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|item| {
                let asset = item.get("asset").unwrap_or(&Value::Null);
                let creator = item.get("creator").unwrap_or(&Value::Null);
                json!({
                    "id": asset.get("id"),
                    "name": asset.get("name"),
                    "assetTypeId": asset.get("assetTypeId"),
                    "creator": creator.get("name"),
                    "creatorId": creator.get("userId"),
                    "verified": creator.get("verified"),
                    "hasScripts": asset.get("hasScripts"),
                })
            })
            .collect::<Vec<_>>();
        result["results"] = json!(compact);
    }
    print_json_output(&result, false)
}

fn creator_command(
    operation: u16,
    project: Option<&Path>,
    parameters: Value,
    bridge: Option<&BridgeConnectionArgs>,
    wait_job: Option<f64>,
) -> anyhow::Result<()> {
    if wait_job.is_some_and(|n| !(0.0..=120.0).contains(&n)) {
        anyhow::bail!("Job wait must be from 0 through 120 seconds");
    }
    let mut result = daemon_result(operation, project, parameters, false, bridge)?;
    if let Some(wait) = wait_job
        && operation != op::JOB_STATUS
        && result["status"] == "running"
    {
        match daemon_result(
            op::JOB_STATUS,
            project,
            json!({
                "jobId": result["jobId"], "waitSeconds": wait,
            }),
            false,
            bridge,
        ) {
            Ok(status) => result = status,
            Err(error) => result["waitError"] = json!(format!("{error:#}")),
        }
    }
    if result["status"] == "running"
        && wait_job.is_some_and(|wait| wait > 0.0)
        && let Some(id) = result["jobId"].as_str()
    {
        result["next"] = json!(format!("rbx js {id} --wait-seconds 120"));
    }
    if matches!(result["status"].as_str(), Some("failed" | "cancelled")) {
        result["ok"] = json!(false);
        print_json_output(&result, false)?;
        return Err(crate::app::output::ReportedFailure.into());
    }
    print_json_output(&result, false)
}

pub(crate) fn asset_insert_command(
    args: AssetInsertArgs,
    project: Option<&Path>,
) -> anyhow::Result<()> {
    let bridge = args.bridge;
    creator_command(
        op::ASSET_INSERT,
        project,
        json!({
            "assetId": args.asset_id.get(),
            "parentPath": args.parent,
            "name": args.name,
            "assetType": args.asset_type,
        }),
        Some(&bridge),
        args.wait_job,
    )
}

fn model_size(value: &str) -> anyhow::Result<[f64; 3]> {
    let values = value
        .split([',', 'x', 'X'])
        .map(str::trim)
        .map(str::parse::<f64>)
        .collect::<Result<Vec<_>, _>>()?;
    let [x, y, z] = values.as_slice() else {
        anyhow::bail!("Model size must contain three numbers: X,Y,Z");
    };
    if !x.is_finite() || !y.is_finite() || !z.is_finite() {
        anyhow::bail!("Model size must contain finite numbers");
    }
    Ok([*x, *y, *z])
}

pub(crate) fn generate_model_command(
    args: GenerateModelArgs,
    project: Option<&Path>,
) -> anyhow::Result<()> {
    if args.prompt.as_deref().is_none_or(str::is_empty) && args.image_asset_id.is_none() {
        anyhow::bail!("Provide a prompt, --image-asset-id, or both");
    }
    if let Some(max_triangles) = args.max_triangles
        && !(12..=20_000).contains(&max_triangles)
    {
        anyhow::bail!("--max-triangles must be from 12 through 20000");
    }
    let bridge = args.bridge;
    creator_command(
        op::GENERATE_MODEL,
        project,
        json!({
            "prompt": args.prompt,
            "imageAssetId": args.image_asset_id.map(|id| id.get()),
            "parentPath": args.parent,
            "name": args.name,
            "size": args.size.as_deref().map(model_size).transpose()?,
            "maxTriangles": args.max_triangles,
            "generateTextures": args.generate_textures,
            "parts": args.parts,
            "segmentation": args.segmentation,
            "anchored": args.unanchored.then_some(false),
        }),
        Some(&bridge),
        args.wait_job,
    )
}

pub(crate) fn job_status_command(
    args: JobStatusArgs,
    project: Option<&Path>,
) -> anyhow::Result<()> {
    creator_command(
        op::JOB_STATUS,
        project,
        json!({
            "jobId": args.job_id,
            "waitSeconds": args.wait_seconds,
        }),
        None,
        Some(args.wait_seconds),
    )
}

fn script_roots(project: Option<&Path>) -> anyhow::Result<(PathBuf, PathBuf)> {
    let loaded = config::load_project(project, None)?;
    let source = loaded.root.join(&loaded.project.source_root);
    Ok((loaded.root, source))
}

fn print_script_hits(result: Result<Value, Failure>) -> anyhow::Result<()> {
    let value = result.map_err(|failure| anyhow::anyhow!(failure.0.m))?;
    let text = script_hits_text(&value);
    crate::app::output::emit_global_output(&value, &text)
}

const HIT_TEXT_LIMIT: usize = 240;

fn items<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
}

/// One hit as a `LINE: text` line, or a context line around a hit as
/// `LINE- text`, without the indentation and with a long line cut short.
/// `range` stands in for the line number of a hit on the first line of the
/// function it gives the lines of: `FIRST-LAST: text`.
fn push_hit_line(text: &mut String, hit: &Value, range: Option<&str>) {
    let line = hit["text"].as_str().unwrap_or_default().trim();
    let mark = if hit["context"] == json!(true) {
        '-'
    } else {
        ':'
    };
    match range {
        Some(range) => text.push_str(&format!("{range}{mark} ")),
        None => text.push_str(&format!("{}{mark} ", hit["line"])),
    }
    match line.char_indices().nth(HIT_TEXT_LIMIT) {
        Some((cut, _)) => {
            text.push_str(&line[..cut]);
            text.push('\u{2026}');
        }
        None => text.push_str(line),
    }
    text.push('\n');
}

/// One function of a `--fn` grep: a `FIRST-LAST name` line, then its source,
/// or its hit lines, with the lines around them for a long function, when
/// they come in place of the source; returns the number of lines after the
/// first.
fn push_function(text: &mut String, function: &Value) -> u64 {
    text.push_str(&format!(
        "{}-{} {}\n",
        function["startLine"],
        function["endLine"],
        function["name"].as_str().unwrap_or_default()
    ));
    if let Some(source) = function.get("source").and_then(Value::as_str) {
        text.push_str(source);
        text.push('\n');
        return source.split('\n').count() as u64;
    }
    let hits = items(function, "hits");
    for hit in hits {
        push_hit_line(text, hit, None);
    }
    hits.len() as u64
}

/// One line of a grep whose `around` is the function it is the first shown
/// line of: a `FIRST-LAST name` line and then the line, or for a hit on the
/// function's own first line, which names it, the hit as `FIRST-LAST: text`.
fn push_enclosed_line(text: &mut String, hit: &Value, around: Option<&Value>) {
    let Some(function) = around else {
        return push_hit_line(text, hit, None);
    };
    let range = format!("{}-{}", function["startLine"], function["endLine"]);
    if hit["context"] != json!(true) && hit["line"] == function["startLine"] {
        return push_hit_line(text, hit, Some(&range));
    }
    text.push_str(&format!(
        "{range} {}\n",
        function["name"].as_str().unwrap_or_default()
    ));
    push_hit_line(text, hit, None);
}

/// The lines under one script's path: the parse error of a script whose
/// functions could not be read, then its functions and hits in line order,
/// the hits of a function under the lines and name of that function; returns
/// the number of source and hit lines.
fn push_script_lines(text: &mut String, result: &Value) -> u64 {
    if let Some(error) = result.get("parseError").and_then(Value::as_str) {
        text.push_str(&format!("does not parse ({error}); matching lines:\n"));
    }
    let mut lines = 0;
    let mut counted = None;
    let mut functions = items(result, "functions").iter().peekable();
    let mut enclosing = items(result, "enclosing").iter().peekable();
    for hit in items(result, "hits") {
        let line = hit["line"].as_u64();
        while let Some(function) = functions.next_if(|next| next["startLine"].as_u64() < line) {
            lines += push_function(text, function);
        }
        let around = enclosing.next_if(|next| next["startLine"].as_u64() <= line);
        push_enclosed_line(text, hit, around);
        if hit["context"] != json!(true) && counted != line {
            lines += 1;
            counted = line;
        }
    }
    for function in functions {
        lines += push_function(text, function);
    }
    lines
}

/// A script's row: its path, then where the result carries them its number
/// of matching lines and its length, `path 3/210 lines`.
fn push_script_row(text: &mut String, result: &Value) {
    text.push_str(result["path"].as_str().unwrap_or_default());
    match (result.get("count"), result.get("lines")) {
        (Some(count), Some(lines)) => text.push_str(&format!(" {count}/{lines} lines")),
        (Some(count), None) => text.push_str(&format!(" {count}")),
        (None, Some(lines)) => text.push_str(&format!(" {lines} lines")),
        (None, None) => {}
    }
    text.push('\n');
}

/// The last line of a search whose rows are not all of its matches: how many
/// of them are shown, as a range of the matching lines after `--offset`.
fn shown_line(value: &Value, scripts: usize, lines: u64) -> Option<String> {
    let truncated = value["truncated"] == json!(true);
    let more = if truncated { "; -l N shows more" } else { "" };
    let total_lines = value.get("totalLines").unwrap_or(&value["totalMatches"]);
    let total_lines = total_lines.as_u64().unwrap_or(0);
    let offset = value.get("offset").and_then(Value::as_u64);
    if let Some(offset) = offset.filter(|_| total_lines > 0) {
        return Some(match lines {
            0 => format!("--offset {offset} skips all {total_lines} matching lines"),
            _ => format!(
                "{}-{} of {total_lines} lines shown{more}",
                offset + 1,
                offset + lines
            ),
        });
    }
    let (shown, total, unit) = match value.get("totalFiles") {
        Some(total) => (scripts as u64, total.as_u64().unwrap_or(0), "scripts"),
        None => (lines, total_lines, "lines"),
    };
    truncated.then(|| format!("{shown} of {total} {unit} shown{more}"))
}

/// Search hits as text: each script's path on its own line, for a grep
/// followed by its hits as `LINE: text` without the indentation and with a
/// long line cut short, and a last line when the limit or `--offset` left
/// hits out. A script search names the scripts and their lengths; `rbx sg`
/// shows the lines, the hits inside a function under a `FIRST-LAST name` line
/// (a hit on the function's own first line as `FIRST-LAST: text` instead),
/// with `--count` each script's path, its number of matching lines and its
/// length, and with `--fn` each function that holds a hit as a `FIRST-LAST
/// name` line and its source (its hit lines when they come in place of the
/// source), in line order with the hits outside every function. A `note`
/// comes first, alone when nothing matched.
pub(super) fn script_hits_text(value: &Value) -> String {
    let results = items(value, "results");
    let note = value.get("note").and_then(Value::as_str);
    let mut text = String::new();
    let mut lines = 0u64;
    for result in results {
        push_script_row(&mut text, result);
        lines += push_script_lines(&mut text, result);
    }
    if let Some(shown) = shown_line(value, results.len(), lines) {
        text.push_str(&shown);
        text.push('\n');
    }
    let by_variable = items(value, "byVariable");
    if !by_variable.is_empty() {
        text.push_str("these scripts require what a variable holds, which may be one of them:\n");
    }
    for result in by_variable {
        push_script_row(&mut text, result);
        push_script_lines(&mut text, result);
    }
    text.truncate(text.trim_end().len());
    match (note, text.is_empty()) {
        (Some(note), true) => note.to_string(),
        (Some(note), false) => format!("{note}\n{text}"),
        (None, true) => "no matches".to_string(),
        (None, false) => text,
    }
}

pub(crate) fn script_search_command(
    args: ScriptSearchArgs,
    project: Option<&Path>,
) -> anyhow::Result<()> {
    let (root, source) = script_roots(project)?;
    print_script_hits(script_search_at(
        &root,
        &source,
        &json!({ "keywords": args.keywords(), "limit": args.limit }),
        crate::app::output::compact_text_output(),
    ))
}

/// The result of a literal query that holds `|` and matched nothing, after it
/// ran again as a regular expression: those matches under a first line that
/// says so, or the note that neither reading matched.
fn retried_as_pattern(literal: Value, pattern: Result<Value, Failure>) -> Value {
    let (mut value, note) = match pattern {
        Ok(matched) if matched["totalMatches"] != json!(0) => {
            (matched, "no literal match; as a pattern (-E):")
        }
        Ok(_) => (literal, "no matches, also none as a pattern (-E)"),
        Err(_) => return literal,
    };
    value["note"] = json!(note);
    value
}

pub(crate) fn script_grep_command(
    args: ScriptGrepArgs,
    project: Option<&Path>,
) -> anyhow::Result<()> {
    let (root, source) = script_roots(project)?;
    if args.requires.is_some() || args.unrequired {
        return print_script_hits(super::requires::search(&root, &source, &args));
    }
    let scope = args.scope.iter().chain(&args.paths).collect::<Vec<_>>();
    let request = json!({
        "query": args.query.unwrap_or_default(),
        "caseInsensitive": args.case_insensitive,
        "regex": args.regex,
        "count": args.count,
        "context": args.context,
        "beforeContext": args.before_context,
        "afterContext": args.after_context,
        "scope": scope,
        "limit": args.limit,
        "fn": args.functions && !args.count,
        "body": args.body && !args.count,
        "offset": args.offset,
        "not": args.not,
        "onlyMatching": args.only_matching,
    });
    let text = crate::app::output::compact_text_output();
    print_script_hits(script_grep_printed(&root, &source, request, text))
}

/// The grep a command line prints. In text mode a query that holds `|` and
/// matches nothing runs again with it as the regular expression's "or", as
/// `grep` spells it (`a\|b`) too, and the result says so in its `note`.
fn script_grep_printed(
    root: &Path,
    source: &Path,
    mut request: Value,
    text: bool,
) -> Result<Value, Failure> {
    let literal = script_grep_shaped(root, source, &request, text)?;
    let query = request["query"].as_str().unwrap_or_default();
    let pattern = query.replace("\\|", "|");
    let read_so = request["regex"] == json!(true) && pattern == query;
    let unmatched = literal["totalMatches"] == json!(0);
    if !text || !pattern.contains('|') || !unmatched || read_so {
        return Ok(literal);
    }
    request["query"] = json!(pattern);
    request["regex"] = json!(true);
    let pattern = script_grep_shaped(root, source, &request, text);
    Ok(retried_as_pattern(literal, pattern))
}

/// The first line of a long script that prints as its outline in place of its
/// source: its length, why its functions cannot be listed where it does not
/// parse, and how to read it.
fn outline_only_line(value: &Value) -> String {
    let total = &value["totalLines"];
    match value.get("parseError").and_then(Value::as_str) {
        Some(error) => format!(
            "{total} lines, does not parse ({error}): FILE:A-B reads a part, --all everything\n"
        ),
        None => format!(
            "{total} lines, outline only: sr FILE:A-B or FILE:NAME reads a part, --all everything\n"
        ),
    }
}

/// A script read as text: a line range as `FIRST-LAST/TOTAL` and its source,
/// an outline as `TOTAL lines` and one `FIRST-LAST name(params)` line per
/// function, indented one space per enclosing function, and functions read by
/// name each as `FIRST-LAST/TOTAL name` and its source. The outline that
/// stands in for a long script's source says so in its first line.
fn script_read_text(value: &Value) -> String {
    if let Some(error) = value["error"].as_str() {
        return error.to_owned();
    }
    let total = &value["totalLines"];
    if let Some(source) = value.get("source").and_then(Value::as_str) {
        return format!(
            "{}-{}/{total}\n{source}",
            value["startLine"], value["endLine"]
        );
    }
    let functions = items(value, "functions");
    let mut text = String::new();
    if let Some(instead) = value.get("instead").and_then(Value::as_str) {
        text.push_str(&format!("{instead}\n"));
    } else if value["outlineOnly"] == json!(true) {
        text.push_str(&outline_only_line(value));
    } else if functions
        .iter()
        .all(|function| function.get("source").is_none())
    {
        text.push_str(&format!("{total} lines\n"));
    }
    for function in functions {
        let range = format!("{}-{}", function["startLine"], function["endLine"]);
        let name = function["name"].as_str().unwrap_or_default();
        match function.get("source").and_then(Value::as_str) {
            Some(source) => text.push_str(&format!("{range}/{total} {name}\n{source}\n")),
            None => {
                let depth = function["depth"].as_u64().unwrap_or(0) as usize;
                let parameters = items(function, "parameters")
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ");
                text.push_str(&format!(
                    "{}{range} {name}({parameters})\n",
                    " ".repeat(depth)
                ));
            }
        }
    }
    text.truncate(text.trim_end_matches('\n').len());
    text
}

/// One read of several as text: a `== path FIRST-LAST` line and the source,
/// or a `== path` line and the outline or the functions read by name.
fn script_block_text(value: &Value) -> String {
    let path = value["path"].as_str().unwrap_or_default();
    match value.get("source").and_then(Value::as_str) {
        Some(source) => format!(
            "== {path} {}-{}\n{source}",
            value["startLine"], value["endLine"]
        ),
        None => format!("== {path}\n{}", script_read_text(value)),
    }
}

/// One line range of a read target: `A-B`, `A-` (through the last line) or
/// `A` (that line alone), also written `A:B` and `L1-L9`.
fn line_range(text: &str) -> Option<(usize, Option<usize>)> {
    let line = |text: &str| text.trim_start_matches('L').parse::<usize>().ok();
    Some(match text.split_once(['-', ':']) {
        Some((first, "")) => (line(first)?, None),
        Some((first, last)) => (line(first)?, Some(line(last)?)),
        None => (line(text)?, Some(line(text)?)),
    })
}

type LineRanges = Vec<(usize, Option<usize>)>;

/// A read target split into its path and the line ranges or the function
/// names after its first `:` that is not a drive's, separated by commas.
fn split_target(target: &str) -> (&str, LineRanges, Vec<&str>) {
    let parts = target
        .match_indices(':')
        .map(|(at, _)| (&target[..at], &target[at + 1..]))
        .find(|(_, suffix)| !suffix.starts_with(['/', '\\']))
        .filter(|(path, suffix)| !path.is_empty() && !suffix.is_empty());
    let Some((path, suffix)) = parts else {
        return (target, Vec::new(), Vec::new());
    };
    match suffix.split(',').map(line_range).collect::<Option<_>>() {
        Some(ranges) => (path, ranges, Vec::new()),
        None => (path, Vec::new(), suffix.split(',').collect()),
    }
}

/// The reads a command line asks for, in order: one per line range of each
/// target, after the target's outline where `--outline` comes with ranges,
/// and one for a target without lines, which takes `--start-line` and
/// `--end-line`, and the functions named after it with those of `--fn`.
fn read_requests(args: &ScriptReadArgs) -> anyhow::Result<Vec<Value>> {
    let mut requests = Vec::new();
    for target in &args.targets {
        let (path, ranges, named) = split_target(target);
        if (named.iter()).any(|name| name.starts_with(|first: char| first.is_ascii_digit())) {
            anyhow::bail!("{target} names no lines; a range is {path}:120-130 or {path}:120-");
        }
        if ranges.is_empty() {
            let functions = args.functions.iter().map(String::as_str);
            requests.push(json!({
                "path": path,
                "startLine": args.start_line,
                "endLine": args.end_line,
                "outline": args.outline,
                "fn": functions.chain(named).collect::<Vec<_>>(),
            }));
            continue;
        }
        if args.start_line.is_some() || args.end_line.is_some() {
            anyhow::bail!(
                "{target} names its lines; give them there or with --start-line/--end-line, not both"
            );
        }
        if args.outline {
            requests.push(json!({ "path": path, "outline": true }));
        }
        for (first, last) in ranges {
            requests.push(json!({
                "path": path,
                "startLine": first,
                "endLine": last,
                "fn": args.functions,
            }));
        }
    }
    Ok(requests)
}

/// One read for each script that goes by the name `request` reads, where up
/// to three share it and none is chosen by a function: a range leaves out the
/// scripts that end before it.
fn same_named(mapping: &ScriptMapping, request: &Value) -> Vec<Value> {
    let name = request["path"].as_str().unwrap_or_default();
    let by_function = request["fn"].as_array().is_some_and(|fns| !fns.is_empty());
    let shared = scripts_by_name(mapping.root, mapping.source, name);
    if by_function || shared.len() < 2 || shared.len() > NAMED_SCRIPTS_READ {
        return Vec::new();
    }
    let first = request["startLine"].as_u64().unwrap_or(1);
    let reaches = |path: &&PathBuf| {
        fs::read_to_string(path).is_ok_and(|source| source.lines().count() as u64 >= first)
    };
    let long_enough = shared.iter().filter(reaches).collect::<Vec<_>>();
    let read = if long_enough.is_empty() {
        shared.iter().collect()
    } else {
        long_enough
    };
    read.into_iter()
        .map(|path| {
            let mut request = request.clone();
            request["path"] = json!(relative(mapping.root, path));
            request
        })
        .collect()
}

pub(crate) fn script_read_command(
    args: ScriptReadArgs,
    project: Option<&Path>,
) -> anyhow::Result<()> {
    let (root, source) = script_roots(project)?;
    let mapping = ScriptMapping::new(&root, &source);
    let outline_from =
        (crate::app::output::compact_text_output() && !args.all).then_some(OUTLINE_FROM_LINES);
    let requests = read_requests(&args)?;
    let mut values = Vec::with_capacity(requests.len());
    let mut failed = false;
    for request in &requests {
        match script_read_with(&mapping, request, outline_from) {
            Ok(value) => values.push(value),
            Err(error) => {
                let shared = same_named(&mapping, request);
                if !shared.is_empty() {
                    for request in &shared {
                        let read = script_read_with(&mapping, request, outline_from);
                        values.push(read.map_err(|error| anyhow::anyhow!("{}", error.0.m))?);
                    }
                    continue;
                }
                if requests.len() == 1 {
                    anyhow::bail!("{}", error.0.m);
                }
                failed = true;
                values.push(json!({"path": request["path"], "error": error.0.m}));
            }
        }
    }
    if let [value] = values.as_slice() {
        return crate::app::output::emit_global_output(value, &script_read_text(value));
    }
    let text = values
        .iter()
        .map(script_block_text)
        .collect::<Vec<_>>()
        .join("\n");
    crate::app::output::emit_global_output(&json!({ "scripts": values }), &text)?;
    if failed {
        return Err(crate::app::output::ReportedFailure.into());
    }
    Ok(())
}

pub(super) fn failure(message: impl Into<String>, next: &str) -> Failure {
    Failure::new("bad_req", message.into(), false, next)
}

pub(super) fn has_script_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| matches!(extension, "lua" | "luau"))
}

pub(crate) fn script_files(source: &Path) -> Vec<PathBuf> {
    let mut paths = WalkDir::new(source)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file())
        .map(walkdir::DirEntry::into_path)
        .filter(|path| has_script_extension(path))
        .collect::<Vec<_>>();
    paths.sort();
    paths
}

/// The name a script file goes by without its folder: its file name without
/// the role suffix and the extension (`Shop` for `Shop.server.luau`), and for
/// an `init` file the name of its folder.
fn script_name(path: &Path, naming: &config::ProjectScriptNaming) -> Option<String> {
    let file_name = path.file_name()?.to_str()?;
    match crate::editor::paths::infer_source_script(file_name, naming) {
        Some((_, Some(name), _)) => Some(name),
        Some((_, None, _)) => Some(path.parent()?.file_name()?.to_str()?.to_string()),
        None => Some(path.file_stem()?.to_str()?.to_string()),
    }
}

/// The role suffixes and extensions the project at `root` names its script
/// files with; the default ones where no project file is there.
fn script_naming(root: &Path) -> config::ProjectScriptNaming {
    let same_folder = |found: &Path| {
        canonical_path(found).is_ok_and(|found| canonical_path(root).ok() == Some(found))
    };
    config::try_load_project(None, Some(root))
        .ok()
        .flatten()
        .filter(|loaded| same_folder(&loaded.root))
        .map(|loaded| config::project_script_naming(&loaded.project))
        .unwrap_or_default()
}

const NAMED_SCRIPTS_LISTED: usize = 6;
const NAMED_SCRIPTS_READ: usize = 3;

/// The names of a path with `/` or, `dotted`, also `.` between them, in lower
/// case where it is read in `any_case`.
fn path_names(path: &str, dotted: bool, any_case: bool) -> Vec<String> {
    let parts = path.split(|ch| ch == '/' || dotted && ch == '.');
    parts
        .map(|part| match any_case {
            true => part.to_lowercase(),
            false => part.to_string(),
        })
        .collect()
}

/// What `name` reaches first, read as it is written, with dots between its
/// folders, and then both ways in any letter case.
fn first_reading<T>(name: &str, mut found: impl FnMut(&[String], bool) -> Vec<T>) -> Vec<T> {
    for (dotted, any_case) in [(false, false), (true, false), (false, true), (true, true)] {
        let found = found(&path_names(name, dotted, any_case), any_case);
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

/// The script files that go by `name`, with or without the last folders it
/// lies in (`Shop`, `Ui/Shop`, `Ui.Shop`, `ServerScriptService/Services/Shop`).
/// A script that shares its name with one beside it has a number in its
/// file's name (`Shop_2`) and goes by its own name as well.
fn scripts_by_name(root: &Path, source: &Path, name: &str) -> Vec<PathBuf> {
    let naming = script_naming(root);
    let files = script_files(source);
    let mapping = ScriptMapping::new(root, source);
    let asked = name.to_lowercase();
    let own_name = |path: &Path, file: &str| {
        let (own, number) = file.rsplit_once('_')?;
        if number.parse::<usize>().is_err() || !asked.ends_with(&own.to_lowercase()) {
            return None;
        }
        let mapped = mapped_name(mapping.built().ok()?, &relative(root, path)) == Some(own);
        mapped.then(|| own.to_string())
    };
    let named = files.iter().filter_map(|path| {
        let file = path.file_name()?.to_str()?;
        let script = crate::editor::paths::infer_source_script(file, &naming);
        let of_folder = matches!(script, Some((_, None, _)));
        let holder = path.ancestors().nth(if of_folder { 2 } else { 1 })?;
        let name = script_name(path, &naming)?;
        let names = [own_name(path, &name), Some(name)].into_iter().flatten();
        let holder = relative(root, holder);
        Some(names.map(move |name| (path, format!("{holder}/{name}"))))
    });
    let named = named.flatten().collect::<Vec<_>>();
    first_reading(&scope_prefix(name), |wanted, any_case| {
        let goes_by = |path: &str| {
            let names = path_names(path, false, any_case);
            wanted.iter().all(|name| !name.is_empty()) && names.ends_with(wanted)
        };
        let found = named.iter().filter(|(_, path)| goes_by(path));
        found.map(|(path, _)| (*path).clone()).collect()
    })
}

/// The folders under `source` that `name` is the end of, as project paths.
fn folders_by_name(root: &Path, source: &Path, name: &str) -> Vec<String> {
    let folders = WalkDir::new(source).into_iter().filter_map(Result::ok);
    let folders = folders.filter(|entry| entry.file_type().is_dir());
    let folders = folders.map(|entry| relative(root, entry.path()));
    let folders = folders.collect::<Vec<_>>();
    first_reading(name, |wanted, any_case| {
        let goes_by = |path: &&String| path_names(path, false, any_case).ends_with(wanted);
        folders.iter().filter(goes_by).cloned().collect()
    })
}

/// The names nearest to one no script goes by, as the end of an error.
fn nearest_scripts(root: &Path, source: &Path, name: &str) -> String {
    let naming = script_naming(root);
    let files = script_files(source);
    let names = files.iter().filter_map(|path| script_name(path, &naming));
    let names = names.collect::<Vec<_>>();
    let wanted = name.rsplit(['/', '\\', '.']).next().unwrap_or(name);
    let nearest = crate::bytecode::closest_property_names(wanted, names.iter().map(String::as_str));
    match nearest.as_slice() {
        [] => String::new(),
        nearest => format!("; nearest: {}", nearest.join(", ")),
    }
}

/// The one script file under `source` that goes by `name`. No script by that
/// name is `None`; a name several scripts share is an error that lists their
/// paths.
pub(crate) fn script_by_name(
    root: &Path,
    source: &Path,
    name: &str,
    command: &str,
) -> Result<Option<PathBuf>, String> {
    let mut named = scripts_by_name(root, source, name);
    if named.len() < 2 {
        return Ok(named.pop());
    }
    let mut listed = named
        .iter()
        .take(NAMED_SCRIPTS_LISTED)
        .map(|path| {
            if command != "sr" {
                let file = path.to_string_lossy().replace('\\', "/");
                let argument = if file.contains(' ') {
                    format!("\"{file}\"")
                } else {
                    file
                };
                return format!("rbx {command} {argument}");
            }
            let suffix = path
                .ancestors()
                .skip(2)
                .filter_map(|dir| path.strip_prefix(dir).ok())
                .find(|suffix| named.iter().filter(|p| p.ends_with(suffix)).count() == 1);
            let name = relative(root, path);
            match suffix {
                Some(s) if s.components().count() < Path::new(&name).components().count() => {
                    format!("{name} (rbx sr {})", s.to_string_lossy().replace('\\', "/"))
                }
                _ => name,
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    if named.len() > NAMED_SCRIPTS_LISTED {
        listed.push_str(&format!(" and {} more", named.len() - NAMED_SCRIPTS_LISTED));
    }
    Err(format!(
        "{name} names {} scripts: {listed}; pass one by its path",
        named.len()
    ))
}

/// The script files and folders `rbx ck` means by something that is no path
/// from the working directory, in the project found from there or given with
/// `--project`: a script or a folder by the end of its path, or an instance
/// path with every script below it.
pub(crate) fn project_scripts_named(
    project: Option<&Path>,
    name: &str,
) -> anyhow::Result<Vec<PathBuf>> {
    let (root, source) = script_roots(project)?;
    if let Some(path) = script_by_name(&root, &source, name, "ck").map_err(anyhow::Error::msg)? {
        return Ok(vec![path]);
    }
    let mapping = ScriptMapping::new(&root, &source);
    let places = named_places(&mapping, name).map_err(|failure| anyhow::anyhow!(failure.0.m))?;
    if places.is_empty() {
        anyhow::bail!(
            "No file, folder or script is named {name}, and no script lies below an instance at that path{}",
            nearest_scripts(&root, &source, name)
        );
    }
    Ok(places.into_iter().map(|place| root.join(place)).collect())
}

pub(super) fn read_script(path: &Path, next: &str) -> Result<String, Failure> {
    let metadata = fs::metadata(path).map_err(|error| {
        failure(
            format!("Failed to inspect {}: {error}", path.display()),
            next,
        )
    })?;
    if metadata.len() > MAX_SCRIPT_BYTES {
        return Err(failure(
            format!("{} exceeds the 2 MiB script limit", path.display()),
            next,
        ));
    }
    fs::read_to_string(path)
        .map_err(|error| failure(format!("Failed to read {}: {error}", path.display()), next))
}

pub(crate) fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn keywords(value: &Value) -> Option<Vec<String>> {
    let values = if let Some(text) = value.as_str() {
        text.split(',').map(str::trim).map(str::to_string).collect()
    } else {
        value
            .as_array()?
            .iter()
            .map(|value| value.as_str().map(str::trim).map(str::to_string))
            .collect::<Option<Vec<_>>>()?
    };
    Some(
        values
            .into_iter()
            .filter(|value| !value.is_empty())
            .collect(),
    )
}

/// The scripts that hold every keyword, each with its first matching lines;
/// those that hold them in their name come first.
/// A result made for `text` also carries each script's number of `lines`.
fn script_search_at(
    root: &Path,
    source: &Path,
    parameters: &Value,
    text: bool,
) -> Result<Value, Failure> {
    let request: ScriptSearch = serde_json::from_value(parameters.clone()).map_err(|error| {
        failure(
            format!("Invalid script-search payload: {error}"),
            "script-search",
        )
    })?;
    let needles = keywords(&request.keywords)
        .filter(|keywords| !keywords.is_empty())
        .ok_or_else(|| {
            failure(
                "script-search requires one or more keywords",
                "script-search",
            )
        })?
        .into_iter()
        .map(|keyword| keyword.to_ascii_lowercase())
        .collect::<Vec<_>>();
    let limit = request.limit.unwrap_or(25).clamp(1, 100);
    let naming = script_naming(root);
    let mut found = Vec::new();
    for path in script_files(source) {
        let source = read_script(&path, "script-search")?;
        let name = script_name(&path, &naming).unwrap_or_default();
        let name = name.to_ascii_lowercase();
        let relative = relative(root, &path);
        let searchable = format!("{relative}\n{source}").to_ascii_lowercase();
        if needles.iter().all(|needle| searchable.contains(needle)) {
            let lines = source
                .lines()
                .enumerate()
                .filter(|(_, line)| {
                    let line = line.to_ascii_lowercase();
                    needles.iter().any(|needle| line.contains(needle))
                })
                .take(5)
                .map(|(index, line)| json!({ "line": index + 1, "text": line }))
                .collect::<Vec<_>>();
            let mut result = json!({ "path": relative, "matches": lines });
            if text {
                result["lines"] = json!(source.lines().count());
            }
            let in_name = needles.iter().all(|needle| name.contains(needle));
            found.push((!in_name, result));
        }
    }
    found.sort_by_key(|(elsewhere, _)| *elsewhere);
    let total_matches = found.len();
    let results = found.into_iter().take(limit).map(|(_, result)| result);
    let results = results.collect::<Vec<_>>();
    let truncated = results.len() < total_matches;
    let mut result = json!({ "results": results, "totalFiles": total_matches });
    if truncated {
        result["truncated"] = json!(true);
    }
    Ok(result)
}

pub(crate) fn script_search(context: &BoundContext, parameters: &Value) -> Result<Value, Failure> {
    script_search_at(
        Path::new(&context.root),
        Path::new(&context.source),
        parameters,
        false,
    )
}

fn resolve_script(root: &Path, requested: &str, next: &str) -> Result<PathBuf, Failure> {
    let path = PathBuf::from(requested);
    let path = if path.is_absolute() {
        path
    } else {
        root.join(path)
    };
    let path = canonical_path(&path).map_err(|error| {
        failure(
            format!("Failed to resolve {}: {error}", path.display()),
            next,
        )
    })?;
    let root = canonical_path(root)
        .map_err(|error| failure(format!("Failed to resolve project root: {error}"), "bind"))?;
    if !path.starts_with(root) || !has_script_extension(&path) {
        return Err(failure(
            "Script path must be a .lua or .luau file inside the bound project",
            next,
        ));
    }
    Ok(path)
}

/// Adds every instance at the dotted path `rest` below `node` to `instances`.
/// A name may hold dots, so every child whose name starts the rest of the
/// path is followed, and `Name[2]` is the second child of that name.
fn mapped_instances<'a>(
    node: &'a SourcemapNode,
    rest: &str,
    instances: &mut Vec<&'a SourcemapNode>,
) {
    for (index, child) in node.children.iter().enumerate() {
        let Some(mut tail) = rest.strip_prefix(child.name.as_str()) else {
            continue;
        };
        let ordinal = (tail.strip_prefix('[')).and_then(|tail| tail.split_once(']'));
        if let Some((ordinal, after)) = ordinal {
            let alike = node.children[..=index].iter();
            let alike = alike.filter(|other| other.name == child.name).count();
            if ordinal.parse() != Ok(alike) {
                continue;
            }
            tail = after;
        }
        if tail.is_empty() {
            instances.push(child);
        } else if let Some(tail) = tail.strip_prefix('.') {
            mapped_instances(child, tail, instances);
        }
    }
}

/// The name of the instance the sourcemap gives `file` to.
fn mapped_name<'a>(node: &'a SourcemapNode, file: &str) -> Option<&'a str> {
    if node.file_paths.iter().any(|path| path == file) {
        return Some(&node.name);
    }
    (node.children.iter()).find_map(|child| mapped_name(child, file))
}

/// Adds the files of an instance and of every instance below it to `files`.
fn tree_files<'a>(node: &'a SourcemapNode, files: &mut Vec<&'a str>) {
    files.extend(node.file_paths.iter().map(String::as_str));
    for child in &node.children {
        tree_files(child, files);
    }
}

/// The file the sourcemap maps the script at an instance path to. A path
/// that names no instance, an instance without a script file, or several
/// script files is an error.
fn mapped_script<'a>(sourcemap: &'a SourcemapNode, requested: &str) -> Result<&'a str, Failure> {
    let mut instances = Vec::new();
    let path = requested.strip_prefix("game.").unwrap_or(requested);
    mapped_instances(sourcemap, path, &mut instances);
    let files: Vec<&str> = instances
        .iter()
        .flat_map(|instance| instance.file_paths.iter().map(String::as_str))
        .collect();
    let message = match files.as_slice() {
        [file] => return Ok(*file),
        [] if instances.is_empty() => format!(
            "No script at {requested}: it is not a file or a script's name, and the project has no instance at that path"
        ),
        [] => format!("{requested} has no script file in the project"),
        _ => format!(
            "{requested} names {} script files: {}; pass one of them",
            files.len(),
            files.join(", ")
        ),
    };
    Err(failure(message, "script-read"))
}

/// The project's script mapping for one command: the sourcemap on disk, and
/// the one built from the stores and source files, which answers when the one
/// on disk is missing or does not lead to a script file.
pub(super) struct ScriptMapping<'a> {
    root: &'a Path,
    source: &'a Path,
    saved: OnceCell<Option<SourcemapNode>>,
    built: OnceCell<SourcemapNode>,
}

fn loaded_once<T>(
    cell: &OnceCell<T>,
    load: impl FnOnce() -> anyhow::Result<T>,
) -> Result<&T, Failure> {
    if let Some(value) = cell.get() {
        return Ok(value);
    }
    let value = load().map_err(|error| {
        failure(
            format!("Failed to load the project's sourcemap: {error:#}"),
            "script-read",
        )
    })?;
    Ok(cell.get_or_init(|| value))
}

impl<'a> ScriptMapping<'a> {
    pub(super) fn new(root: &'a Path, source: &'a Path) -> Self {
        Self {
            root,
            source,
            saved: OnceCell::new(),
            built: OnceCell::new(),
        }
    }

    /// Whether the project places files in the tree itself (tree nodes with
    /// a path, or mounts), which can put a script at the top of the place
    /// under a name its file does not have.
    fn maps_its_own_tree(&self) -> bool {
        config::try_load_project(None, Some(self.root))
            .ok()
            .flatten()
            .filter(|loaded| loaded.root == self.root)
            .is_some_and(|loaded| {
                !loaded.project.mounts.is_empty()
                    || config::project_tree_nodes(&loaded.project.tree)
                        .iter()
                        .any(|(_, node)| node.path.is_some())
            })
    }

    /// The file of the script at an instance path.
    fn file(&self, requested: &str) -> Result<&str, Failure> {
        let saved = loaded_once(&self.saved, || load_existing_sourcemap_root(self.root))?;
        if let Some(saved) = saved
            && let Ok(file) = mapped_script(saved, requested)
            && self.root.join(file).is_file()
        {
            return Ok(file);
        }
        mapped_script(self.built()?, requested)
    }

    pub(super) fn built(&self) -> Result<&SourcemapNode, Failure> {
        loaded_once(&self.built, || {
            let loaded = config::try_load_project(None, Some(self.root))?
                .filter(|loaded| loaded.root == self.root);
            build_project_sourcemap_with_loaded(self.root, loaded.as_ref())
        })
    }

    /// The script files of the instance at an instance path and of every
    /// instance below it. They come from the mapping built now: a sourcemap
    /// on disk can predate a script, and a search that skips one reads as no
    /// match.
    fn scripts_below(&self, requested: &str) -> Result<Vec<&str>, Failure> {
        let path = requested.strip_prefix("game.").unwrap_or(requested);
        let mut instances = Vec::new();
        mapped_instances(self.built()?, path, &mut instances);
        let mut files = Vec::new();
        for instance in instances {
            tree_files(instance, &mut files);
        }
        files.retain(|file| has_script_extension(Path::new(file)));
        Ok(files)
    }
}

/// The one script file whose project path ends with `requested`, for a file
/// named without its folders (`DataHandler.server.luau`, `Touch/init.luau`).
/// Several such files are an error that lists them.
fn script_by_path_end(
    root: &Path,
    source: &Path,
    requested: &str,
) -> Result<Option<String>, Failure> {
    let wanted = scope_prefix(requested);
    let mut ending = script_files(source)
        .iter()
        .map(|path| relative(root, path))
        .filter(|path| {
            path.strip_suffix(wanted.as_str())
                .is_some_and(|folders| folders.is_empty() || folders.ends_with('/'))
        })
        .collect::<Vec<_>>();
    if ending.len() < 2 {
        return Ok(ending.pop());
    }
    Err(failure(
        format!(
            "{requested} ends {} script paths: {}; pass one of them",
            ending.len(),
            ending.join(", ")
        ),
        "script-read",
    ))
}

/// The script file a read names, tried in this order: a file path, an
/// instance path (`ServerScriptService.Main`) that the project's script
/// mapping leads to a file, and the name one script alone goes by (`Main`).
/// A request without a dot could only be an instance at the top of the place.
/// No script is there unless the project maps its tree itself, so without
/// such a mapping the name is looked up first and the script mapping is not
/// loaded for it.
pub(super) fn resolve_read_target(
    mapping: &ScriptMapping,
    requested: &str,
) -> Result<PathBuf, Failure> {
    let root = mapping.root;
    let named = || {
        script_by_name(root, mapping.source, requested, "sr")
            .map_err(|shared| failure(shared, "script-read"))
    };
    let names_file = requested.contains(['/', '\\']) || has_script_extension(Path::new(requested));
    if names_file || root.join(requested).is_file() {
        if !Path::new(requested).is_absolute() && !root.join(requested).is_file() {
            if let Some(path) = script_by_path_end(root, mapping.source, requested)? {
                return resolve_script(root, &path, "script-read");
            }
            if let Some(path) = named()? {
                return resolve_script(root, &path.to_string_lossy(), "script-read");
            }
        }
        return resolve_script(root, requested, "script-read");
    }
    let name_only = !requested.contains('.') && !mapping.maps_its_own_tree();
    if name_only && let Some(path) = named()? {
        return resolve_script(root, &path.to_string_lossy(), "script-read");
    }
    let unmapped = match mapping.file(requested) {
        Ok(file) => return resolve_script(root, file, "script-read"),
        Err(unmapped) => unmapped,
    };
    if !name_only && let Some(path) = named()? {
        return resolve_script(root, &path.to_string_lossy(), "script-read");
    }
    let nearest = nearest_scripts(root, mapping.source, requested);
    Err(failure(format!("{}{nearest}", unmapped.0.m), "script-read"))
}

fn script_read_at(root: &Path, source: &Path, parameters: &Value) -> Result<Value, Failure> {
    script_read_with(&ScriptMapping::new(root, source), parameters, None)
}

/// One read of a script. With `outline_from`, a script of that many lines or
/// more that is asked for without lines, outline or function names returns
/// its outline, marked `outlineOnly`, in place of its source.
fn script_read_with(
    mapping: &ScriptMapping,
    parameters: &Value,
    outline_from: Option<usize>,
) -> Result<Value, Failure> {
    let root = mapping.root;
    let request: ScriptRead = serde_json::from_value(parameters.clone()).map_err(|error| {
        failure(
            format!("Invalid script-read payload: {error}"),
            "script-read",
        )
    })?;
    let path = resolve_read_target(mapping, &request.path).or_else(|error| {
        if request.functions.is_empty() {
            return Err(error);
        }
        let mut paths = scripts_by_name(root, mapping.source, &request.path)
            .into_iter()
            .filter(|path| {
                fs::read_to_string(path)
                    .ok()
                    .and_then(|code| luau_functions(&code).ok())
                    .is_some_and(|functions| {
                        request
                            .functions
                            .iter()
                            .all(|name| functions.iter().any(|f| f.is_named(name)))
                    })
            });
        match (paths.next(), paths.next()) {
            (Some(path), None) => Ok(path),
            _ => Err(error),
        }
    })?;
    let source = read_script(&path, "script-read")?;
    let lines = source.lines().collect::<Vec<_>>();
    if request.outline || !request.functions.is_empty() {
        return script_read_functions(&relative(root, &path), &source, &lines, &request);
    }
    let ranged = request.start_line.is_some() || request.end_line.is_some();
    if !ranged && outline_from.is_some_and(|from| lines.len() >= from) {
        return Ok(outline_in_place_of_source(
            &relative(root, &path),
            &source,
            lines.len(),
        ));
    }
    let (start, end) = lines_asked(request.start_line, request.end_line, lines.len());
    if ranged && start > lines.len() {
        let path = relative(root, &path);
        let message = format!("{path} has {} lines, none at {start}", lines.len());
        return Err(failure(message, "script-read"));
    }
    Ok(json!({
        "path": relative(root, &path),
        "startLine": start,
        "endLine": end,
        "totalLines": lines.len(),
        "source": lines[start - 1..end].join("\n"),
    }))
}

/// The lines a range means in a script of `total`, turned around where the
/// last comes first.
fn lines_asked(first: Option<usize>, last: Option<usize>, total: usize) -> (usize, usize) {
    let first = first.unwrap_or(1).max(1);
    let last = last.unwrap_or(total.max(first)).max(1);
    (first.min(last), first.max(last).min(total))
}

/// One function as a result entry: its name and lines, and under `key` its
/// `source` or the `hits` returned in place of it.
fn function_entry(function: &LuauFunction, key: &str, value: Value) -> Value {
    let mut entry = json!({
        "name": function.name,
        "startLine": function.first_line,
        "endLine": function.last_line,
    });
    entry[key] = value;
    entry
}

/// A function's source: the script's lines from its first through its last.
fn function_source(function: &LuauFunction, lines: &[&str]) -> Value {
    json!(lines[function.first_line - 1..function.last_line].join("\n"))
}

/// The functions `names` ask for, each once and in source order. A name
/// matches a function's printed name or its last segment; a name that matches
/// none is an error that lists the nearest names.
fn named_functions<'a>(
    path: &str,
    functions: &'a [LuauFunction],
    names: &[String],
) -> Result<Vec<&'a LuauFunction>, Failure> {
    let unmatched = names
        .iter()
        .find(|name| !functions.iter().any(|function| function.is_named(name)));
    if let Some(name) = unmatched {
        let qualified = name.contains(['.', ':']);
        let nearest = crate::bytecode::closest_property_names(
            name,
            functions.iter().map(|function| match qualified {
                true => function.name.as_str(),
                false => function.last_segment(),
            }),
        );
        let mut message = format!("No function {name} in {path}");
        if !nearest.is_empty() {
            message.push_str(&format!("; nearest: {}", nearest.join(", ")));
        }
        message.push_str("; --outline lists them all");
        return Err(failure(message, "script-read"));
    }
    Ok(functions
        .iter()
        .filter(|function| names.iter().any(|name| function.is_named(name)))
        .collect())
}

/// The functions of an outline: the name, parameters, lines and depth of
/// each.
fn outline_entries(functions: &[LuauFunction]) -> Vec<Value> {
    functions
        .iter()
        .map(|function| {
            json!({
                "name": function.name,
                "parameters": function.parameters,
                "startLine": function.first_line,
                "endLine": function.last_line,
                "depth": function.depth,
            })
        })
        .collect()
}

/// The outline a long script returns in place of its source, marked
/// `outlineOnly`. A script that does not parse returns its `parseError` and
/// no functions.
fn outline_in_place_of_source(path: &str, source: &str, total_lines: usize) -> Value {
    let mut value = json!({ "path": path, "totalLines": total_lines, "outlineOnly": true });
    match luau_functions(source) {
        Ok(functions) => value["functions"] = json!(outline_entries(&functions)),
        Err(error) => value["parseError"] = json!(error),
    }
    value
}

/// A script read by function: with `outline` the name, parameters, lines and
/// depth of every function, with `fn` names the source of each function they
/// match. A script that does not parse is an error with the parser's first
/// error and its line.
fn script_read_functions(
    path: &str,
    source: &str,
    lines: &[&str],
    request: &ScriptRead,
) -> Result<Value, Failure> {
    let ranged = request.start_line.is_some() || request.end_line.is_some();
    if ranged || (request.outline && !request.functions.is_empty()) {
        return Err(failure(
            "script-read takes one of a line range, outline and fn",
            "script-read",
        ));
    }
    let functions = luau_functions(source).map_err(|error| {
        failure(
            format!("{path} does not parse ({error}); read it by line range"),
            "script-read",
        )
    })?;
    let listed = if request.outline {
        outline_entries(&functions)
    } else {
        match named_functions(path, &functions, &request.functions) {
            Ok(named) => named
                .into_iter()
                .map(|function| {
                    function_entry(function, "source", function_source(function, lines))
                })
                .collect(),
            // A name no function has gets the outline, which is the read that
            // would follow, under a line saying what was not found.
            Err(missing) if !functions.is_empty() => {
                let instead = missing
                    .0
                    .m
                    .replace("; --outline lists them all", "; its outline instead");
                return Ok(json!({
                    "path": path,
                    "totalLines": lines.len(),
                    "instead": instead,
                    "functions": outline_entries(&functions),
                }));
            }
            Err(missing) => return Err(missing),
        }
    };
    Ok(json!({ "path": path, "totalLines": lines.len(), "functions": listed }))
}

pub(crate) fn script_read(context: &BoundContext, parameters: &Value) -> Result<Value, Failure> {
    script_read_at(
        Path::new(&context.root),
        Path::new(&context.source),
        parameters,
    )
}

fn script_grep_at(root: &Path, source: &Path, parameters: &Value) -> Result<Value, Failure> {
    script_grep_shaped(root, source, parameters, false)
}

/// A grep of the project's scripts. A result made for `text` carries what
/// only the text form shows: each counted script's number of `lines`, the
/// `enclosing` functions of a script's hits, and with `fn` a long function's
/// hits and the lines around them in place of its source.
fn script_grep_shaped(
    root: &Path,
    source: &Path,
    parameters: &Value,
    text: bool,
) -> Result<Value, Failure> {
    let request: ScriptGrep = serde_json::from_value(parameters.clone()).map_err(|error| {
        failure(
            format!("Invalid script-grep payload: {error}"),
            "script-grep",
        )
    })?;
    let lists_all = request.query.is_empty();
    if lists_all && !request.count {
        return Err(failure(
            "Give the text to find: rbx sg TEXT; rbx sg -c lists every script with its length",
            "script-grep",
        ));
    }
    let context = request
        .context
        .or(request.before_context)
        .or(request.after_context);
    let other_form = request.count || request.functions || request.body || context.is_some();
    if request.only_matching && other_form {
        return Err(failure(
            "script-grep takes onlyMatching without count, fn, body and context",
            "script-grep",
        ));
    }
    let (query, unread) = Query::new(&request);
    let result = script_grep_matching(root, source, &request, Rc::new(query), text)?;
    match unread.filter(|_| result["totalMatches"] == json!(0)) {
        Some(reason) => Err(failure(
            format!("Not a regular expression: {reason}; read as plain text it matches nothing"),
            "script-grep",
        )),
        None => Ok(result),
    }
}

fn script_grep_matching(
    root: &Path,
    source: &Path,
    request: &ScriptGrep,
    query: Rc<Query>,
    text: bool,
) -> Result<Value, Failure> {
    let lists_all = request.query.is_empty();
    let matches = line_matcher(request, Rc::clone(&query));
    let scopes = scope_prefixes(root, source, &request.scope)?;
    let excluded = excluded_text(request);
    let files = script_files(source).into_iter().filter(|path| {
        let relative = relative(root, path);
        let scoped = scopes.is_empty() || scopes.iter().any(|scope| in_scope(&relative, scope));
        scoped && !excluded(&relative)
    });
    if request.functions || request.body {
        if request.count || request.offset.is_some() {
            return Err(failure(
                "script-grep takes fn/body without count and offset",
                "script-grep",
            ));
        }
        let limit = request.limit.unwrap_or(200).clamp(1, 1000);
        return script_grep_functions(root, files, &matches, limit, text && !request.body);
    }
    let limit = request.limit.unwrap_or(50).clamp(1, 1000);
    if request.count {
        if request.offset.is_some() {
            return Err(failure(
                "script-grep takes one of count and offset",
                "script-grep",
            ));
        }
        let limit = if lists_all { 1000 } else { limit };
        let mut counted = script_grep_counts(root, files, &matches, limit, text)?;
        for script in counted["results"].as_array_mut().into_iter().flatten() {
            if lists_all && let Some(script) = script.as_object_mut() {
                let lines = script.remove("count");
                script.insert("lines".into(), lines.into());
            }
        }
        return Ok(counted);
    }
    let base = request.context.unwrap_or(0);
    let window = HitWindow {
        offset: request.offset.unwrap_or(0),
        limit,
        before: request.before_context.unwrap_or(base),
        after: request.after_context.unwrap_or(base),
    };
    let only = request.only_matching.then_some(&*query);
    script_grep_lines(root, files, &matches, only, window, text)
}

/// A grep that counts: per script its number of matching lines, for `limit`
/// scripts.
fn script_grep_counts(
    root: &Path,
    files: impl Iterator<Item = PathBuf>,
    matches: &LineMatcher,
    limit: usize,
    text: bool,
) -> Result<Value, Failure> {
    let mut results: Vec<Value> = Vec::new();
    let mut total_matches = 0;
    let mut matching_files = 0;
    for path in files {
        let source = read_script(&path, "script-grep")?;
        let count = source.lines().filter(|line| matches(line)).count();
        if count == 0 {
            continue;
        }
        total_matches += count;
        matching_files += 1;
        if results.len() < limit {
            let mut result = json!({ "path": relative(root, &path), "count": count });
            if text {
                result["lines"] = json!(source.lines().count());
            }
            results.push(result);
        }
    }
    let listed = results.len();
    let mut result = json!({ "results": results, "totalMatches": total_matches });
    if listed < matching_files {
        result["truncated"] = json!(true);
        result["totalFiles"] = json!(matching_files);
    }
    Ok(result)
}

/// The matching lines a grep shows: `limit` of them after the first `offset`,
/// each with `context` lines around it.
#[derive(Clone, Copy)]
struct HitWindow {
    offset: usize,
    limit: usize,
    before: usize,
    after: usize,
}

/// A grep that returns lines: per script its `hits` inside the window, in
/// line order with the context lines around them. `totalMatches` counts every
/// matching line, and a window that starts after the first carries its
/// `offset`. With `only`, a matching line comes as one hit per part of it that
/// query matches, each with that part as its text.
fn script_grep_lines(
    root: &Path,
    files: impl Iterator<Item = PathBuf>,
    matches: &LineMatcher,
    only: Option<&Query>,
    window: HitWindow,
    text: bool,
) -> Result<Value, Failure> {
    // Matches are grouped by file: one path per script instead of one per line.
    let mut results: Vec<Value> = Vec::new();
    let mut scripts: Vec<(String, Vec<usize>)> = Vec::new();
    let mut returned = 0;
    let mut total_matches = 0;
    for path in files {
        let source = read_script(&path, "script-grep")?;
        let lines = source.lines().collect::<Vec<_>>();
        let around =
            |line: usize| json!({ "line": line, "text": lines[line - 1], "context": true });
        let mut hits = Vec::new();
        let mut shown = Vec::new();
        let (mut listed, mut after) = (0, 0);
        for (index, line) in lines.iter().enumerate() {
            let matched = matches(line);
            total_matches += usize::from(matched);
            if matched && total_matches > window.offset && returned < window.limit {
                returned += 1;
                let before = (index + 1).saturating_sub(window.before).max(listed + 1);
                hits.extend((before..=index).map(around));
                match only {
                    Some(query) => hits.extend(
                        query
                            .parts(line)
                            .into_iter()
                            .map(|part| json!({ "line": index + 1, "text": part })),
                    ),
                    None => hits.push(json!({ "line": index + 1, "text": line })),
                }
                shown.push(index + 1);
                (listed, after) = (index + 1, window.after);
            } else if after > 0 {
                hits.push(around(index + 1));
                (listed, after) = (index + 1, after - 1);
            }
        }
        if hits.is_empty() {
            continue;
        }
        results.push(json!({ "path": relative(root, &path), "hits": hits }));
        if text {
            scripts.push((source, shown));
        }
    }
    add_enclosing_functions(&mut results, &scripts);
    let mut result = json!({ "results": results, "totalMatches": total_matches });
    if window.offset.min(total_matches) + returned < total_matches {
        result["truncated"] = json!(true);
    }
    if window.offset > 0 {
        result["offset"] = json!(window.offset);
    }
    Ok(result)
}

/// Adds to each script's result the functions around its shown hits, from
/// that script's source and hit lines. Every script with a hit is parsed for
/// this, so they are parsed side by side.
fn add_enclosing_functions(results: &mut [Value], scripts: &[(String, Vec<usize>)]) {
    let enclosing = scripts
        .par_iter()
        .map(|(source, hits)| enclosing_functions(source, hits))
        .collect::<Vec<_>>();
    for (result, enclosing) in results.iter_mut().zip(enclosing) {
        if let Some(enclosing) = enclosing {
            result["enclosing"] = enclosing;
        }
    }
}

/// The shortest name `--fn` takes for this function alone: the last segment
/// of its printed name, or the whole name where another function of the
/// script answers to that segment too.
fn function_handle<'a>(function: &'a LuauFunction, functions: &[LuauFunction]) -> &'a str {
    let last = function.last_segment();
    let answering = functions
        .iter()
        .filter(|other| other.is_named(last))
        .count();
    if answering == 1 { last } else { &function.name }
}

/// The functions around a script's shown hits, in line order, each once with
/// the name `--fn` takes and its lines. A script that does not parse, and one
/// whose hits are all outside its functions, has none.
fn enclosing_functions(source: &str, hits: &[usize]) -> Option<Value> {
    let functions = luau_functions(source).ok()?;
    let enclosing = hits_by_function(&functions, hits)
        .into_iter()
        .filter_map(|(function, _)| function)
        .map(|function| {
            json!({
                "name": function_handle(function, &functions),
                "startLine": function.first_line,
                "endLine": function.last_line,
            })
        })
        .collect::<Vec<_>>();
    (!enclosing.is_empty()).then(|| json!(enclosing))
}

type FunctionHits<'a> = (Option<&'a LuauFunction>, Vec<usize>);

/// The hit lines of one script grouped for a function grep, in line order: a
/// function that holds hits comes once with all of them, and a hit outside
/// every function on its own. The function is the innermost one around a hit,
/// or the one around that where it holds hits of its own as well.
fn hits_by_function<'a>(functions: &'a [LuauFunction], hits: &[usize]) -> Vec<FunctionHits<'a>> {
    let mut holding = std::collections::BTreeSet::new();
    for &line in hits {
        let innermost = functions
            .iter()
            .enumerate()
            .filter(|(_, function)| function.holds(line))
            .max_by_key(|(_, function)| function.depth);
        holding.extend(innermost.map(|(index, _)| index));
    }
    let mut kept: Vec<&LuauFunction> = Vec::new();
    for function in holding.into_iter().map(|index| &functions[index]) {
        let nested = kept
            .last()
            .is_some_and(|outer| outer.depth < function.depth && outer.holds(function.first_line));
        if !nested {
            kept.push(function);
        }
    }
    let mut groups: Vec<FunctionHits> = Vec::new();
    for &line in hits {
        let function = kept.iter().copied().find(|function| function.holds(line));
        match groups.last_mut() {
            Some((Some(last), group))
                if function.is_some_and(|function| std::ptr::eq(function, *last)) =>
            {
                group.push(line);
            }
            _ => groups.push((function, vec![line])),
        }
    }
    groups
}

/// The lines a long function shows in place of its source: its hits and the
/// `EXCERPT_CONTEXT` lines around each inside the function, in line order,
/// the lines that are no hit marked as `context`.
fn excerpt(function: &LuauFunction, hits: &[usize], lines: &[&str]) -> Vec<Value> {
    let mut shown = std::collections::BTreeSet::new();
    for &hit in hits {
        let first = hit.saturating_sub(EXCERPT_CONTEXT).max(function.first_line);
        let last = (hit + EXCERPT_CONTEXT).min(function.last_line);
        shown.extend(first..=last);
    }
    shown
        .into_iter()
        .map(|line| match hits.binary_search(&line) {
            Ok(_) => json!({ "line": line, "text": lines[line - 1] }),
            Err(_) => json!({ "line": line, "text": lines[line - 1], "context": true }),
        })
        .collect()
}

/// Spends what is `left` of a function grep's line limit on one script's
/// grouped hits and returns the `functions` and `hits` to show and the lines
/// they take without a limit. A function comes with its source while that
/// fits in what is left; one that does not comes with its hit lines instead,
/// one line of the limit each like a hit outside the functions. With
/// `excerpts`, a function longer than `EXCERPT_FROM_LINES` whose first line
/// is no hit comes with its hits and the lines around them, which count
/// toward the limit in place of its source.
fn spend_lines(
    groups: Vec<FunctionHits>,
    lines: &[&str],
    left: &mut usize,
    excerpts: bool,
) -> (Vec<Value>, Vec<Value>, usize) {
    let mut functions = Vec::new();
    let mut outside = Vec::new();
    let mut total = 0;
    for (function, hits) in groups {
        let excerpt = function
            .filter(|function| {
                excerpts
                    && function.line_count() > EXCERPT_FROM_LINES
                    && hits[0] != function.first_line
            })
            .map(|function| excerpt(function, &hits, lines));
        let length = match &excerpt {
            Some(excerpt) => excerpt.len(),
            None => function.map_or(1, LuauFunction::line_count),
        };
        total += length;
        if let Some(function) = function.filter(|_| length <= *left) {
            *left -= length;
            functions.push(match excerpt {
                Some(excerpt) => function_entry(function, "hits", json!(excerpt)),
                None => function_entry(function, "source", function_source(function, lines)),
            });
            continue;
        }
        let shown = hits.len().min(*left);
        *left -= shown;
        let hits = hits[..shown]
            .iter()
            .map(|&line| json!({ "line": line, "text": lines[line - 1] }))
            .collect::<Vec<_>>();
        match function {
            _ if shown == 0 => {}
            Some(function) => functions.push(function_entry(function, "hits", json!(hits))),
            None => outside.extend(hits),
        }
    }
    (functions, outside, total)
}

/// A grep that returns whole functions: per script the `functions` that hold
/// a hit, each once with its `source`, and the `hits` outside every function.
/// A script that does not parse returns its hits and a `parseError`. `limit`
/// caps the source and hit lines returned across all scripts, a function too
/// long for what is left of it returns its `hits` instead of its `source`,
/// and `totalLines` counts the lines without the limit. A result made for
/// `text` returns a long function as an excerpt, as `spend_lines` describes.
fn script_grep_functions(
    root: &Path,
    files: impl Iterator<Item = PathBuf>,
    matches: &LineMatcher,
    limit: usize,
    text: bool,
) -> Result<Value, Failure> {
    let mut results: Vec<Value> = Vec::new();
    let mut left = limit;
    let mut total_matches = 0;
    let mut total_lines = 0;
    for path in files {
        let source = read_script(&path, "script-grep")?;
        let lines = source.lines().collect::<Vec<_>>();
        let hits = (1..=lines.len())
            .filter(|line| matches(lines[line - 1]))
            .collect::<Vec<_>>();
        if hits.is_empty() {
            continue;
        }
        total_matches += hits.len();
        let (functions, parse_error) = match luau_functions(&source) {
            Ok(functions) => (functions, None),
            Err(error) => (Vec::new(), Some(error)),
        };
        let groups = hits_by_function(&functions, &hits);
        let (shown_functions, shown_hits, script_lines) =
            spend_lines(groups, &lines, &mut left, text);
        total_lines += script_lines;
        if shown_functions.is_empty() && shown_hits.is_empty() {
            continue;
        }
        let mut result = json!({ "path": relative(root, &path) });
        if let Some(error) = parse_error {
            result["parseError"] = json!(error);
        }
        if !shown_functions.is_empty() {
            result["functions"] = json!(shown_functions);
        }
        if !shown_hits.is_empty() {
            result["hits"] = json!(shown_hits);
        }
        results.push(result);
    }
    let mut result = json!({
        "results": results,
        "totalMatches": total_matches,
        "totalLines": total_lines,
    });
    if limit - left < total_lines {
        result["truncated"] = json!(true);
    }
    Ok(result)
}

type LineMatcher = Box<dyn Fn(&str) -> bool>;

/// The test a grep applies to each line: the query matches it and it holds
/// none of the excluded texts.
fn line_matcher(request: &ScriptGrep, query: Rc<Query>) -> LineMatcher {
    if request.not.is_empty() {
        return Box::new(move |line| query.matches(line));
    }
    let excluded = excluded_text(request);
    Box::new(move |line| query.matches(line) && !excluded(line))
}

/// Whether a line, or a script's path, holds one of the texts a grep leaves
/// out, with or without regard to case as the query is read.
fn excluded_text(request: &ScriptGrep) -> LineMatcher {
    let fold = request.case_insensitive;
    let texts = request
        .not
        .iter()
        .filter(|text| !text.is_empty())
        .map(|text| match fold {
            true => text.to_ascii_lowercase(),
            false => text.clone(),
        })
        .collect::<Vec<_>>();
    Box::new(move |line| {
        let folded = fold.then(|| line.to_ascii_lowercase());
        let line = folded.as_deref().unwrap_or(line);
        texts.iter().any(|text| line.contains(text.as_str()))
    })
}

/// The query of a grep: literal text, or a regular expression when asked,
/// with or without regard to case.
enum Query {
    Pattern(regex::Regex),
    Folded(String),
    Literal(String),
}

impl Query {
    /// The query, and why it is no regular expression where one was asked.
    /// Code such as `Pop(main` is no pattern: an alternative that does not
    /// parse is taken as its text.
    fn new(request: &ScriptGrep) -> (Self, Option<String>) {
        if !request.regex {
            let query = match request.case_insensitive {
                true => Self::Folded(request.query.to_ascii_lowercase()),
                false => Self::Literal(request.query.clone()),
            };
            return (query, None);
        }
        let build = |pattern: &str| {
            regex::RegexBuilder::new(pattern)
                .case_insensitive(request.case_insensitive)
                .build()
        };
        let error = match build(&request.query) {
            Ok(pattern) => return (Self::Pattern(pattern), None),
            Err(error) => error.to_string(),
        };
        let reason = error.rsplit("error: ").next().unwrap_or(&error).trim();
        let query = request.query.replace("\\|", "|");
        let parts = query.split('|').map(|part| match build(part) {
            Ok(_) => part.to_owned(),
            Err(_) => regex::escape(part),
        });
        let parts = parts.collect::<Vec<_>>().join("|");
        let pattern = build(&parts).unwrap_or_else(|_| {
            regex::Regex::new(&regex::escape(&request.query)).expect("escaped text is a pattern")
        });
        (Self::Pattern(pattern), Some(reason.to_string()))
    }

    fn matches(&self, line: &str) -> bool {
        match self {
            Self::Pattern(pattern) => pattern.is_match(line),
            Self::Folded(needle) => line.to_ascii_lowercase().contains(needle),
            Self::Literal(needle) => line.contains(needle),
        }
    }

    /// The parts of a line the query matches, in order.
    fn parts<'a>(&self, line: &'a str) -> Vec<&'a str> {
        match self {
            Self::Pattern(pattern) => pattern
                .find_iter(line)
                .map(|found| found.as_str())
                .filter(|part| !part.is_empty())
                .collect(),
            Self::Folded(needle) => {
                let folded = line.to_ascii_lowercase();
                folded
                    .match_indices(needle.as_str())
                    .map(|(at, _)| &line[at..at + needle.len()])
                    .collect()
            }
            Self::Literal(needle) => line.matches(needle.as_str()).collect(),
        }
    }
}

/// A `--in` path as the prefix a script's project-relative path is tested
/// against: forward slashes, no leading `./` and no trailing slash.
fn scope_prefix(scope: &str) -> String {
    let scope = scope.replace('\\', "/");
    scope
        .trim_start_matches("./")
        .trim_end_matches('/')
        .to_string()
}

/// The files and folders something names, as project paths: a file or folder
/// under the project as it is given, else the scripts and folders whose path
/// ends with it (`Shop`, `Ui`, `Client/Ui`), else the scripts at and below an
/// instance path (`ReplicatedStorage.Core.Network`).
fn named_places(mapping: &ScriptMapping, name: &str) -> Result<Vec<String>, Failure> {
    let (root, source) = (mapping.root, mapping.source);
    let prefix = scope_prefix(name);
    if root.join(&prefix).exists() {
        return Ok(vec![prefix]);
    }
    let mut places = folders_by_name(root, source, &prefix);
    let scripts = scripts_by_name(root, source, &prefix);
    places.extend(scripts.iter().map(|path| relative(root, path)));
    let is_file = prefix.contains('/') || has_script_extension(Path::new(&prefix));
    if places.is_empty() && prefix.contains('.') && !is_file {
        let below = mapping.scripts_below(&prefix)?;
        places.extend(below.into_iter().map(scope_prefix));
    }
    Ok(places)
}

/// The `--in` scopes as path prefixes: what each names (`named_places`), else
/// every script whose path holds the word (`--in Honk` for HonkHandler and
/// HonkClient). What names none of these is an error, but a folder that may
/// be absent beside others that are there only adds nothing.
pub(super) fn scope_prefixes(
    root: &Path,
    source: &Path,
    scopes: &[String],
) -> Result<Vec<String>, Failure> {
    let mapping = ScriptMapping::new(root, source);
    let mut prefixes = Vec::new();
    for scope in scopes {
        let before = prefixes.len();
        prefixes.extend(named_places(&mapping, scope)?);
        let prefix = scope_prefix(scope);
        if prefixes.len() == before {
            let word = prefix.to_lowercase();
            let paths = script_files(source);
            let paths = paths.iter().map(|path| relative(root, path));
            prefixes.extend(paths.filter(|path| path.to_lowercase().contains(&word)));
        }
        let is_path = prefix.contains('/') || has_script_extension(Path::new(&prefix));
        if prefixes.len() == before && !(is_path && scopes.len() > 1) {
            return Err(failure(
                format!(
                    "--in {scope}: no file, folder or script goes by that, no script path holds it, and no script lies below an instance at that path"
                ),
                "script-grep",
            ));
        }
    }
    if prefixes.is_empty() && !scopes.is_empty() {
        return Err(failure(
            format!(
                "--in: the project has no file or folder at {}",
                scopes.join(", ")
            ),
            "script-grep",
        ));
    }
    Ok(prefixes)
}

pub(super) fn in_scope(relative: &str, scope: &str) -> bool {
    relative == scope
        || relative
            .strip_prefix(scope)
            .is_some_and(|rest| rest.starts_with('/'))
}

pub(crate) fn script_grep(context: &BoundContext, parameters: &Value) -> Result<Value, Failure> {
    script_grep_at(
        Path::new(&context.root),
        Path::new(&context.source),
        parameters,
    )
}

#[cfg(test)]
mod tests {

    use serde_json::json;

    use super::{lines_asked, script_grep_at, script_hits_text};

    #[test]
    fn waiting_for_a_creator_job_reports_its_failure_without_resubmitting() {
        use crate::app::output::{CaptureMode, capture_output};
        use crate::automation::op;
        crate::daemon::TEST_DAEMON.set(Some(|operation, params| match operation {
            op::GENERATE_MODEL => json!({"ok":true,"status":"running","jobId":"one"}),
            op::JOB_STATUS => {
                assert_eq!(params["jobId"], "one");
                assert_eq!(params["waitSeconds"], 12.0);
                json!({"ok":true,"status":"failed","error":"generation failed"})
            }
            _ => panic!("unexpected operation {operation}"),
        }));
        let (result, output, _) = capture_output(CaptureMode::Structured, || {
            super::creator_command(op::GENERATE_MODEL, None, json!({}), None, Some(12.))
        });
        crate::daemon::TEST_DAEMON.set(None);
        assert!(result.is_err());
        assert_eq!(output.unwrap()["ok"], false);
    }

    #[test]
    fn only_a_read_can_select_a_duplicate_by_function() {
        let root = crate::tests::support::temp_dir("duplicate-script");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = std::fs::remove_dir_all(&root);
        });
        let source = root.join("src");
        for (dir, function) in [("A", "buy"), ("B", "sell")] {
            std::fs::create_dir_all(source.join(dir)).unwrap();
            std::fs::write(
                source.join(dir).join("Shop.luau"),
                format!("local function {function}() end\nlocal function shared() end"),
            )
            .unwrap();
        }
        let read = |name: &str| {
            super::script_read_at(&root, &source, &json!({"path":"Shop","fn":[name]}))
                .map_err(|e| e.0.m)
        };
        assert_eq!(read("sell").unwrap()["path"], "src/B/Shop.luau");
        std::fs::create_dir_all(source.join("Client/Ui/Panel")).unwrap();
        std::fs::write(source.join("Client/Ui/Panel/init.client.luau"), "print(1)").unwrap();
        for (named, file) in [
            ("B/Shop", "src/B/Shop.luau"),
            ("src/A/Shop", "src/A/Shop.luau"),
            ("Ui/Panel", "src/Client/Ui/Panel/init.client.luau"),
            ("Ui.Panel", "src/Client/Ui/Panel/init.client.luau"),
            ("panel", "src/Client/Ui/Panel/init.client.luau"),
        ] {
            let found = super::script_read_at(&root, &source, &json!({ "path": named }));
            assert_eq!(found.map_err(|e| e.0.m).unwrap()["path"], file);
            let hits = json!({ "query": "n", "scope": named });
            let hits = script_grep_at(&root, &source, &hits).map_err(|e| e.0.m);
            assert_eq!(hits.unwrap()["results"][0]["path"], file);
        }
        let below = json!({ "query": "print", "scope": "Client/Ui" });
        let below = script_grep_at(&root, &source, &below).map_err(|e| e.0.m);
        assert_eq!(below.unwrap()["totalMatches"], 1);
        std::fs::write(source.join("Client/Build.luau"), "print(2)").unwrap();
        let folder = json!({ "query": "print", "scope": "ui" });
        let folder = script_grep_at(&root, &source, &folder).map_err(|e| e.0.m);
        assert_eq!(folder.unwrap()["totalMatches"], 1);
        let far = json!({ "path": "Panel", "startLine": 7 });
        let far = super::script_read_at(&root, &source, &far).map_err(|e| e.0.m);
        assert!(far.unwrap_err().ends_with("has 1 lines, none at 7"));
        let unknown = super::script_read_at(&root, &source, &json!({ "path": "Panle" }));
        let unknown = unknown.map_err(|e| e.0.m).unwrap_err();
        assert!(unknown.ends_with("nearest: Panel"), "{unknown}");
        let nowhere = json!({ "query": "print", "scope": "Client/Shop" });
        assert!(script_grep_at(&root, &source, &nowhere).is_err());
        let mapping = super::ScriptMapping::new(&root, &source);
        let both = super::same_named(&mapping, &json!({ "path": "Shop" }));
        assert_eq!(both.len(), 2);
        std::fs::write(source.join("A/Shop.luau"), "-- line\n".repeat(9)).unwrap();
        let long = super::same_named(&mapping, &json!({ "path": "Shop", "startLine": 5 }));
        assert_eq!(long[0]["path"], "src/A/Shop.luau");
        assert_eq!(long.len(), 1);
        std::fs::write(
            source.join("A/Shop.luau"),
            "local function buy() end\nlocal function shared() end",
        )
        .unwrap();
        assert!(read("shared").unwrap_err().contains("rbx sr A/Shop.luau"));
        for command in ["ck", "ps"] {
            let error = super::script_by_name(&root, &source, "Shop", command).unwrap_err();
            assert!(
                error.contains(&format!("rbx {command} ")) && error.contains("src/A/Shop.luau"),
                "{error}"
            );
            assert!(!error.contains("rbx sr"));
        }
    }

    #[test]
    fn a_read_target_names_lines_or_functions_after_its_path() {
        let named = |target| {
            let (path, lines, functions) = super::split_target(target);
            (path, lines.len(), functions)
        };
        assert_eq!(named("Main"), ("Main", 0, vec![]));
        assert_eq!(
            named("Main:Buy,Shop.Sell"),
            ("Main", 0, vec!["Buy", "Shop.Sell"])
        );
        assert_eq!(named("Main:Shop:Buy"), ("Main", 0, vec!["Shop:Buy"]));
        assert_eq!(named("src/A.luau:1-60,200-"), ("src/A.luau", 2, vec![]));
        assert_eq!(named("Main:1:60"), ("Main", 1, vec![]));
        assert_eq!(named("Main:L1-L60"), ("Main", 1, vec![]));
        assert_eq!(named("C:/x/A.luau"), ("C:/x/A.luau", 0, vec![]));
        assert_eq!(named("C:\\x\\A.luau:16-19"), ("C:\\x\\A.luau", 1, vec![]));
        assert_eq!(named("C:/x/A.luau:Buy"), ("C:/x/A.luau", 0, vec!["Buy"]));
    }

    #[test]
    fn a_grep_takes_a_regular_expression_and_a_path_scope() {
        let root = crate::system::files::create_unique_directory(
            &std::env::temp_dir(),
            "renium-script-grep-",
        )
        .unwrap();
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = std::fs::remove_dir_all(&root);
        });
        let source = root.join("src");
        std::fs::create_dir_all(source.join("Server")).unwrap();
        std::fs::create_dir_all(source.join("ServerOther")).unwrap();
        std::fs::write(
            source.join("Server/Shop.server.luau"),
            "local function grantSpins()\nend\nGrantSpins = grantSpins\n",
        )
        .unwrap();
        std::fs::write(
            source.join("ServerOther/Wheel.luau"),
            "api.GrantRevive(player)\n",
        )
        .unwrap();
        let grep = |parameters: serde_json::Value| {
            script_grep_at(&root, &source, &parameters).map_err(|failure| failure.0.m)
        };
        let hits = |value: &serde_json::Value| {
            value["results"]
                .as_array()
                .unwrap()
                .iter()
                .map(|result| {
                    (
                        result["path"].as_str().unwrap().to_string(),
                        result["hits"].as_array().unwrap().len(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let either = grep(json!({ "query": "GrantSpins|GrantRevive", "regex": true })).unwrap();
        assert_eq!(
            hits(&either),
            vec![
                ("src/Server/Shop.server.luau".to_string(), 1),
                ("src/ServerOther/Wheel.luau".to_string(), 1)
            ]
        );
        let literal = grep(json!({ "query": "GrantSpins|GrantRevive" })).unwrap();
        assert_eq!(literal["totalMatches"], json!(0));
        let folded =
            grep(json!({ "query": "^grant", "regex": true, "caseInsensitive": true })).unwrap();
        assert_eq!(
            hits(&folded),
            vec![("src/Server/Shop.server.luau".to_string(), 1)]
        );
        let scoped = grep(json!({ "query": "Grant", "scope": "src\\Server/" })).unwrap();
        assert_eq!(
            hits(&scoped),
            vec![("src/Server/Shop.server.luau".to_string(), 1)]
        );
        let one_file =
            grep(json!({ "query": "Grant", "scope": "./src/ServerOther/Wheel.luau" })).unwrap();
        assert_eq!(
            hits(&one_file),
            vec![("src/ServerOther/Wheel.luau".to_string(), 1)]
        );
        let parts = grep(json!({
            "query": "grant\\w+", "regex": true, "caseInsensitive": true, "onlyMatching": true,
            "scope": "src/Server",
        }))
        .unwrap();
        assert_eq!(parts["totalMatches"], json!(2), "{parts}");
        assert_eq!(
            script_hits_text(&parts),
            "src/Server/Shop.server.luau\n1: grantSpins\n3: GrantSpins\n3: grantSpins"
        );
        let literal_parts =
            grep(json!({ "query": "SPINS", "caseInsensitive": true, "onlyMatching": true }))
                .unwrap();
        assert_eq!(
            script_hits_text(&literal_parts),
            "src/Server/Shop.server.luau\n1: Spins\n3: Spins\n3: Spins"
        );
        assert!(grep(json!({ "query": "Grant", "onlyMatching": true, "count": true })).is_err());
        let around =
            grep(json!({ "query": "Grant", "scope": "src/Server", "context": 1 })).unwrap();
        let listed = around["results"][0]["hits"].as_array().unwrap();
        assert!(listed.len() > 1, "{around}");
        assert_eq!(
            listed.iter().filter(|hit| hit["context"] != true).count(),
            1,
            "{around}"
        );
        assert!(script_hits_text(&around).contains("- "), "{around}");
        let cut = grep(json!({ "query": "rant", "scope": "src/Server", "context": 2, "limit": 1 }))
            .unwrap();
        let lines = cut["results"][0]["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|hit| (hit["line"].as_u64().unwrap(), hit["context"] == true))
            .collect::<Vec<_>>();
        assert_eq!(lines, [(1, false), (2, true), (3, true)], "{cut}");
        let both = grep(json!({
            "query": "Grant",
            "scope": ["src/Server", "src/ServerOther/Wheel.luau"],
        }))
        .unwrap();
        assert_eq!(hits(&both).len(), 2);
        let code = grep(json!({ "query": "grantSpins(|Revive(", "regex": true })).unwrap();
        assert_eq!(hits(&code).len(), 2, "{code}");
        let ahead = grep(json!({ "query": "Grant(?!s)", "regex": true })).unwrap_err();
        assert!(ahead.contains("look-ahead"), "{ahead}");
        let counted =
            grep(json!({ "query": "grant", "caseInsensitive": true, "count": true })).unwrap();
        assert_eq!(
            script_hits_text(&counted),
            "src/Server/Shop.server.luau 2\nsrc/ServerOther/Wheel.luau 1"
        );
        let first =
            grep(json!({ "query": "grant", "caseInsensitive": true, "count": true, "limit": 1 }))
                .unwrap();
        assert_eq!(
            script_hits_text(&first),
            "src/Server/Shop.server.luau 2\n1 of 2 scripts shown; -l N shows more"
        );
        let all = grep(json!({ "query": "", "count": true })).unwrap();
        assert_eq!(
            script_hits_text(&all),
            "src/Server/Shop.server.luau 3 lines\nsrc/ServerOther/Wheel.luau 1 lines"
        );
        let asked = [
            (Some(2), None),
            (Some(9), Some(5)),
            (Some(20), Some(60)),
            (None, None),
        ];
        assert_eq!(
            asked.map(|(first, last)| lines_asked(first, last, 30)),
            [(2, 30), (5, 9), (20, 30), (1, 30)]
        );
    }
}
