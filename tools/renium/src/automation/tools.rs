use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use clap::ValueEnum;
use clap::builder::PossibleValue;
use rayon::prelude::*;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::app::mcp::checks::quoted;
use crate::app::output::{print_json_output, print_tables};
use crate::automation::luau_outline::{
    LuauPart, Part, luau_functions, luau_functions_around, luau_parts,
};
use crate::automation::{Failure, op};
use crate::bytecode::references::PlacedStores;
use crate::cli::{
    AssetInsertArgs, AssetSearchArgs, BridgeConnectionArgs, GenerateModelArgs, JobStatusArgs,
    MadeKind, ScriptGrepArgs, ScriptReadArgs, ScriptSearchArgs,
};
use crate::cloud::assets::named;
use crate::editor::paths::infer_source_script;
use crate::project::config;
use crate::project::experience::{find_experience_root, project_path};
use crate::project::sourcemap::{
    SourcemapNode, build_project_sourcemap_with_loaded, path_to_sourcemap_relative,
};
use crate::system::files::{
    as_in_project, canonical_path, note_reach, reach_of, sanitized_name, service_settings_path,
};
use crate::system::listing::Listing;

use super::commands::daemon_result;
use super::requires::told_file;
use super::script_query::{self, Query, Ranking};

const MAX_SCRIPT_BYTES: u64 = 2 * 1024 * 1024;

/// In text mode a script of this many lines or more, read without lines,
/// prints as its outline.
const OUTLINE_FROM_LINES: usize = 120;
/// Of several scripts that share a name, `--all` prints one from this length
/// on as its outline: its path is what asks for all of it.
const SHARED_NAME_OUTLINE_FROM_LINES: usize = 600;

/// In text mode a function grep prints a function longer than this many lines
/// as its hits with `EXCERPT_CONTEXT` lines around each.
const EXCERPT_FROM_LINES: usize = 60;
const EXCERPT_CONTEXT: usize = 3;

/// An outline lists a table outside the functions from this many lines on,
/// and the keys of one that also takes at least this share of the script.
const OUTLINE_TABLE_LINES: usize = 10;
const OUTLINE_OPENED_SHARE: usize = 8;

/// More rows of an outline than this that are alike become one.
const OUTLINE_ALIKE_ROWS: usize = 30;

/// A grep over its limit names this many of the scripts it shows no line of.
const UNSHOWN_SCRIPTS_LISTED: usize = 100;

/// A grep that finds more scripts than its limit has lines shows this many
/// lines and counts the others.
const WIDE_GREP_LINES: usize = 20;

/// A note names up to this many places and counts the others.
const PLACES_TOLD: usize = 3;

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
pub(super) struct ScriptGrep {
    /// The texts to find, any of them in a line.
    #[serde(deserialize_with = "one_or_several")]
    pub(super) query: Vec<String>,
    /// Words typed after the text: a script or folder to search, or another
    /// text.
    #[serde(default)]
    words: Vec<String>,
    #[serde(default)]
    pub(super) case_insensitive: bool,
    #[serde(default)]
    pub(super) regex: bool,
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
    /// Only whole words match.
    #[serde(default)]
    pub(super) word: bool,
}

/// A text, a search scope or an excluded text given as one string or as a list
/// of them.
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

/// A search result as one flat record: what tells the results apart, or with
/// `details` everything the store says of the asset.
fn store_result(item: &Value, details: bool) -> Value {
    let (asset, creator) = (&item["asset"], &item["creator"]);
    let length = &asset["durationSeconds"];
    // The store tells whole seconds, rounded down.
    let length = if *length == 0 { &json!("<1") } else { length };
    let mut record = if details { asset.clone() } else { json!({}) };
    let (image, price) = (json!(named::store_image(item)), json!(named::price(item)));
    for (key, value) in [
        ("id", &asset["id"]),
        ("name", &asset["name"]),
        ("assetTypeId", &asset["assetTypeId"]),
        ("textureId", &image),
        ("seconds", length),
        ("audioType", &asset["audioType"]),
        ("genre", &asset["genre"]),
        ("artist", &asset["artist"]),
        ("hasScripts", &asset["hasScripts"]),
        ("price", &price),
        ("creator", &creator["name"]),
        ("creatorId", &creator["userId"]),
        ("verified", &creator["verified"]),
    ] {
        if !value.is_null() {
            record[key] = value.clone();
        }
    }
    if details {
        for votes in ["upVotes", "downVotes"] {
            record[votes] = item["voting"][votes].clone();
        }
    }
    record
}

/// Says of each sound among `records` how it sounds.
fn add_heard<'a>(records: impl Iterator<Item = &'a mut Value>) {
    let records = Vec::from_iter(records);
    let id = |record: &Value| record["id"].as_u64();
    let heard = super::sounds::library(records.iter().filter_map(|record| id(record)));
    for record in records {
        if let Some(told) = id(record).and_then(|id| heard.get(&id)?.told(0.0)) {
            record["heard"] = json!(told);
        }
    }
}

pub(crate) fn asset_search_command(args: AssetSearchArgs) -> anyhow::Result<()> {
    let (mut ids, mut words) = (Vec::new(), Vec::new());
    for text in &args.query {
        match named::listed_ids(text) {
            Some(listed) => ids.extend(listed),
            None => words.push(text.as_str()),
        }
    }
    let mut result = match words.is_empty() {
        true => json!({}),
        false => store_search(&args, &words.join(" "))?,
    };
    let mut records = named::Assets::records(&ids);
    if args.details {
        add_heard(
            records
                .iter_mut()
                .filter(|record| record["type"] == "Audio"),
        );
    }
    records.extend(items(&result, "results").iter().cloned());
    if let Some(shot) = args.shot {
        let shown = |record: &Value| record["textureId"].as_u64().or(record["id"].as_u64());
        let ids = (records.iter().enumerate())
            .filter(|(_, record)| record["problem"].is_null())
            .filter_map(|(index, record)| Some((index + 1, shown(record)?)))
            .collect::<Vec<_>>();
        anyhow::ensure!(!ids.is_empty(), "Nothing was found for {:?}", args.query);
        let output = match shot {
            Some(file) => std::path::absolute(file)?,
            None => crate::system::captures::new_file("assets", "png")?,
        };
        let missing = crate::cloud::assets::pictures::sheet(&ids, &output)?;
        result["shot"] = json!(output);
        if !missing.is_empty() {
            result["noPicture"] = json!(missing);
        }
    }
    result["results"] = json!(records);
    print_tables(&result)
}

fn store_search(args: &AssetSearchArgs, words: &str) -> anyhow::Result<Value> {
    let asset_type = args.asset_type.to_possible_value();
    let asset_type = asset_type.as_ref().map(PossibleValue::get_name);
    let (category, kinds) = match asset_type {
        Some("Music" | "SoundEffect") => (Some("Audio"), asset_type),
        _ => (asset_type, None),
    };
    let creator = args.creator.as_deref().map(crate::cloud::user_id);
    let creator = creator.transpose()?;
    let most = args.limit.clamp(1, 100).to_string();
    let creator = creator.map(|id| id.to_string());
    let query = [
        ("searchCategoryType", Some(category.unwrap_or("Model"))),
        ("query", Some(words)),
        ("maxPageSize", Some(&most)),
        ("pageToken", args.cursor.as_deref()),
        ("audioTypes", kinds),
        ("userId", creator.as_deref()),
    ];
    let query = query
        .iter()
        .filter_map(|(name, value)| Some((*name, (*value)?)));
    let mut result =
        crate::cloud::assets::search(query).map_err(|failure| anyhow::anyhow!(failure.0.m))?;
    result["assetType"] = json!(asset_type);
    let mut records = (items(&result, "results").iter())
        .map(|item| store_result(item, args.details))
        .collect::<Vec<_>>();
    if args.details && category == Some("Audio") {
        add_heard(records.iter_mut());
    }
    result["results"] = json!(records);
    Ok(result)
}

/// Adds what a creator command made in Studio to the project files, so that
/// the store commands know its path at once.
fn add_to_files(result: &mut Value, project: Option<&Path>) -> anyhow::Result<()> {
    let made = match &result["result"] {
        Value::Null => &*result,
        made => made,
    };
    let Some(path) = made["path"].as_str().map(str::to_string) else {
        return Ok(());
    };
    let Some(loaded) = config::try_load_project(project, None)? else {
        return Ok(());
    };
    let names = path.split('.').map(str::to_string).collect::<Vec<_>>();
    let source_root = loaded.root.join(&loaded.project.source_root);
    let placed = PlacedStores::beside(&service_settings_path(&source_root.join(&names[0])));
    let (key, above) = placed.led_into(&names);
    let Some(store) = placed.store_file(Some(&source_root), &key) else {
        return Ok(());
    };
    let within = names[above - 1..].join(".");
    let added = crate::bytecode::missing::add_from_studio(&store, &within);
    result["filesPulled"] = json!(added.is_ok());
    if let Err(error) = added {
        result["filesError"] = json!(format!("{error:#}"));
    }
    Ok(())
}

fn creator_command(
    operation: u16,
    project: Option<&Path>,
    parameters: Value,
    bridge: Option<&BridgeConnectionArgs>,
    wait_job: Option<f64>,
) -> anyhow::Result<Value> {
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
        && let Some(id) = result["jobId"].as_str()
    {
        result["next"] = json!(format!("rbx js {id} --wait-seconds 120"));
    }
    if matches!(result["status"].as_str(), Some("failed" | "cancelled")) {
        result["ok"] = json!(false);
        print_json_output(&result, false)?;
        return Err(crate::app::output::ReportedFailure.into());
    }
    add_to_files(&mut result, project)?;
    Ok(result)
}

pub(crate) fn asset_insert_command(
    args: AssetInsertArgs,
    project: Option<&Path>,
) -> anyhow::Result<()> {
    let insert = |id: u64, name: Option<&String>| {
        let asset_type = named::inserted_kind(id, args.asset_type.as_deref())?;
        creator_command(
            op::ASSET_INSERT,
            project,
            json!({
                "assetId": id,
                "parentPath": args.parent,
                "name": name,
                "assetType": asset_type,
            }),
            Some(&args.bridge),
            args.wait_job,
        )
        .map_err(|error| named::insert_error(id, error))
    };
    if let [id] = args.asset_id[..] {
        return print_json_output(&insert(id.get(), args.name.first())?, false);
    }
    let mut failed = false;
    let inserted = (args.asset_id.iter().enumerate())
        .map(|(index, id)| {
            insert(id.get(), args.name.get(index)).unwrap_or_else(|error| {
                failed = true;
                json!({ "assetId": id, "error": format!("{error:#}") })
            })
        })
        .collect::<Vec<_>>();
    print_json_output(&json!({ "ok": !failed, "inserted": inserted }), false)?;
    if failed {
        return Err(crate::app::output::ReportedFailure.into());
    }
    Ok(())
}

pub(super) fn model_size(value: &str) -> anyhow::Result<[f64; 3]> {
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
    if args.kind != MadeKind::Mesh || args.image.is_some() {
        return print_job(super::studio_tool::generate(&args, project)?, project);
    }
    super::studio_tool::check(&args)?;
    if let Some(max_triangles) = args.max_triangles
        && !(12..=20_000).contains(&max_triangles)
    {
        anyhow::bail!("--max-triangles must be from 12 through 20000");
    }
    let made = creator_command(
        op::GENERATE_MODEL,
        project,
        json!({
            "prompt": args.prompt,
            "imageAssetId": args.image_asset_id.map(|id| id.get()),
            "parentPath": args.parent.as_deref().unwrap_or("Workspace"),
            "name": args.name.as_deref().unwrap_or("GeneratedModel"),
            "size": args.size.as_deref().map(model_size).transpose()?,
            "maxTriangles": args.max_triangles,
            "generateTextures": args.generate_textures,
            "parts": args.parts,
            "segmentation": args.segmentation,
            "anchored": args.unanchored.then_some(false),
        }),
        Some(&args.bridge),
        args.wait_job,
    )?;
    print_json_output(&made, false)
}

/// Prints what a tool of Studio answered, with what it made in the files.
fn print_job(mut answer: Value, project: Option<&Path>) -> anyhow::Result<()> {
    add_to_files(&mut answer, project)?;
    print_json_output(&answer, false)
}

pub(crate) fn job_status_command(
    args: JobStatusArgs,
    project: Option<&Path>,
) -> anyhow::Result<()> {
    if crate::studio::automation::roblox_tools::is_job(&args.job_id) {
        let answer = super::studio_tool::job_answer(project, &args.job_id, args.wait_seconds)?;
        return print_job(answer, project);
    }
    let job = creator_command(
        op::JOB_STATUS,
        project,
        json!({
            "jobId": args.job_id,
            "waitSeconds": args.wait_seconds,
        }),
        None,
        Some(args.wait_seconds),
    )?;
    print_json_output(&job, false)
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

/// The lines of a result entry: `FIRST-LAST`, or `LINE` where it has one.
fn lines_of(entry: &Value) -> String {
    let (first, last) = (&entry["startLine"], &entry["endLine"]);
    match first == last {
        true => first.to_string(),
        false => format!("{first}-{last}"),
    }
}

/// A long line cut short to what is around the byte `at`; a gap that pushes
/// code out of sight is given by its length.
fn excerpt(line: &str, at: usize) -> String {
    static GAP: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\s{16,}").expect("a pattern of this file"));
    let before = line[..line.floor_char_boundary(at)].char_indices().rev();
    let start = match at < HIT_TEXT_LIMIT / 2 {
        true => 0,
        false => before
            .take(HIT_TEXT_LIMIT / 4)
            .last()
            .map_or(0, |(from, _)| from),
    };
    let start = line[..start].trim_end().len();
    let text = GAP.replace_all(&line[start..], |gap: &regex::Captures| {
        format!(" [{} spaces] ", gap[0].len())
    });
    let mark = if start > 0 { "\u{2026}" } else { "" };
    match text.char_indices().nth(HIT_TEXT_LIMIT) {
        Some((cut, _)) => format!("{mark}{}\u{2026}", &text[..cut]),
        None => format!("{mark}{text}"),
    }
}

/// One hit as a `LINE: text` line, or a context line around a hit as
/// `LINE- text`, without the indentation and with a long line cut short.
/// `range` stands in for the line number of a hit on the first line of the
/// function it gives the lines of: `FIRST-LAST: text`.
fn push_hit_line(text: &mut String, hit: &Value, range: Option<&str>) {
    let whole = hit["text"].as_str().unwrap_or_default();
    let line = whole.trim();
    let mark = if hit["context"] == json!(true) {
        '-'
    } else {
        ':'
    };
    match range {
        Some(range) => text.push_str(&format!("{range}{mark} ")),
        None => {
            let line = hit["line"].as_str().map(str::to_string);
            let line = line.unwrap_or_else(|| hit["line"].to_string());
            text.push_str(&format!("{line}{mark} "));
        }
    }
    match line.char_indices().nth(HIT_TEXT_LIMIT) {
        Some(_) if hit["whole"] != json!(true) => {
            let indentation = whole.len() - whole.trim_start().len();
            let at = hit["at"].as_u64().unwrap_or(0) as usize;
            text.push_str(&excerpt(line, at.saturating_sub(indentation)));
        }
        _ => text.push_str(line),
    }
    push_mark(text, hit);
    text.push('\n');
}

/// What a search says of a hit or a script beside its text.
fn push_mark(text: &mut String, entry: &Value) {
    if let Some(mark) = entry.get("mark").and_then(Value::as_str) {
        text.push_str(&format!(" ({mark})"));
    }
}

/// One function of a `--fn` grep: a `FIRST-LAST name` line, then its source,
/// or its hit lines, with the lines around them for a long function, when
/// they come in place of the source; returns the number of lines after the
/// first.
fn push_function(text: &mut String, function: &Value) -> u64 {
    text.push_str(&format!(
        "{} {}\n",
        lines_of(function),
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
    let range = lines_of(function);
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
/// the hits of a function under the lines and name of that function, and a
/// hit outside every function that follows one under `top level`; returns the
/// number of source and hit lines.
fn push_script_lines(text: &mut String, result: &Value) -> u64 {
    if let Some(error) = result.get("parseError").and_then(Value::as_str) {
        text.push_str(&format!("does not parse ({error}); matching lines:\n"));
    }
    let mut lines = 0;
    let mut counted = None;
    let mut function_end = None;
    let mut functions = items(result, "functions").iter().peekable();
    let mut enclosing = items(result, "enclosing").iter().peekable();
    for hit in items(result, "hits") {
        let line = hit["line"].as_u64();
        while let Some(function) = functions.next_if(|next| next["startLine"].as_u64() < line) {
            lines += push_function(text, function);
            function_end = function["endLine"].as_u64();
        }
        let around = enclosing.next_if(|next| next["startLine"].as_u64() <= line);
        let is_hit = hit["context"] != json!(true);
        if let Some(function) = around {
            function_end = function["endLine"].as_u64();
        } else if is_hit && function_end.is_some() && function_end < line {
            text.push_str("top level\n");
            function_end = None;
        }
        push_enclosed_line(text, hit, around);
        if is_hit && counted != line {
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
/// of matching lines and its length, `path 3/210 lines`, or how many of its
/// matching lines the limit left, `path 5 of 98`.
fn push_script_row(text: &mut String, result: &Value) {
    text.push_str(result["path"].as_str().unwrap_or_default());
    if let Some(shown) = result.get("shown") {
        text.push_str(&format!(" {shown} of {}", result["count"]));
        push_mark(text, result);
        text.push('\n');
        return;
    }
    match (result.get("count"), result.get("lines")) {
        (Some(count), Some(lines)) => text.push_str(&format!(" {count}/{lines} lines")),
        (Some(count), None) => text.push_str(&format!(" {count}")),
        (None, Some(lines)) => text.push_str(&format!(" {lines} lines")),
        (None, None) => {}
    }
    push_mark(text, result);
    text.push('\n');
}

/// The scripts of which no line is shown, each folder with its scripts and
/// the number each has under `key`: `src/Server: Shop 12, Pets 3`.
fn push_counted_scripts(text: &mut String, results: &[&Value], key: &str) {
    let place = |result: &Value| {
        let path = result["path"].as_str().unwrap_or_default();
        let (folder, file) = path.rsplit_once('/').unwrap_or_default();
        let name = [".luau", ".lua", ".server", ".client"]
            .iter()
            .fold(file, |name, end| name.strip_suffix(end).unwrap_or(name));
        (folder.to_string(), name.to_string())
    };
    for scripts in results.chunk_by(|left, right| place(left).0 == place(right).0) {
        let names = scripts
            .iter()
            .map(|result| format!("{} {}", place(result).1, result[key]));
        let names = names.collect::<Vec<_>>().join(", ");
        text.push_str(&format!("{}: {names}\n", place(scripts[0]).0));
    }
}

/// The last line of a search whose rows are not all of its matches: how many
/// of them are shown, as a range of the matching lines after `--offset`. Of the
/// `scripts` in it `counted` show no line.
fn shown_line(value: &Value, scripts: usize, counted: usize, lines: u64) -> Option<String> {
    let truncated = value["truncated"] == json!(true);
    let unlisted = match value.get("unlistedScripts") {
        Some(scripts) => format!(", {scripts} more scripts have some"),
        None => String::new(),
    };
    let more = match truncated {
        true if counted * 2 > scripts => "; --in FOLDER, a longer text or -l N shows more",
        true => "; -l N shows more",
        false => "",
    };
    let more = format!("{unlisted}{more}");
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
    let (counted, shown) = results
        .iter()
        .partition::<Vec<_>, _>(|result| result["shown"] == json!(0));
    for result in &shown {
        push_script_row(&mut text, result);
        lines += push_script_lines(&mut text, result);
    }
    push_counted_scripts(&mut text, &counted, "count");
    if let Some(shown) = shown_line(value, results.len(), counted.len(), lines) {
        text.push_str(&shown);
        text.push('\n');
    }
    let sections = [
        (
            "byFolder",
            format!(
                "{} more may be loaded from their folder, which these scripts pass on whole:\n",
                value["inFolder"]
            ),
        ),
        (
            "byVariable",
            "these scripts require what a variable holds, which may be one of them:\n".to_owned(),
        ),
        (
            "byCaller",
            "made once for each call of a function that other scripts may call:\n".to_owned(),
        ),
        (
            "ids",
            "fixed ids, as many games have; look whether they are your own:\n".to_owned(),
        ),
    ];
    for (key, told) in sections {
        let results = items(value, key);
        if !results.is_empty() {
            text.push_str(&told);
        }
        for result in results {
            push_script_row(&mut text, result);
            push_script_lines(&mut text, result);
        }
    }
    if !items(value, "unprinted").is_empty() {
        text.push_str("also called, not printed:\n");
    }
    for unprinted in items(value, "unprinted") {
        text.push_str(&format!("{}\n", unprinted.as_str().unwrap_or_default()));
    }
    if let Some(harmless) = value.get("harmless") {
        let told = [
            ("once", "made once at the start"),
            (
                "ownInstance",
                "on what the function around them made or was given, which ends with it",
            ),
        ];
        let told = told.iter().filter(|(key, _)| harmless[key] != json!(0));
        let told = told.map(|(key, told)| format!("{} {told}", harmless[key]));
        text.push_str(&format!(
            "left out: {}\n",
            told.collect::<Vec<_>>().join(", ")
        ));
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

pub(crate) fn script_grep_command(
    args: ScriptGrepArgs,
    project: Option<&Path>,
) -> anyhow::Result<()> {
    let (root, source) = script_roots(project)?;
    if args.requires.is_some() || args.unrequired {
        return print_script_hits(super::requires::search(&root, &source, &args));
    }
    if args.remotes {
        return print_script_hits(super::remotes::remotes(&root, &source, &args));
    }
    if args.unkept {
        return print_script_hits(super::remotes::unkept(&root, &source, &args));
    }
    if args.untranslated {
        return print_script_hits(super::texts::untranslated(&root, &source, &args));
    }
    if args.backdoors {
        return print_script_hits(super::backdoors::backdoors(&root, &source, &args));
    }
    let mut texts = args.texts;
    let mut words = args.paths;
    match args.query {
        Some(word) if !texts.is_empty() => words.insert(0, word),
        query => texts.extend(query),
    }
    let request = json!({
        "query": texts,
        "words": words,
        "caseInsensitive": args.case_insensitive,
        "regex": args.regex,
        "count": args.count,
        "context": args.context,
        "beforeContext": args.before_context,
        "afterContext": args.after_context,
        "scope": args.scope,
        "limit": args.limit,
        "fn": args.functions && !args.count,
        "body": args.body && !args.count,
        "offset": args.offset,
        "not": args.not,
        "onlyMatching": args.only_matching,
        "word": args.word,
    });
    let text = crate::app::output::compact_text_output();
    print_script_hits(script_grep_shaped(&root, &source, &request, text))
}

/// Whether a query is written as a regular expression: with an escape, an
/// "or", a wildcard or an anchor.
fn reads_as_pattern(query: &str) -> bool {
    query.contains(['\\', '|'])
        || query.contains(".*")
        || query.contains(".+")
        || query.starts_with('^')
        || query.ends_with('$')
}

/// The first line of a long script that prints as its outline in place of its
/// source: its length, why its functions cannot be listed where it does not
/// parse, and how to read it.
fn outline_only_line(value: &Value) -> String {
    let total = &value["totalLines"];
    match value.get("parseError").and_then(Value::as_str) {
        Some(error) => format!(
            "{total} lines, does not parse ({error}): FILE:A-B reads a part, FILE --all everything\n"
        ),
        None => format!(
            "{total} lines, outline only: sr FILE:A-B or FILE:NAME reads a part, FILE --all everything\n"
        ),
    }
}

/// The names of the alike parts an outline row stands for, after the row's
/// own, as far as one line holds them, and the number of the others.
fn alike_text(names: &[Value]) -> String {
    let mut text = String::new();
    for (index, name) in names.iter().filter_map(Value::as_str).enumerate() {
        if text.len() + name.len() > HIT_TEXT_LIMIT {
            text.push_str(&format!(", \u{2026} +{}", names.len() - index));
            break;
        }
        text.push_str(&format!(", {name}"));
    }
    text
}

/// A script read as text: a line range as `FIRST-LAST/TOTAL` and its source,
/// an outline as `TOTAL lines` and one row per part, `FIRST-LAST
/// name(params)` for a function, indented one space per enclosing function,
/// and parts read by name each as `FIRST-LAST/TOTAL name` and its source, the
/// names nothing goes by first and the parts left out last. The outline that
/// stands in for a long script's source says so in its first line. A folder
/// gives the names and lengths of its scripts.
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
    let outlined = (functions.iter()).all(|function| function.get("source").is_none());
    let missing = items(value, "missing").iter().filter_map(Value::as_str);
    let mut text = missing.collect::<Vec<_>>().join("\n");
    if let Some(scripts) = value.get("folder").and_then(Value::as_array) {
        let name = &value["path"].as_str().unwrap_or_default();
        text = format!("{name} is a folder; its scripts and their lines, read one with sr NAME:\n");
        push_counted_scripts(&mut text, &scripts.iter().collect::<Vec<_>>(), "lines");
    } else if !text.is_empty() {
        text.push_str(if outlined {
            "; its outline instead\n"
        } else {
            "\n"
        });
    } else if value["outlineOnly"] == json!(true) {
        text.push_str(&outline_only_line(value));
    } else if outlined {
        text.push_str(&format!("{total} lines\n"));
    }
    for function in functions {
        let range = lines_of(function);
        let name = function["name"].as_str().unwrap_or_default();
        match function.get("source").and_then(Value::as_str) {
            Some(source) => text.push_str(&format!("{range}/{total} {name}\n{source}\n")),
            None => {
                let depth = function["depth"].as_u64().unwrap_or(0) as usize;
                text.push_str(&format!("{}{range} {name}", " ".repeat(depth)));
                if let Some(parameters) = function["parameters"].as_array() {
                    let parameters = parameters.iter().filter_map(Value::as_str);
                    let parameters = parameters.collect::<Vec<_>>().join(", ");
                    text.push_str(&format!("({parameters})"));
                }
                text.push_str(&alike_text(items(function, "alike")));
                text.push('\n');
            }
        }
    }
    if let [first, rest @ ..] = items(value, "others") {
        let first = first.as_str().unwrap_or_default();
        text.push_str(&format!("not shown: {first}{}\n", alike_text(rest)));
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

/// The names in a list, separated by the commas outside brackets and quotes.
fn listed_names(list: &str) -> Vec<&str> {
    let (mut open, mut quote) = (0usize, None);
    list.split(|ch| {
        match (quote, ch) {
            (Some(end), _) if ch == end => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(ch),
            (None, '(' | '[') => open += 1,
            (None, ')' | ']') => open = open.saturating_sub(1),
            _ => return ch == ',' && open == 0,
        }
        false
    })
    .map(str::trim)
    .collect()
}

/// A read target split into its path and the line ranges or the names after
/// its first `:` that is not a drive's, separated by commas.
pub(super) fn split_target(target: &str) -> (&str, LineRanges, Vec<&str>) {
    let parts = target
        .match_indices(':')
        .map(|(at, _)| (&target[..at], &target[at + 1..]))
        .find(|(_, suffix)| !suffix.starts_with(['/', '\\']))
        .filter(|(path, suffix)| !path.is_empty() && !suffix.is_empty());
    let (mut ranges, mut names) = (Vec::new(), Vec::new());
    let Some((path, suffix)) = parts else {
        return (target, ranges, names);
    };
    for part in listed_names(suffix) {
        match line_range(part) {
            Some(range) => ranges.push(range),
            None => names.push(part),
        }
    }
    (path, ranges, names)
}

/// The reads a command line asks for, in order: for each target its outline,
/// or the parts named after it and with `--fn`, and then one per line range. A
/// target with none of these is read whole or from `--start-line` to
/// `--end-line`.
fn read_requests(args: &ScriptReadArgs) -> anyhow::Result<Vec<Value>> {
    let mut requests = Vec::new();
    let targets = args.targets.iter().flat_map(|target| {
        let (paths, ranges, named) = split_target(target);
        let paths = paths.split(',').map(str::trim);
        paths.map(move |path| (target, path, ranges.clone(), named.clone()))
    });
    for (target, path, ranges, named) in targets {
        if (named.iter()).any(|name| name.starts_with(|first: char| first.is_ascii_digit())) {
            anyhow::bail!("{target} names no lines; a range is {path}:120-130 or {path}:120-");
        }
        if !ranges.is_empty() && (args.start_line.is_some() || args.end_line.is_some()) {
            anyhow::bail!(
                "{target} names its lines; give them there or with --start-line/--end-line, not both"
            );
        }
        let functions = args.functions.iter().map(String::as_str);
        let functions = functions.chain(named).collect::<Vec<_>>();
        if args.outline && !functions.is_empty() {
            anyhow::bail!(
                "{target} names a part to read and --outline lists every part; give one of them"
            );
        }
        if ranges.is_empty() || args.outline || !functions.is_empty() {
            requests.push(json!({
                "path": path,
                "startLine": args.start_line,
                "endLine": args.end_line,
                "outline": args.outline,
                "fn": functions,
            }));
        }
        for (first, last) in ranges {
            requests.push(json!({ "path": path, "startLine": first, "endLine": last }));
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
    let shared = mapping.scripts_named(name);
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
            Ok(value) => {
                failed |= value.get("missing").is_some();
                values.push(value);
            }
            Err(error) => {
                let shared = same_named(&mapping, request);
                if !shared.is_empty() {
                    let outline_from = outline_from.or(crate::app::output::compact_text_output()
                        .then_some(SHARED_NAME_OUTLINE_FROM_LINES));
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
        crate::app::output::emit_global_output(value, &script_read_text(value))?;
    } else {
        let text = values.iter().map(script_block_text);
        let text = text.collect::<Vec<_>>().join("\n");
        crate::app::output::emit_global_output(&json!({ "scripts": values }), &text)?;
    }
    if failed {
        return Err(crate::app::output::ReportedFailure.into());
    }
    Ok(())
}

pub(super) fn failure(message: impl Into<String>, next: &str) -> Failure {
    Failure::new("bad_req", message.into(), false, next)
}

pub(crate) fn has_script_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| matches!(extension, "lua" | "luau"))
}

/// The script files below a folder, in the order of their paths, and the
/// folders, itself among them.
pub(crate) fn source_tree(source: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    if !source.is_dir() {
        let script = source.is_file() && has_script_extension(source);
        return (script.then(|| source.into()).into_iter().collect(), vec![]);
    }
    let listing = Listing::of(source);
    let scripts = (listing.under(source).iter()).filter(|file| has_script_extension(file));
    let folders = listing.folders_under(source);
    (scripts.cloned().collect(), folders.to_vec())
}

pub(crate) fn script_files(source: &Path) -> Vec<PathBuf> {
    source_tree(source).0
}

/// The script files below each folder in turn, most of which stand in `source`.
pub(crate) fn script_files_below(source: &Path, folders: &[PathBuf]) -> Vec<PathBuf> {
    let listing = Listing::of(source);
    // One that is a link there is in no walk of `source`.
    let others = Listing::of_all(folders.iter().filter(|folder| !listing.lists(folder)));
    let files = folders
        .iter()
        .flat_map(|folder| match listing.lists(folder) {
            true => listing.under(folder),
            false => others.under(folder),
        });
    let scripts = files.filter(|file| has_script_extension(file));
    scripts.cloned().collect()
}

/// The name a script file goes by without its folder: its file name without
/// the role suffix and the extension (`Shop` for `Shop.server.luau`), and for
/// an `init` file the name of its folder.
fn script_name(path: &Path, naming: &config::ProjectScriptNaming) -> Option<String> {
    let file_name = path.file_name()?.to_str()?;
    match infer_source_script(file_name, naming) {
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
pub(super) fn path_names(path: &str, dotted: bool, any_case: bool) -> Vec<String> {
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
pub(super) fn first_reading<T>(
    name: &str,
    mut found: impl FnMut(&[String], bool) -> Vec<T>,
) -> Vec<T> {
    for (dotted, any_case) in [(false, false), (true, false), (false, true), (true, true)] {
        let found = found(&path_names(name, dotted, any_case), any_case);
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

/// Whether a project path ends with the names `wanted`.
fn ends_with(path: &str, wanted: &[String], any_case: bool) -> bool {
    let mut names = path.rsplit('/');
    wanted.iter().rev().all(|wanted| {
        let name = names.next().unwrap_or_default();
        !wanted.is_empty() && (name == wanted || any_case && name.to_lowercase() == *wanted)
    })
}

impl ScriptMapping<'_> {
    pub(super) fn tree(&self) -> &(Vec<PathBuf>, Vec<PathBuf>) {
        self.tree.get_or_init(|| {
            let (mut scripts, mut folders) = source_tree(self.source);
            let mut mapped = self.mapped_sources().unwrap_or_default();
            mapped.retain(|source| {
                !source.starts_with(self.source) && !self.source.starts_with(source)
            });
            for source in mapped {
                let (more_scripts, more_folders) = source_tree(&source);
                scripts.extend(more_scripts);
                folders.extend(more_folders);
            }
            scripts.sort();
            (scripts, folders)
        })
    }

    /// The files and folders that the project's tree maps.
    fn mapped_sources(&self) -> anyhow::Result<Vec<PathBuf>> {
        let Some(loaded) = config::try_load_project(None, Some(self.root))? else {
            return Ok(Vec::new());
        };
        let mappings = config::project_target_source_mappings(&loaded, false)?.into_iter();
        let mut sources = mappings
            .map(|mapping| match mapping.source.strip_prefix(&loaded.root) {
                Ok(source) => self.root.join(source),
                Err(_) => mapping.source,
            })
            .collect::<Vec<_>>();
        sources.sort();
        sources.dedup();
        Ok(sources)
    }

    fn naming(&self) -> &config::ProjectScriptNaming {
        self.naming.get_or_init(|| script_naming(self.root))
    }

    /// Something typed as a path as the project path it stands for, without a
    /// leading `./` and a trailing slash.
    fn project_path(&self, typed: &str) -> String {
        project_path(self.root, typed)
            .trim_start_matches("./")
            .trim_end_matches('/')
            .to_string()
    }

    /// The script files that go by `name`: by the end of their path or their
    /// name, with or without the last folders it lies in (`Shop`, `Ui/Shop`,
    /// `Ui.Shop`, `ServerScriptService/Services/Shop`), also as the file is named
    /// (`Shop.server.luau`, `Shop.server`, `init.server`). A script that shares its name with one beside it has a number in its
    /// file's name (`Shop_2`) and goes by its own name as well.
    pub(super) fn scripts_named(&self, name: &str) -> Vec<PathBuf> {
        self.named_in(&self.tree().0, name)
    }

    /// Those of `files` that go by `name`.
    fn named_in(&self, files: &[PathBuf], name: &str) -> Vec<PathBuf> {
        let naming = self.naming();
        let asked = name.to_lowercase();
        let own_name = |path: &Path, file: &str| {
            let (own, number) = file.rsplit_once('_')?;
            if number.parse::<usize>().is_err() || !asked.ends_with(&own.to_lowercase()) {
                return None;
            }
            let mapped = mapped_name(self.built().ok()?, &relative(self.root, path)) == Some(own);
            mapped.then(|| own.to_string())
        };
        let named = files.iter().filter_map(|path| {
            let file = path.file_name()?.to_str()?;
            let script = crate::editor::paths::infer_source_script(file, naming);
            let of_folder = matches!(script, Some((_, None, _)));
            let holder = path.ancestors().nth(if of_folder { 2 } else { 1 })?;
            let name = script_name(path, naming)?;
            let role = path.file_stem()?.to_str()?.strip_prefix("init");
            let role = role.filter(|_| of_folder);
            let role = role.map(|role| format!("{name}{role}"));
            let names = [own_name(path, &name), role, Some(name)];
            let holder = relative(self.root, holder);
            let names = names.into_iter().flatten();
            let names = names.map(move |name| format!("{holder}/{name}"));
            let filed = [path.clone(), path.with_extension("")];
            let filed = filed.map(|path| relative(self.root, &path));
            Some(names.chain(filed).map(move |name| (path, name)))
        });
        let named = named.flatten().collect::<Vec<_>>();
        first_reading(&self.project_path(name), |wanted, any_case| {
            let found = named.iter();
            let found = found.filter(|(_, path)| ends_with(path, wanted, any_case));
            let mut found = found.map(|(path, _)| (*path).clone()).collect::<Vec<_>>();
            found.dedup();
            found
        })
    }

    /// The folders `name` is the end of, as project paths.
    fn folders_named(&self, name: &str) -> Vec<String> {
        let folders = self.tree().1.iter().map(|path| relative(self.root, path));
        let folders = folders.collect::<Vec<_>>();
        first_reading(&self.project_path(name), |wanted, any_case| {
            let found = folders.iter();
            let found = found.filter(|path| ends_with(path, wanted, any_case));
            found.cloned().collect()
        })
    }

    /// The scripts and folders whose names are nearest to one nothing goes by,
    /// as the end of an error.
    pub(super) fn nearest(&self, name: &str) -> String {
        let (scripts, folders) = self.tree();
        let scripts =
            (scripts.iter()).filter_map(|path| Some((script_name(path, self.naming())?, path)));
        let folders = (folders.iter())
            .filter_map(|path| Some((path.file_name()?.to_str()?.to_string(), path)));
        let named = scripts.chain(folders).collect::<Vec<_>>();
        let file = name.rsplit(['/', '\\']).next().unwrap_or(name);
        let named_file = |file: &str| {
            let script = crate::editor::paths::infer_source_script(file, self.naming());
            script.and_then(|(_, name, _)| name)
        };
        let wanted = named_file(file).or_else(|| {
            let named = named_file(&format!("{file}.luau"))?;
            Some(named.rsplit('.').next()?.to_owned())
        });
        let wanted = wanted.as_deref().unwrap_or(file);
        let names = named.iter().map(|(name, _)| name.as_str());
        let near = crate::bytecode::closest_property_names(wanted, names);
        let near = near.iter().flat_map(|near| {
            let alike = named.iter();
            alike.filter(|(name, _)| name.eq_ignore_ascii_case(near))
        });
        let near = near.map(|(_, path)| path.as_path()).collect::<Vec<_>>();
        // The script of a folder stands for it.
        let stood_for = |path: &Path| near.iter().any(|other| other.parent() == Some(path));
        let paths = near.iter().filter(|path| !stood_for(path));
        let paths = paths.take(NAMED_SCRIPTS_LISTED);
        let paths = paths.map(|path| relative(self.root, path));
        match paths.collect::<Vec<_>>().join(", ").as_str() {
            "" => String::new(),
            nearest => format!("; nearest: {nearest}"),
        }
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
    one_script(&ScriptMapping::new(root, source), name, command)
}

fn one_script(
    mapping: &ScriptMapping,
    name: &str,
    command: &str,
) -> Result<Option<PathBuf>, String> {
    let root = mapping.root;
    let mut named = mapping.scripts_named(name);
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
    if has_script_extension(Path::new(name)) {
        return Ok(vec![script_named(&root, &source, name)?]);
    }
    let mapping = ScriptMapping::new(&root, &source);
    if let Some(path) = one_script(&mapping, name, "ck").map_err(anyhow::Error::msg)? {
        return Ok(vec![path]);
    }
    let places = named_places(&mapping, name).map_err(|failure| anyhow::anyhow!(failure.0.m))?;
    if places.is_empty() {
        anyhow::bail!(
            "No file, folder or script is named {name}, and no script lies below an instance at that path{}",
            mapping.nearest(name)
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
    let texts = match value.as_array() {
        Some(texts) => texts.iter().map(Value::as_str).collect::<Option<_>>()?,
        None => vec![value.as_str()?],
    };
    let words = texts
        .into_iter()
        .flat_map(|text| text.split(|ch: char| ch == ',' || ch.is_whitespace()));
    let words = words.filter(|word| !word.is_empty());
    Some(words.map(str::to_string).collect())
}

/// The scripts that hold every keyword, each with its first matching lines;
/// those that hold them in their name come first. Where none does, `note` says
/// how many hold each.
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
        .map(|keyword| (keyword.to_ascii_lowercase(), keyword))
        .collect::<Vec<_>>();
    let limit = request.limit.unwrap_or(25).clamp(1, 100);
    let naming = script_naming(root);
    let mut holding = vec![0; needles.len()];
    let mut found = Vec::new();
    let mapping = ScriptMapping::new(root, source);
    for path in &mapping.tree().0 {
        let source = read_script(path, "script-search")?;
        let relative = relative(root, path);
        let searchable = format!("{relative}\n{source}").to_ascii_lowercase();
        let mut holds_all = true;
        for ((needle, _), holding) in needles.iter().zip(&mut holding) {
            let holds = searchable.contains(needle);
            *holding += usize::from(holds);
            holds_all &= holds;
        }
        if !holds_all {
            continue;
        }
        let lines = source
            .lines()
            .enumerate()
            .filter(|(_, line)| {
                let line = line.to_ascii_lowercase();
                needles.iter().any(|(needle, _)| line.contains(needle))
            })
            .take(5)
            .map(|(index, line)| json!({ "line": index + 1, "text": line }))
            .collect::<Vec<_>>();
        let mut result = json!({ "path": relative, "matches": lines });
        if text {
            result["lines"] = json!(source.lines().count());
        }
        let name = script_name(path, &naming).unwrap_or_default();
        let name = name.to_ascii_lowercase();
        let in_name = needles.iter().all(|(needle, _)| name.contains(needle));
        found.push((!in_name, result));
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
    if total_matches == 0 && needles.len() > 1 {
        let counts = needles.iter().zip(&holding);
        let counts = counts.map(|((_, keyword), holding)| format!("{keyword} {holding}"));
        let counts = counts.collect::<Vec<_>>().join(", ");
        let note = format!("no script holds all of these; the number that holds each: {counts}");
        result["note"] = json!(note);
    }
    Ok(result)
}

/// The script file at a path in the project or in what it maps beside itself.
fn resolve_script(mapping: &ScriptMapping, requested: &str) -> Result<PathBuf, Failure> {
    let root = mapping.root;
    let path = canonical_path(&root.join(requested))
        .map_err(|_| failure(format!("{requested} does not exist"), "script-read"))?;
    let reach = reach_of(root);
    let root = canonical_path(root)
        .map_err(|error| failure(format!("Failed to resolve project root: {error}"), "bind"))?;
    note_reach(&root, reach);
    let path = as_in_project(&root, path);
    let is_the_projects = path.strip_prefix(&root).is_ok_and(|below| {
        !below.starts_with("..")
            || (mapping.mapped_sources().unwrap_or_default().iter())
                .filter_map(|source| source.strip_prefix(mapping.root).ok())
                .any(|source| below.starts_with(source))
    });
    if !is_the_projects || !has_script_extension(&path) {
        let message = format!(
            "{requested} is not a .lua or .luau file inside the project {}",
            root.display()
        );
        return Err(failure(message, "script-read"));
    }
    Ok(path)
}

/// Adds every instance at the path `rest`, with dots or slashes, below `node`
/// to `instances`. A name may hold either, so every child whose name starts
/// the rest of the path is followed, and `Name[2]` is the second child of that
/// name.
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
        } else if let Some(tail) = tail.strip_prefix(['.', '/', '\\']) {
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

/// The instance path the sourcemap gives a file to, whose path is in small
/// letters.
fn mapped_path(node: &SourcemapNode, file: &str) -> Option<String> {
    (node.children.iter()).find_map(|child| {
        let mut paths = child.file_paths.iter();
        if paths.any(|path| path.replace('\\', "/").to_lowercase() == file) {
            return Some(child.name.clone());
        }
        let below = mapped_path(child, file)?;
        Some(format!("{}.{below}", child.name))
    })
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

/// Whether the name `sanitized_name` gives an instance is that of a file or a
/// folder, which numbers one of several.
fn is_numbered(sanitized: &str, file: &str) -> bool {
    file.strip_prefix(sanitized).is_some_and(|rest| {
        let number = rest.strip_prefix('_');
        rest.is_empty() || number.is_some_and(|number| number.parse::<usize>().is_ok())
    })
}

/// Whether a name of an instance path is the name of a file or a folder,
/// which leaves out what a file name cannot hold and numbers one of several.
pub(super) fn is_filed_as(name: &str, file: &str) -> bool {
    is_numbered(&sanitized_name(name), file)
}

/// Whether the names of `place` could be those of an instance path, and if so,
/// whether they are.
fn names_place(requested: &str, place: &[String]) -> Option<bool> {
    let (file, below) = place.split_first()?;
    let ends = requested.match_indices(PATH_SEPARATORS).map(|(at, _)| at);
    let ends = ends.chain([requested.len()]);
    let named = ends.filter(|end| is_filed_as(&requested[..*end], file));
    let named = named.filter_map(|end| {
        let same = &requested[..end] == file;
        match requested.get(end + 1..) {
            None => below.is_empty().then_some(same),
            Some(rest) => names_place(rest, below).map(|below| below && same),
        }
    });
    named.max()
}

const PATH_SEPARATORS: [char; 3] = ['.', '/', '\\'];

/// A script file whose names could be those of the instance path asked for.
struct Filed {
    file: String,
    /// The names are the same, and the project has no rule for the file.
    same: bool,
}

/// The project's scripts for one command: its files and folders, and the
/// sourcemap built from the stores and source files.
pub(crate) struct ScriptMapping<'a> {
    pub(super) root: &'a Path,
    source: &'a Path,
    built: OnceCell<SourcemapNode>,
    tree: OnceCell<(Vec<PathBuf>, Vec<PathBuf>)>,
    naming: OnceCell<config::ProjectScriptNaming>,
    placed: OnceCell<Placed>,
}

/// What the project says of its script files, read once for every instance path
/// that is asked for.
struct Placed {
    loaded: Option<config::LoadedProject>,
    files: Vec<PlacedFile>,
}

struct PlacedFile {
    file: PathBuf,
    /// The file or folder of the project's tree that it belongs to.
    source: PathBuf,
    /// None for what the tree names itself, whatever its file is called.
    name: Option<String>,
    /// At each of its places in the project's tree, the names of the instances
    /// that lead to it.
    places: OnceCell<Vec<Vec<String>>>,
}

/// Nobody waits until the tree of a big place is freed.
impl Drop for ScriptMapping<'_> {
    fn drop(&mut self) {
        if let Some(built) = self.built.take() {
            rayon::spawn(move || drop(built));
        }
    }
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
    pub(crate) fn new(root: &'a Path, source: &'a Path) -> Self {
        Self {
            root,
            source,
            built: OnceCell::new(),
            tree: OnceCell::new(),
            naming: OnceCell::new(),
            placed: OnceCell::new(),
        }
    }

    fn placed(&self) -> anyhow::Result<&Placed> {
        if let Some(placed) = self.placed.get() {
            return Ok(placed);
        }
        let mapped = self.mapped_sources()?;
        let loaded = config::try_load_project(None, Some(self.root))?;
        let files = self.tree().0.iter().map(|file| {
            let above = mapped.iter().filter(|source| file.starts_with(source));
            let source = above.max_by_key(|source| source.components().count());
            let source = source.map_or(self.source, PathBuf::as_path);
            let named_there = file == source || file.parent() == Some(source);
            let name = || script_name(file, self.naming()).unwrap_or_default();
            PlacedFile {
                file: file.clone(),
                source: source.to_path_buf(),
                name: (!named_there).then(name),
                places: OnceCell::new(),
            }
        });
        let files = files.collect();
        let loaded = loaded.filter(|loaded| loaded.root == self.root);
        Ok(self.placed.get_or_init(|| Placed { loaded, files }))
    }

    /// Whether the project itself maps a file to the service `requested`, the
    /// only way for a script to stand at the top of the place.
    fn maps_service(&self, requested: &str) -> bool {
        let service = requested.split('[').next().unwrap_or(requested);
        config::try_load_project(None, Some(self.root))
            .ok()
            .flatten()
            .filter(|loaded| loaded.root == self.root)
            .is_some_and(|loaded| {
                let node = loaded.project.tree.get(service);
                node.is_some_and(|node| node.path.is_some())
                    || (loaded.project.mounts.iter())
                        .any(|mount| mount.target.segments() == [service])
            })
    }

    /// The file of the script at an instance path. Where one file alone lies
    /// there by its names, no sourcemap is built to find it.
    fn file(&self, requested: &str) -> Result<String, Failure> {
        let filed = self.filed_at(requested);
        let mut filed = filed.map_err(|error| failure(format!("{error:#}"), "script-read"))?;
        match filed.as_slice() {
            [Filed { same: true, .. }] => Ok(filed.remove(0).file),
            _ => mapped_script(self.built()?, requested).map(str::to_string),
        }
    }

    /// The file of the script that Studio names by its instance path, the first
    /// of several.
    pub(crate) fn first_file(&self, named: &str) -> Option<String> {
        let mut filed = self.filed_at(named).ok()?;
        if let Some(first) = filed.iter().position(|filed| filed.same) {
            return Some(filed.swap_remove(first).file);
        } else if filed.is_empty() {
            return None;
        }
        let mut instances = Vec::new();
        mapped_instances(self.built().ok()?, named, &mut instances);
        let mut files = instances.iter().flat_map(|instance| &instance.file_paths);
        let file = files.find(|file| has_script_extension(Path::new(file)));
        file.cloned()
    }

    /// Whether the files alone tell of a module at an instance path.
    pub(super) fn has_module_at(&self, path: &str) -> bool {
        let filed = self.filed_at(path).unwrap_or_default();
        filed.iter().filter(|filed| filed.same).any(|filed| {
            let name = Path::new(&filed.file)
                .file_name()
                .and_then(|name| name.to_str());
            name.and_then(|name| infer_source_script(name, self.naming()))
                .is_some_and(|(class, ..)| class == "ModuleScript")
        })
    }

    /// The script files whose names could be those of an instance path.
    fn filed_at(&self, requested: &str) -> anyhow::Result<Vec<Filed>> {
        let requested = requested.strip_prefix("game.").unwrap_or(requested);
        let ends = requested.match_indices(PATH_SEPARATORS);
        let ends = ends.map(|(at, _)| &requested[at + 1..]).chain([requested]);
        let ends = ends.map(sanitized_name).collect::<Vec<_>>();
        let Placed { loaded, files } = self.placed()?;
        let mut filed = Vec::new();
        for placed in files {
            let ends = |name: &String| ends.iter().any(|end| is_numbered(end, name));
            if !placed.name.as_ref().is_none_or(ends) {
                continue;
            }
            let places = self.places_of(loaded.as_ref(), placed)?.iter();
            let named = places.filter_map(|place| names_place(requested, place));
            let Some(same) = named.max() else {
                continue;
            };
            let PlacedFile { file, source, .. } = placed;
            let by_name = match loaded {
                Some(loaded) => config::goes_by_its_name(loaded, source, file)?,
                None => true,
            };
            filed.push(Filed {
                file: relative(self.root, file),
                same: same && by_name,
            });
        }
        Ok(filed)
    }

    fn places_of<'p>(
        &self,
        loaded: Option<&config::LoadedProject>,
        placed: &'p PlacedFile,
    ) -> anyhow::Result<&'p [Vec<String>]> {
        if let Some(places) = placed.places.get() {
            return Ok(places);
        }
        let places = match loaded {
            Some(loaded) => config::project_source_to_staged_relatives(loaded, &placed.file)?,
            None => (placed.file.strip_prefix(self.source).iter())
                .map(|place| place.to_path_buf())
                .collect(),
        };
        let places = places.iter().filter_map(|place| self.names_of(place));
        let places = places.collect();
        Ok(placed.places.get_or_init(|| places))
    }

    /// The names of the instances that lead to the script at a `place` of the
    /// project's tree.
    fn names_of(&self, place: &Path) -> Option<Vec<String>> {
        let names = place.iter().map(|name| name.to_str().map(str::to_string));
        let mut names = names.collect::<Option<Vec<_>>>()?;
        if has_script_extension(place) {
            let (_, name, _) = infer_source_script(&names.pop()?, self.naming())?;
            names.extend(name);
        }
        Some(names)
    }

    /// The instance path of the script at a file.
    pub(super) fn instance_path(&self, file: &Path) -> Result<Option<String>, Failure> {
        let file = path_to_sourcemap_relative(self.root, file).to_lowercase();
        Ok(mapped_path(self.built()?, &file))
    }

    /// The scripts whose path `is_asked` for, with their texts.
    pub(super) fn texts(
        &self,
        is_asked: impl Fn(&str) -> bool,
    ) -> Result<Vec<(String, String)>, Failure> {
        let files = self.tree().0.iter();
        let files = files.map(|file| (relative(self.root, file), file));
        let files = files.filter(|(path, _)| is_asked(path)).collect::<Vec<_>>();
        files
            .into_par_iter()
            .map(|(path, file)| Ok((path, read_script(file, "script-grep")?)))
            .collect()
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

/// The script file a read names, tried in this order: a file path, an
/// instance path (`ServerScriptService.Main`) that the project's script
/// mapping leads to a file, and what one script alone goes by (`Main`,
/// `Ui/Main`, `Main.server.luau`). A request without a dot could only be an
/// instance at the top of the place. No script is there unless the project
/// maps a whole service, so without such a mapping the name is looked up first
/// and the script mapping is not loaded for it.
pub(super) fn resolve_read_target(
    mapping: &ScriptMapping,
    requested: &str,
) -> Result<PathBuf, Failure> {
    let root = mapping.root;
    let path = mapping.project_path(requested);
    if root.join(&path).is_file() {
        return resolve_script(mapping, &path);
    }
    let named = || match one_script(mapping, requested, "sr") {
        Ok(Some(path)) => resolve_script(mapping, &path.to_string_lossy()).map(Some),
        Ok(None) => Ok(None),
        Err(shared) => Err(failure(shared, "script-read")),
    };
    let is_script = has_script_extension(Path::new(requested));
    let is_path = is_script || requested.contains(['/', '\\']);
    let name_first = is_path || !requested.contains('.') && !mapping.maps_service(requested);
    if name_first && let Some(path) = named()? {
        return Ok(path);
    }
    let above = is_path.then(|| find_experience_root(root).ok().flatten());
    if let Some(above) = above.flatten()
        && above.join(&path).exists()
        && !root.join(&path).exists()
    {
        let message = format!(
            "{requested} is not in the chosen place, {}; leave --place out to take the place from the path",
            root.display()
        );
        return Err(failure(message, "script-read"));
    }
    if is_script {
        let nearest = mapping.nearest(requested);
        let message = format!("No script file is at {requested}{nearest}");
        return Err(failure(message, "script-read"));
    }
    let unmapped = match mapping.file(requested) {
        Ok(file) => return resolve_script(mapping, &file),
        Err(unmapped) => unmapped,
    };
    if !name_first && let Some(path) = named()? {
        return Ok(path);
    }
    let nearest = mapping.nearest(requested);
    Err(failure(format!("{}{nearest}", unmapped.0.m), "script-read"))
}

/// The script file that an edit or a check names, as a read does.
pub(crate) fn script_named(root: &Path, source: &Path, requested: &str) -> anyhow::Result<PathBuf> {
    resolve_read_target(&ScriptMapping::new(root, source), requested)
        .map_err(|failure| anyhow::anyhow!(failure.0.m))
}

/// The script `requested` names, by any form a read takes, of those the
/// project has, else of `removed`, which it had.
pub(crate) fn script_there_or_removed(
    root: &Path,
    source: &Path,
    requested: &str,
    removed: &[PathBuf],
) -> anyhow::Result<PathBuf> {
    let mapping = ScriptMapping::new(root, source);
    let missing = match resolve_read_target(&mapping, requested) {
        Ok(path) => return Ok(path),
        Err(missing) => missing,
    };
    match mapping.named_in(removed, requested).as_slice() {
        [] => anyhow::bail!(missing.0.m),
        [path] => Ok(path.clone()),
        paths => {
            let paths = paths.iter().map(|path| relative(root, path));
            anyhow::bail!(
                "{requested} names {} removed scripts: {}; pass one by its path",
                paths.len(),
                paths.collect::<Vec<_>>().join(", ")
            )
        }
    }
}

/// The script file a read names. A name several scripts share means the one that
/// has most of what is in `names`, or where none has any of it, the one with the
/// names nearest to them.
fn resolve_read(
    mapping: &ScriptMapping,
    requested: &str,
    names: &[String],
) -> Result<PathBuf, Failure> {
    resolve_read_target(mapping, requested).or_else(|mut error| {
        if names.is_empty() {
            return Err(error);
        }
        let scripts = mapping.scripts_named(requested).into_iter().map(|path| {
            let parts = fs::read_to_string(&path).ok();
            let parts = parts.and_then(|code| luau_parts(&code).ok());
            let parts = parts.unwrap_or_default();
            let missing = named_parts(&parts, names).missing;
            let far = missing.iter();
            let far = far.filter(|name| nearest_parts(parts.iter(), name).is_empty());
            ((missing.len(), far.count()), path)
        });
        let mut scripts = scripts.collect::<Vec<_>>();
        scripts.sort();
        match scripts.as_slice() {
            [((missing, far), path), rest @ ..]
                if *far < names.len()
                    && rest.iter().all(|(other, _)| *other > (*missing, *far)) =>
            {
                return Ok(path.clone());
            }
            [((missing, _), _), ..] if *missing == names.len() => {
                error.0.m = format!("None has {}: {}", names.join(" or "), error.0.m);
            }
            _ => {}
        }
        Err(error)
    })
}

/// The scripts of the folder a read names in place of a script, each with its
/// number of lines; `None` where it names no folder or several scripts.
fn read_folder(mapping: &ScriptMapping, requested: &str) -> Result<Option<Value>, Failure> {
    if !mapping.scripts_named(requested).is_empty() {
        return Ok(None);
    }
    let places = named_places(mapping, requested)?;
    let scripts = mapping.tree().0.iter().filter_map(|file| {
        let path = relative(mapping.root, file);
        let below = places.iter().any(|place| in_scope(&path, place));
        let lines = below.then(|| fs::read_to_string(file).ok())??;
        Some(json!({ "path": path, "lines": lines.lines().count() }))
    });
    let scripts = scripts.collect::<Vec<_>>();
    let path = match places.as_slice() {
        [place] if !place.is_empty() => place,
        _ => requested,
    };
    Ok((!scripts.is_empty()).then(|| json!({ "path": path, "folder": scripts })))
}

/// `Module.Function`, as a script calls it, read as `Module:Function`.
fn resolve_dotted(mapping: &ScriptMapping, requested: &str) -> Option<(PathBuf, String)> {
    if has_script_extension(Path::new(requested)) {
        return None;
    }
    requested.rmatch_indices('.').find_map(|(at, _)| {
        let name = requested[at + 1..].to_owned();
        let path = resolve_read(mapping, &requested[..at], std::slice::from_ref(&name));
        Some((path.ok()?, name))
    })
}

/// One read of a script. With `outline_from`, a script of that many lines or
/// more that is asked for without lines, outline or function names returns
/// its outline, marked `outlineOnly`, in place of its source, or its first
/// `outline_from` lines where an outline has nothing to list.
fn script_read_with(
    mapping: &ScriptMapping,
    parameters: &Value,
    outline_from: Option<usize>,
) -> Result<Value, Failure> {
    let root = mapping.root;
    let mut request: ScriptRead = serde_json::from_value(parameters.clone()).map_err(|error| {
        failure(
            format!("Invalid script-read payload: {error}"),
            "script-read",
        )
    })?;
    let ranged = request.start_line.is_some() || request.end_line.is_some();
    let path = match resolve_read(mapping, &request.path, &request.functions) {
        Ok(path) => path,
        Err(error) => {
            if let Some(folder) = read_folder(mapping, &request.path)? {
                return Ok(folder);
            }
            let whole = !ranged
                && !request.outline
                && request.functions.is_empty()
                && mapping.scripts_named(&request.path).is_empty();
            let dotted = whole.then(|| resolve_dotted(mapping, &request.path));
            let (path, name) = dotted.flatten().ok_or(error)?;
            request.functions.push(name);
            path
        }
    };
    let source = read_script(&path, "script-read")?;
    let lines = source.lines().collect::<Vec<_>>();
    if request.outline || !request.functions.is_empty() {
        return script_read_functions(&relative(root, &path), &source, &lines, &request);
    }
    if !ranged && let Some(from) = outline_from.filter(|from| lines.len() >= *from) {
        let outline = outline_in_place_of_source(&relative(root, &path), &source, lines.len());
        if outline["functions"] != json!([]) {
            return Ok(outline);
        }
        request.end_line = Some(from);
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

/// One part of a script as a result entry: its name and lines, and under
/// `key` its `source` or the `hits` returned in place of it.
fn part_entry(part: &LuauPart, key: &str, value: Value) -> Value {
    let mut entry = json!({
        "name": part.name,
        "startLine": part.first_line,
        "endLine": part.last_line,
    });
    entry[key] = value;
    entry
}

/// The source of a part: the script's lines from its first through its last.
fn part_source(part: &LuauPart, lines: &[&str]) -> Value {
    json!(lines[part.first_line - 1..part.last_line].join("\n"))
}

/// The parts that go by `name` as it is written, else in any letter case.
fn parts_named<'a>(parts: &'a [LuauPart], name: &str) -> Vec<&'a LuauPart> {
    let named = |any_case| {
        let named = parts.iter().filter(|part| part.is_named(name, any_case));
        named.collect::<Vec<_>>()
    };
    let exact = named(false);
    match exact.is_empty() {
        true => named(true),
        false => exact,
    }
}

/// The names nearest to one no part goes by, as the end of an error.
fn nearest_parts<'a>(parts: impl Iterator<Item = &'a LuauPart>, name: &str) -> String {
    let qualified = name.contains(['.', ':']);
    let names = parts.map(|part| match qualified {
        true => part.name.as_str(),
        false => part.last_segment(),
    });
    match crate::bytecode::closest_property_names(name, names).as_slice() {
        [] => String::new(),
        nearest => format!("; nearest: {}", nearest.join(", ")),
    }
}

/// The parts some names ask for.
#[derive(Default)]
struct NamedParts<'a> {
    /// Each once and in source order.
    asked: Vec<&'a LuauPart>,
    /// The ones left out that go by one of the names as well.
    others: Vec<&'a LuauPart>,
    /// The names nothing goes by.
    missing: Vec<&'a str>,
}

/// The parts `names` ask for. A name means the functions that go by it, else
/// the callbacks, else the values and tables.
fn named_parts<'a>(parts: &'a [LuauPart], names: &'a [String]) -> NamedParts<'a> {
    let mut found = NamedParts::default();
    let kind = |part: &LuauPart| part.part.min(Part::Key);
    for name in names {
        let named = parts_named(parts, name);
        let first = named.iter().map(|part| kind(part)).min();
        if first.is_none() {
            found.missing.push(name);
        }
        let (asked, others) = named
            .into_iter()
            .partition::<Vec<_>, _>(|part| Some(kind(part)) == first);
        found.asked.extend(asked);
        found.others.extend(others);
    }
    found.asked.sort_by_key(|part| std::ptr::from_ref(*part));
    found.asked.dedup_by(|a, b| std::ptr::eq(*a, *b));
    let printed = |other: &LuauPart| {
        let mut asked = found.asked.iter();
        asked.any(|part| part.holds(other.first_line) && part.holds(other.last_line))
    };
    found.others.retain(|other| !printed(other));
    found
}

/// Adds the rows of an outline for `keys`, tables with everything below them,
/// to `rows`: one per table or key, none for a small table, a key that holds
/// a function, which has its own row, and a value without a key, unless it
/// takes several lines and each in the table has a text of its own to go by
/// (`List[Name="Sword"]`). A table of `opened_from` lines or more gives the
/// rows of its keys instead, where it has any. Neighbors of one line each
/// share a row, and so do more than `OUTLINE_ALIKE_ROWS` of any length.
fn key_rows<'a>(
    keys: &[&'a LuauPart],
    functions: &[&LuauPart],
    opened_from: usize,
    rows: &mut Vec<Vec<&'a LuauPart>>,
) {
    let mut texts = std::collections::HashSet::new();
    let mut items = keys
        .iter()
        .filter(|key| key.part == Part::Item && key.depth == keys[0].depth);
    let told_apart =
        items.all(|item| item.last_segment().contains('=') && texts.insert(&item.name));
    let mut runs: Vec<Vec<&LuauPart>> = vec![Vec::new()];
    let mut rest = keys;
    while let [key, after @ ..] = rest {
        let below = after.iter().take_while(|inner| inner.depth > key.depth);
        let (inner, next) = after.split_at(below.count());
        rest = next;
        let (listed, opened) = (rows.len(), key.line_count() >= opened_from);
        if opened {
            key_rows(inner, functions, opened_from, rows);
        }
        let small = key.depth == 0 && key.line_count() < OUTLINE_TABLE_LINES;
        let named = functions
            .iter()
            .any(|function| key.holds(function.first_line));
        if rows.len() > listed || small || named {
            runs.push(Vec::new());
        } else if (opened || key.part == Part::Key || told_apart && key.line_count() > 1)
            && let Some(run) = runs.last_mut()
        {
            run.push(key);
        }
    }
    for run in runs {
        let alike = |a: &&LuauPart, b: &&LuauPart| a.line_count() == 1 && b.line_count() == 1;
        let own = run.chunk_by(alike).map(<[_]>::to_vec).collect::<Vec<_>>();
        match own.len() > OUTLINE_ALIKE_ROWS {
            true => rows.push(run),
            false => rows.extend(own),
        }
    }
}

/// The rows of an outline: the name, lines and depth of each function with
/// its parameters, of each callback, and of the tables and types outside
/// them. More than `OUTLINE_ALIKE_ROWS` functions that end in the same key
/// and parameters, or callbacks of one name, are one row. A row for several
/// parts has the names of the others in `alike`.
fn outline_entries(parts: &[LuauPart], total_lines: usize) -> Vec<Value> {
    let (functions, keys): (Vec<_>, Vec<_>) =
        parts.iter().partition(|part| part.part <= Part::Callback);
    let mut rows = Vec::new();
    let opened_from = (total_lines / OUTLINE_OPENED_SHARE).max(OUTLINE_TABLE_LINES);
    key_rows(&keys, &functions, opened_from, &mut rows);
    let mut alike = std::collections::HashMap::<_, Vec<&LuauPart>>::new();
    for function in functions {
        let ending = match function.part {
            Part::Callback => function.name.as_str(),
            _ => function.last_segment(),
        };
        let ending = (ending, &function.parameters);
        alike.entry(ending).or_default().push(function);
    }
    for functions in alike.into_values() {
        match functions.len() > OUTLINE_ALIKE_ROWS {
            true => rows.push(functions),
            false => rows.extend(functions.into_iter().map(|function| vec![function])),
        }
    }
    rows.sort_by_key(|row| (row[0].first_line, std::cmp::Reverse(row[0].last_line)));
    let entry = |row: &Vec<&LuauPart>| {
        let part = row[0];
        let last_line = row.iter().map(|part| part.last_line).max();
        let mut entry = json!({
            "name": part.name,
            "startLine": part.first_line,
            "endLine": last_line,
            "depth": if part.part <= Part::Callback { part.depth } else { 0 },
        });
        if part.part == Part::Function {
            entry["parameters"] = json!(part.parameters);
        }
        if row.len() > 1 {
            let names = row[1..].iter().map(|part| match part.part {
                Part::Key | Part::Item => part.last_segment(),
                _ => part.name.as_str(),
            });
            entry["alike"] = names.collect();
        }
        entry
    };
    rows.iter().map(entry).collect()
}

/// The outline a long script returns in place of its source, marked
/// `outlineOnly`. A script that does not parse returns its `parseError` and
/// no functions.
fn outline_in_place_of_source(path: &str, source: &str, total_lines: usize) -> Value {
    let mut value = json!({ "path": path, "totalLines": total_lines, "outlineOnly": true });
    match luau_parts(source) {
        Ok(parts) => value["functions"] = json!(outline_entries(&parts, total_lines)),
        Err(error) => value["parseError"] = json!(error),
    }
    value
}

/// A script read by its parts: with `outline` its outline, with `fn` names
/// the source of each part they match, under `missing` a line on each name
/// nothing goes by and under `others` the parts left out that a name fits as
/// well. A script that does not parse is an error with the parser's first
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
    let parts = luau_parts(source).map_err(|error| {
        failure(
            format!("{path} does not parse ({error}); read it by line range"),
            "script-read",
        )
    })?;
    let mut value = json!({ "path": path, "totalLines": lines.len() });
    let named = named_parts(&parts, &request.functions);
    let missing = named.missing.iter().map(|name| {
        let nearest = nearest_parts(parts.iter(), name);
        format!("No function or key {name} in {path}{nearest}")
    });
    let missing = missing.collect::<Vec<_>>();
    if parts.is_empty() && !missing.is_empty() {
        return Err(failure(missing.join("\n"), "script-read"));
    }
    // Where nothing goes by any of the names the outline comes, which is the
    // read that would follow.
    value["functions"] = if named.asked.is_empty() {
        json!(outline_entries(&parts, lines.len()))
    } else {
        let asked = named.asked.iter();
        asked
            .map(|part| part_entry(part, "source", part_source(part, lines)))
            .collect()
    };
    if !missing.is_empty() {
        value["missing"] = json!(missing);
    }
    if !named.others.is_empty() {
        let others = named.others.iter();
        value["others"] = others
            .map(|part| json!(format!("{} {}", part.first_line, part.name)))
            .collect();
    }
    Ok(value)
}

/// A grep of the project's scripts. Besides the lines that hold the text it finds
/// those that use a constant or a remote given that text, and those that build a
/// name which may be it, which the `note` names. A result made for `text` carries
/// what only the text form shows: each counted script's number of `lines`, the
/// `enclosing` functions of a script's hits, and with `fn` a long function's
/// hits and the lines around them in place of its source. There a query that
/// matches nothing is read another way, as `other_reading` describes.
pub(super) fn script_grep_shaped(
    root: &Path,
    source: &Path,
    parameters: &Value,
    text: bool,
) -> Result<Value, Failure> {
    let mut request: ScriptGrep = serde_json::from_value(parameters.clone()).map_err(|error| {
        failure(
            format!("Invalid script-grep payload: {error}"),
            "script-grep",
        )
    })?;
    request.query.retain(|text| !text.is_empty());
    if request.query.is_empty() && !request.count {
        return Err(failure(
            "Give the text to find: rbx sg TEXT; rbx sg -c lists every script with its length",
            "script-grep",
        ));
    }
    check_forms(&request)?;
    let mapping = ScriptMapping::new(root, source);
    let mut notes = Vec::from_iter(read_words(&mapping, &mut request)?);
    let scopes = Scopes::named(&mapping, &request.scope)?;
    let mut query = Query::new(&request).map_err(|reason| failure(reason, "script-grep"))?;
    let searched = Searched {
        scripts: searched_scripts(&mapping, &scopes, &request)?,
        scopes: &scopes,
    };
    let mut hits = searched.lines(&request, &query);
    let mut open = searched.add_meant(&request, &query, &mut hits);
    notes.extend(scopes.unknown.iter().cloned());
    if text && hits.iter().all(Vec::is_empty) {
        let is_asset = |text: &&String| {
            let id = text.trim_start_matches("rbxassetid://");
            id.len() > 5 && id.parse::<u64>().is_ok()
        };
        let asset = request.query.iter().find(is_asset).cloned();
        let (mut note, found) = other_reading(&searched, &mut request);
        match found {
            Some(found) => {
                (query, hits) = found;
                open = searched.add_meant(&request, &query, &mut hits);
            }
            None => {
                note.push_str(&scopes.told());
                if let Some(id) = asset {
                    note.push_str(&format!(
                        "; `rbx f --contains {id}` searches the values of instances"
                    ));
                }
            }
        }
        notes.push(note);
    }
    if !open.is_empty() {
        notes.push(format!(
            "a name built from pieces may be this one: {}",
            some_of(&open)
        ));
    }
    let matched = searched.scripts.iter().zip(hits);
    let matched = matched.filter(|(_, hits)| !hits.is_empty());
    let matched = matched.map(|((path, source), hits)| MatchedScript {
        path,
        source,
        hits,
        copies: Vec::new(),
    });
    let mut matched = matched.collect::<Vec<_>>();
    if text && !request.query.is_empty() {
        matched = without_copies(matched);
    }
    let mut result = grep_result(&matched, &request, &query, text);
    if !notes.is_empty() {
        result["note"] = json!(notes.join("\n"));
    }
    Ok(result)
}

/// Refuses a grep that asks for two forms of result at once.
fn check_forms(request: &ScriptGrep) -> Result<(), Failure> {
    let functions = request.functions || request.body;
    let context = request
        .context
        .or(request.before_context)
        .or(request.after_context);
    let other_form = request.count || functions || context.is_some();
    let message = if request.only_matching && other_form {
        "script-grep takes onlyMatching without count, fn, body and context"
    } else if functions && (request.count || request.offset.is_some()) {
        "script-grep takes fn/body without count and offset"
    } else if request.count && request.offset.is_some() {
        "script-grep takes one of count and offset"
    } else {
        return Ok(());
    };
    Err(failure(message, "script-grep"))
}

/// The first of some places in one line, and the number of the others.
fn some_of(places: &[String]) -> String {
    let told = places[..places.len().min(PLACES_TOLD)].join(", ");
    match places.len().saturating_sub(PLACES_TOLD) {
        0 => told,
        more => format!("{told} +{more}"),
    }
}

/// Reads the words typed after the text. One written as a path keeps the search to
/// it, and so does one that a script, folder or instance goes by where no scope is
/// given; any other is a text to find as well. Returns how the bare words are read.
fn read_words(
    mapping: &ScriptMapping,
    request: &mut ScriptGrep,
) -> Result<Option<String>, Failure> {
    let (mut names, mut texts) = (Vec::new(), Vec::new());
    let scoped = !request.scope.is_empty();
    for word in std::mem::take(&mut request.words) {
        let (path, _, parts) = split_target(&word);
        if word.contains(['/', '\\', '*']) || has_script_extension(Path::new(path)) {
            request.scope.push(word);
            continue;
        }
        let mut places = Vec::new();
        for path in path.split(',').filter(|_| !scoped) {
            places.extend(named_places(mapping, path.trim())?);
        }
        let is_place = !places.is_empty()
            && (parts.is_empty() || scopes_of_parts(mapping, &places, &parts).1.is_empty());
        if is_place { &mut names } else { &mut texts }.push(word);
    }
    if names.is_empty() && texts.is_empty() {
        return Ok(None);
    }
    let either = request.query.iter().chain(&names).chain(&texts);
    let either = either.map(|text| format!(" -e {}", quoted(text)));
    let either = format!("rbx sg{}", either.collect::<String>());
    let told = match names.is_empty() {
        true => format!("read as {either}; a script or folder to search goes after --in"),
        false => format!(
            "searched only in {}; {either} finds any of the texts",
            names.join(", ")
        ),
    };
    request.scope.append(&mut names);
    request.query.append(&mut texts);
    Ok(Some(told))
}

/// The scripts a grep searches, each path with its source.
fn searched_scripts(
    mapping: &ScriptMapping,
    scopes: &Scopes,
    request: &ScriptGrep,
) -> Result<Vec<(String, String)>, Failure> {
    let excluded = excluded_text(request);
    let asked = |path: &str| scopes.holds(path) && !excluded(path);
    let mut scripts = mapping.texts(asked)?;
    if !request.query.is_empty() {
        let checks = crate::app::mcp::checks::texts(mapping.root, mapping.source).into_iter();
        let checks = checks.map(|(file, text)| (told_file(mapping.root, &file), text));
        scripts.extend(checks.filter(|(file, _)| asked(file)));
    }
    Ok(scripts)
}

/// The numbers of the matching lines of each script a grep searches.
type Hits = Vec<Vec<usize>>;

/// The scripts a grep searches, and what it keeps to in them.
struct Searched<'a> {
    scripts: Vec<(String, String)>,
    scopes: &'a Scopes,
}

impl Searched<'_> {
    /// The lines of each script that the query matches.
    fn lines(&self, request: &ScriptGrep, query: &Query) -> Hits {
        let excluded = excluded_text(request);
        let lines = self.scripts.par_iter().map(|(path, source)| {
            let lines = source.lines().enumerate().filter(|(index, line)| {
                query.matches(line) && !excluded(line) && self.scopes.holds_line(path, index + 1)
            });
            lines.map(|(index, _)| index + 1).collect()
        });
        lines.collect()
    }

    /// Adds those of `places`, each a script and a line, that the search keeps
    /// to and `hits` does not have; returns them.
    fn add(
        &self,
        request: &ScriptGrep,
        places: impl Iterator<Item = (usize, usize)>,
        hits: &mut [Vec<usize>],
    ) -> HashSet<(usize, usize)> {
        let excluded = excluded_text(request);
        let mut added = HashSet::new();
        for (script, line) in places {
            let (path, source) = &self.scripts[script];
            let text = source.lines().nth(line - 1).unwrap_or_default();
            if let Err(at) = hits[script].binary_search(&line)
                && self.scopes.holds_line(path, line)
                && !excluded(text)
            {
                hits[script].insert(at, line);
                added.insert((script, line));
            }
        }
        added
    }

    /// Adds the lines that mean the searched text without holding it to `hits`,
    /// and returns the places that build a name which may be another one.
    fn add_meant(
        &self,
        request: &ScriptGrep,
        query: &Query,
        hits: &mut [Vec<usize>],
    ) -> Vec<String> {
        if request.query.is_empty() || request.only_matching {
            return Vec::new();
        }
        let built = match request.regex || request.case_insensitive || request.word {
            true => Vec::new(),
            false => script_query::built(&self.scripts, &request.query),
        };
        let added = self.add(request, built.iter().map(|(place, _)| *place), hits);
        let uses = script_query::uses(&self.scripts, hits, &added, query);
        self.add(request, uses.into_iter(), hits);
        let open = built.iter();
        let open = open.filter(|(place, open)| *open && added.contains(place));
        open.map(|((script, line), _)| format!("{}:{line}", self.scripts[*script].0))
            .collect()
    }
}

/// How a search that finds nothing as typed is read another way, with the query
/// and the lines of that reading where it finds some: as a regular expression
/// where a text is written as one, with `a\|b`, the way `grep` spells "or", as
/// `a|b`, then in any letter case, and then both.
fn other_reading(searched: &Searched, request: &mut ScriptGrep) -> (String, Option<(Query, Hits)>) {
    let typed = request.query.clone();
    let patterns = typed.iter().map(|text| text.replace("\\|", "|"));
    let patterns = patterns.map(|text| script_query::escaped_code(&text).unwrap_or(text));
    let patterns = patterns.collect::<Vec<_>>();
    let is_regex = request.regex;
    let as_pattern =
        typed.iter().any(|text| reads_as_pattern(text)) && !(is_regex && patterns == typed);
    let any_case = !request.case_insensitive;
    let changed = match patterns == typed {
        true => String::new(),
        false => format!(" {}", quoted(&patterns.join("|"))),
    };
    let readings = [
        (
            as_pattern,
            true,
            false,
            format!("no literal match; as a pattern (-E{changed}):"),
        ),
        (
            any_case,
            is_regex,
            true,
            "no match in this letter case; in any (-i):".to_string(),
        ),
        (
            as_pattern && any_case,
            true,
            true,
            format!("no match as typed; as a pattern in any letter case (-Ei{changed}):"),
        ),
    ];
    let mut none = match as_pattern {
        true => "no matches, also none as a pattern in any letter case (-Ei)".to_string(),
        false => "no matches in any letter case".to_string(),
    };
    for (_, regex, any_case, told) in readings.into_iter().filter(|reading| reading.0) {
        request.regex = regex;
        request.case_insensitive |= any_case;
        request.query = if regex && as_pattern {
            &patterns
        } else {
            &typed
        }
        .clone();
        match Query::new(request) {
            Ok(query) => {
                let lines = searched.lines(request, &query);
                if lines.iter().any(|lines| !lines.is_empty()) {
                    return (told, Some((query, lines)));
                }
            }
            Err(reason) => none = format!("{reason}; as text it has no matches"),
        }
    }
    (none, None)
}

/// What a grep returns of the scripts it found, in the form asked for.
fn grep_result(
    scripts: &[MatchedScript],
    request: &ScriptGrep,
    query: &Query,
    text: bool,
) -> Value {
    if request.functions || request.body {
        let limit = request.limit.unwrap_or(200).clamp(1, 1000);
        return script_grep_functions(scripts, limit, text && !request.body);
    }
    let mut limit = request.limit.unwrap_or(50).clamp(1, 1000);
    if request.count {
        let lists_all = request.query.is_empty();
        let limit = if lists_all { 1000 } else { limit };
        let mut counted = script_grep_counts(scripts, limit, text);
        for script in counted["results"].as_array_mut().into_iter().flatten() {
            if lists_all && let Some(script) = script.as_object_mut() {
                let lines = script.remove("count");
                script.insert("lines".into(), lines.into());
            }
        }
        return counted;
    }
    if text && request.limit.is_none() && request.offset.is_none() && scripts.len() > limit {
        limit = WIDE_GREP_LINES;
    }
    let base = request.context.unwrap_or(0);
    let window = HitWindow {
        offset: request.offset.unwrap_or(0),
        limit,
        before: request.before_context.unwrap_or(base),
        after: request.after_context.unwrap_or(base),
    };
    let only = request.only_matching.then_some(query);
    script_grep_lines(scripts, only, window, &Ranking::new(query, request), text)
}

/// A script with matching lines.
struct MatchedScript<'a> {
    path: &'a str,
    source: &'a str,
    hits: Vec<usize>,
    /// The other scripts with the same text.
    copies: Vec<&'a str>,
}

/// Tells of each text that several scripts have once, with the first of them.
fn without_copies(scripts: Vec<MatchedScript>) -> Vec<MatchedScript> {
    let mut of_length = HashMap::<usize, Vec<usize>>::new();
    let mut kept = Vec::<MatchedScript>::with_capacity(scripts.len());
    for script in scripts {
        let alike = of_length.entry(script.source.len()).or_default();
        match alike.iter().find(|&&at| kept[at].source == script.source) {
            Some(&at) => kept[at].copies.push(script.path),
            None => {
                alike.push(kept.len());
                kept.push(script);
            }
        }
    }
    kept
}

/// The mark of a script whose text `copies` have too: how many they are and
/// the folder they are all in.
pub(super) fn copies_mark(path: &str, copies: &[&str]) -> Option<String> {
    let shared = |one: &str, other: &str| {
        let same = one.split_inclusive('/').zip(other.split_inclusive('/'));
        let same = same.take_while(|(one, other)| one == other && one.ends_with('/'));
        same.map(|(part, _)| part.len()).sum::<usize>()
    };
    let folder = copies.iter().map(|copy| shared(path, copy)).min()?;
    let (count, scripts) = match copies.len() {
        1 => (1, "script has"),
        count => (count, "scripts have"),
    };
    let folder = path[..folder].trim_end_matches('/');
    Some(format!("{count} more {scripts} this text, all in {folder}"))
}

fn script_result(script: &MatchedScript) -> Value {
    let mut result = json!({ "path": script.path });
    if let Some(mark) = copies_mark(script.path, &script.copies) {
        result["mark"] = json!(mark);
    }
    result
}

fn total_matches(scripts: &[MatchedScript]) -> usize {
    scripts.iter().map(|script| script.hits.len()).sum()
}

/// A grep that counts: per script its number of matching lines, for `limit`
/// scripts.
fn script_grep_counts(scripts: &[MatchedScript], limit: usize, text: bool) -> Value {
    let counted = scripts.iter().take(limit).map(|script| {
        let mut result = script_result(script);
        result["count"] = json!(script.hits.len());
        if text {
            result["lines"] = json!(script.source.lines().count());
        }
        result
    });
    let mut result = json!({
        "results": counted.collect::<Vec<_>>(),
        "totalMatches": total_matches(scripts),
    });
    if limit < scripts.len() {
        result["truncated"] = json!(true);
        result["totalFiles"] = json!(scripts.len());
    }
    result
}

/// Notes on a script's result that `shown` of its matching lines are in it.
fn mark_shown(result: &mut Value, shown: usize, script: &MatchedScript) {
    if shown < script.hits.len() {
        result["shown"] = json!(shown);
        result["count"] = json!(script.hits.len());
    }
}

/// The results of a grep, of those that show no line only the first
/// `UNSHOWN_SCRIPTS_LISTED`: `unlistedScripts` counts the others.
fn grep_results(mut results: Vec<Value>) -> Value {
    let mut unshown = 0;
    results.retain(|result| {
        unshown += usize::from(result.get("shown") == Some(&json!(0)));
        result.get("shown") != Some(&json!(0)) || unshown <= UNSHOWN_SCRIPTS_LISTED
    });
    let mut value = json!({ "results": results });
    if unshown > UNSHOWN_SCRIPTS_LISTED {
        value["unlistedScripts"] = json!(unshown - UNSHOWN_SCRIPTS_LISTED);
    }
    value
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

/// The lines `hits` of a script and those up to `before` and `after` around
/// each inside `bounds`, in line order; one that is no hit has `context`.
fn hits_in_context(
    hits: &[usize],
    (before, after): (usize, usize),
    bounds: (usize, usize),
    lines: &[&str],
) -> Vec<Value> {
    let mut shown = std::collections::BTreeSet::new();
    for &hit in hits {
        shown.extend(hit.saturating_sub(before).max(bounds.0)..=(hit + after).min(bounds.1));
    }
    shown
        .into_iter()
        .map(|line| match hits.binary_search(&line) {
            Ok(_) => json!({ "line": line, "text": lines[line - 1] }),
            Err(_) => json!({ "line": line, "text": lines[line - 1], "context": true }),
        })
        .collect()
}

/// A grep that returns lines: per script its `hits` inside the window, in
/// line order with the context lines around them. Where it does not take every
/// line it runs over the best by `ranking`, of those alike over the first of
/// every script, then the second of each, and so on: a script with many leaves
/// room for the others, and the next `offset` goes on where it ended. `totalMatches` counts every matching line, a script with matches
/// left out has the number `shown` and its `count`, and a window that starts
/// after the first match carries its `offset`. With `only`, a matching line
/// comes as one hit per part of it that query matches, each with that part as
/// its text.
fn script_grep_lines(
    scripts: &[MatchedScript],
    only: Option<&Query>,
    window: HitWindow,
    ranking: &Ranking,
    text: bool,
) -> Value {
    let all = window.offset == 0 && total_matches(scripts) <= window.limit;
    let turns = |(index, script): (usize, &MatchedScript)| {
        let ranks = match all {
            true => vec![Default::default(); script.hits.len()],
            false => ranking.of(script.source, &script.hits),
        };
        let turns = ranks.into_iter().enumerate();
        turns.map(move |(turn, rank)| (rank, turn, index))
    };
    let order = scripts.par_iter().enumerate().flat_map_iter(turns);
    let mut order = order.collect::<Vec<_>>();
    order.sort_unstable();
    let from = window.offset.min(order.len());
    let to = (from + window.limit).min(order.len());
    let mut shown = vec![Vec::new(); scripts.len()];
    for &(_, turn, index) in &order[from..to] {
        shown[index].push(scripts[index].hits[turn]);
    }
    shown.iter_mut().for_each(|lines| lines.sort_unstable());
    let mut later = vec![false; scripts.len()];
    for &(.., index) in &order[to..] {
        later[index] = true;
    }
    let listed = (0..scripts.len()).filter(|&index| later[index] || !shown[index].is_empty());
    let listed = listed.collect::<Vec<_>>();
    let place = |hit: &mut Value| {
        let line = hit["text"].as_str().unwrap_or_default();
        if line.len() > HIT_TEXT_LIMIT {
            hit["at"] = json!(ranking.at(line));
        }
    };
    let result = |&index: &usize| {
        let (script, shown) = (&scripts[index], &shown[index]);
        let lines = script.source.lines().collect::<Vec<_>>();
        let mut hits: Vec<Value> = match only {
            Some(query) => shown
                .iter()
                .flat_map(|&line| {
                    let parts = query.parts(lines[line - 1]).into_iter();
                    parts.map(move |part| json!({ "line": line, "text": part }))
                })
                .collect(),
            None => {
                let around = (window.before, window.after);
                hits_in_context(shown, around, (1, lines.len()), &lines)
            }
        };
        if text {
            hits.iter_mut().for_each(place);
        }
        let mut result = script_result(script);
        result["hits"] = json!(hits);
        mark_shown(&mut result, shown.len(), script);
        result
    };
    let mut results = listed.par_iter().map(result).collect::<Vec<_>>();
    if text {
        // Every script with a hit is parsed for its functions, side by side.
        let enclosing = listed.par_iter().map(|&index| {
            let shown = Some(&shown[index]).filter(|shown| !shown.is_empty())?;
            enclosing_functions(scripts[index].source, shown)
        });
        let enclosing = enclosing.collect::<Vec<_>>();
        for (result, enclosing) in results.iter_mut().zip(enclosing) {
            if let Some(enclosing) = enclosing {
                result["enclosing"] = enclosing;
            }
        }
    }
    let mut value = grep_results(results);
    value["totalMatches"] = json!(order.len());
    if to < order.len() {
        value["truncated"] = json!(true);
    }
    if window.offset > 0 {
        value["offset"] = json!(window.offset);
    }
    value
}

/// The shortest name `--fn` takes for this function alone: the last segment
/// of its printed name, or the whole name where another function of the
/// script ends in that segment too. A callback keeps its whole name.
fn function_handle<'a>(function: &'a LuauPart, functions: &[LuauPart]) -> &'a str {
    let last = function.last_segment();
    let named = functions.iter().filter(|part| part.part == Part::Function);
    let answering = named.filter(|other| other.last_segment() == last).count();
    if function.part == Part::Function && answering == 1 {
        last
    } else {
        &function.name
    }
}

/// The functions around a script's shown hits, in line order, each once with
/// the name `--fn` takes and its lines. A script that does not parse, and one
/// whose hits are all outside its functions, has none.
fn enclosing_functions(source: &str, hits: &[usize]) -> Option<Value> {
    let functions = luau_functions_around(source, hits).ok()?;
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

type FunctionHits<'a> = (Option<&'a LuauPart>, Vec<usize>);

/// The hit lines of one script grouped for a function grep, in line order: a
/// function that holds hits comes once with all of them, and a hit outside
/// every function on its own. The function is the innermost one around a hit,
/// or the one around that where it holds hits of its own as well.
fn hits_by_function<'a>(functions: &'a [LuauPart], hits: &[usize]) -> Vec<FunctionHits<'a>> {
    let mut holding = std::collections::BTreeSet::new();
    for &line in hits {
        let innermost = functions
            .iter()
            .enumerate()
            .filter(|(_, function)| function.holds(line))
            .max_by_key(|(_, function)| function.depth);
        holding.extend(innermost.map(|(index, _)| index));
    }
    let mut kept: Vec<&LuauPart> = Vec::new();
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

/// What a function grep shows of one script: whole functions or their hits,
/// the hits outside every function, the lines both would take without a limit
/// and how many of the hits are in them.
#[derive(Default)]
struct Spent {
    functions: Vec<Value>,
    outside: Vec<Value>,
    lines: usize,
    shown: usize,
}

/// Spends what is `left` of a function grep's line limit, but for one line
/// for each of the `after` scripts that follow, on one script's grouped hits.
/// A function comes with its source while that fits; one that does not comes
/// with its hit lines instead, one line of the limit each like a hit outside
/// the functions. With `excerpts`, a function longer than
/// `EXCERPT_FROM_LINES` whose first line is no hit comes with its hits and
/// the `EXCERPT_CONTEXT` lines around each, which count toward the limit in
/// place of its source.
fn spend_lines(
    groups: Vec<FunctionHits>,
    lines: &[&str],
    left: &mut usize,
    after: usize,
    excerpts: bool,
) -> Spent {
    let mut spent = Spent::default();
    for (function, hits) in groups {
        let excerpt = function
            .filter(|function| {
                excerpts
                    && function.line_count() > EXCERPT_FROM_LINES
                    && hits[0] != function.first_line
            })
            .map(|function| {
                let around = (EXCERPT_CONTEXT, EXCERPT_CONTEXT);
                hits_in_context(
                    &hits,
                    around,
                    (function.first_line, function.last_line),
                    lines,
                )
            });
        let length = match &excerpt {
            Some(excerpt) => excerpt.len(),
            None => function.map_or(1, LuauPart::line_count),
        };
        spent.lines += length;
        let free = left.saturating_sub(after);
        if let Some(function) = function.filter(|_| length <= free) {
            *left -= length;
            spent.shown += hits.len();
            spent.functions.push(match excerpt {
                Some(excerpt) => part_entry(function, "hits", json!(excerpt)),
                None => part_entry(function, "source", part_source(function, lines)),
            });
            continue;
        }
        let shown = hits.len().min(free);
        *left -= shown;
        spent.shown += shown;
        let hits = hits_in_context(&hits[..shown], (0, 0), (1, lines.len()), lines);
        match function {
            _ if shown == 0 => {}
            Some(function) => {
                let entry = part_entry(function, "hits", json!(hits));
                spent.functions.push(entry);
            }
            None => spent.outside.extend(hits),
        }
    }
    spent
}

/// A grep that returns whole functions: per script the `functions` that hold
/// a hit, each once with its `source`, and the `hits` outside every function.
/// A script that does not parse returns its hits and a `parseError`. `limit`
/// caps the source and hit lines returned across all scripts, a function too
/// long for what is left of it returns its `hits` instead of its `source`, a
/// script with matches left out has the number `shown` and its `count`, and
/// `totalLines` counts the lines without the limit. A result made for `text`
/// returns a long function as an excerpt, as `spend_lines` describes.
fn script_grep_functions(scripts: &[MatchedScript], limit: usize, text: bool) -> Value {
    let parsed = scripts.par_iter();
    let parsed = parsed.map(|script| luau_functions(script.source));
    let parsed = parsed.collect::<Vec<_>>();
    let mut results = Vec::with_capacity(scripts.len());
    let mut left = limit;
    let mut total_lines = 0;
    for (index, (script, parsed)) in scripts.iter().zip(parsed).enumerate() {
        let lines = script.source.lines().collect::<Vec<_>>();
        let (functions, parse_error) = match parsed {
            Ok(functions) => (functions, None),
            Err(error) => (Vec::new(), Some(error)),
        };
        let groups = hits_by_function(&functions, &script.hits);
        let after = scripts.len().min(limit).saturating_sub(index + 1);
        let spent = spend_lines(groups, &lines, &mut left, after, text);
        total_lines += spent.lines;
        let mut result = script_result(script);
        if let Some(error) = parse_error.filter(|_| has_script_extension(Path::new(script.path))) {
            result["parseError"] = json!(error);
        }
        if !spent.functions.is_empty() {
            result["functions"] = json!(spent.functions);
        }
        if !spent.outside.is_empty() {
            result["hits"] = json!(spent.outside);
        }
        mark_shown(&mut result, spent.shown, script);
        results.push(result);
    }
    let mut result = grep_results(results);
    result["totalMatches"] = json!(total_matches(scripts));
    result["totalLines"] = json!(total_lines);
    if limit - left < total_lines {
        result["truncated"] = json!(true);
    }
    result
}

/// Whether a line, or a script's path, holds one of the texts a grep leaves
/// out, with or without regard to case as the query is read.
fn excluded_text(request: &ScriptGrep) -> impl Fn(&str) -> bool + Sync {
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
    move |line| {
        let folded = (fold && !texts.is_empty()).then(|| line.to_ascii_lowercase());
        let line = folded.as_deref().unwrap_or(line);
        texts.iter().any(|text| line.contains(text.as_str()))
    }
}

/// The files and folders something names, as project paths: the one at that
/// path, else the scripts and folders whose path ends with it (`Shop`, `Ui`,
/// `Client/Ui`), else the scripts at and below an instance path
/// (`ReplicatedStorage.Core.Network`). The project folder itself is empty.
pub(super) fn named_places(mapping: &ScriptMapping, name: &str) -> Result<Vec<String>, Failure> {
    let path = mapping.project_path(name);
    let (scripts, folders) = mapping.tree();
    let mut all = scripts.iter().chain(folders);
    if in_scope(&relative(mapping.root, mapping.source), &path)
        || all.any(|place| relative(mapping.root, place) == path)
    {
        return Ok(vec![path]);
    }
    let mut places = mapping.folders_named(&path);
    let scripts = mapping.scripts_named(&path);
    places.extend(scripts.iter().map(|path| relative(mapping.root, path)));
    if places.is_empty() && path.contains(['.', '/']) {
        let below = mapping.scripts_below(&path)?;
        places.extend(below.into_iter().map(str::to_string));
    }
    Ok(places)
}

/// The scripts of a folder, an instance path or a pattern; none for a name
/// that only scripts have.
pub(super) fn scripts_of_folder(
    mapping: &ScriptMapping,
    name: &str,
) -> Result<Vec<PathBuf>, Failure> {
    let path = mapping.project_path(name);
    let places = if name.contains('*') {
        scripts_matching(mapping, name)?
    } else if mapping.root.join(&path).is_dir() || mapping.scripts_named(&path).is_empty() {
        named_places(mapping, name)?
    } else {
        Vec::new()
    };
    let scripts = mapping.tree().0.iter().filter(|script| {
        let script = relative(mapping.root, script);
        places.iter().any(|place| in_scope(&script, place))
    });
    Ok(scripts.cloned().collect())
}

/// The scripts whose path, or the end of it, a pattern such as
/// `*.server.luau` or `src/**/Shop*` matches.
fn scripts_matching(mapping: &ScriptMapping, pattern: &str) -> Result<Vec<String>, Failure> {
    let matcher = globset::GlobBuilder::new(&format!("**/{}", mapping.project_path(pattern)))
        .case_insensitive(true)
        .build()
        .map_err(|error| failure(format!("--in {pattern}: {error}"), "script-grep"))?
        .compile_matcher();
    let paths = mapping.tree().0.iter();
    let paths = paths.map(|path| relative(mapping.root, path));
    Ok(paths.filter(|path| matcher.is_match(path)).collect())
}

/// A file or folder a search is kept to, and in a file the lines, where the
/// scope names a range or a part of it (`Shop:20-90`, `Shop:Buy`).
struct Scope {
    path: String,
    lines: Option<(usize, usize)>,
}

/// What `--in` keeps a search to, everything where it has no scopes. `unknown`
/// has a line on each name that leads nowhere.
#[derive(Default)]
pub(super) struct Scopes {
    kept: Vec<Scope>,
    pub(super) unknown: Vec<String>,
}

impl Scopes {
    /// The scopes typed after `--in`, several also in one list with commas: the
    /// scripts a pattern with a `*` matches (`scripts_matching`), what a name
    /// names (`named_places`), else every script whose path holds the word
    /// (`--in Honk` for HonkHandler and HonkClient). It is an error when none
    /// of them leads anywhere.
    pub(super) fn named(mapping: &ScriptMapping, typed: &[String]) -> Result<Self, Failure> {
        let (mut kept, mut unknown) = (Vec::new(), Vec::new());
        for typed in typed {
            let typed = typed.trim_matches(['\'', '"']);
            let (paths, ranges, names) = split_target(typed);
            if typed.contains('*') {
                let matching = scripts_matching(mapping, typed)?;
                if matching.is_empty() {
                    unknown.push(format!(
                        "--in {typed}: no script's path matches that pattern"
                    ));
                }
                kept.extend(matching.into_iter().map(|path| Scope { path, lines: None }));
                continue;
            }
            for name in paths.split(',').map(str::trim) {
                let mut places = named_places(mapping, name)?;
                if places.is_empty() {
                    let word = mapping.project_path(name).to_lowercase();
                    let paths = mapping.tree().0.iter();
                    let paths = paths.map(|path| relative(mapping.root, path));
                    places.extend(paths.filter(|path| path.to_lowercase().contains(&word)));
                }
                if places.is_empty() {
                    let nearest = mapping.nearest(name);
                    unknown.push(format!(
                        "--in {name}: no script, folder or instance{nearest}"
                    ));
                }
                if !names.is_empty() {
                    let (parts, missing) = scopes_of_parts(mapping, &places, &names);
                    kept.extend(parts);
                    let missing = missing.into_iter();
                    unknown.extend(missing.map(|missing| format!("--in {name}:{missing}")));
                    continue;
                }
                let lines = ranges.iter().map(|(first, last)| {
                    let (first, last) = (*first, last.unwrap_or(usize::MAX));
                    Some((first.min(last), first.max(last)))
                });
                let whole = ranges.is_empty().then_some(None);
                for lines in lines.chain(whole) {
                    let scope = |path: &String| Scope {
                        path: path.clone(),
                        lines,
                    };
                    kept.extend(places.iter().map(scope));
                }
            }
        }
        if kept.is_empty() && !unknown.is_empty() {
            return Err(failure(unknown.join("\n"), "script-grep"));
        }
        Ok(Self { kept, unknown })
    }

    /// Where a search that found nothing looked, as the end of that line.
    fn told(&self) -> String {
        let places = self.kept.iter().map(|scope| match scope.lines {
            Some((first, usize::MAX)) => format!("{}:{first}-", scope.path),
            Some((first, last)) => format!("{}:{first}-{last}", scope.path),
            None => scope.path.clone(),
        });
        let places = places.collect::<Vec<_>>();
        match places.is_empty() {
            true => String::new(),
            false => format!(" in {}", some_of(&places)),
        }
    }

    pub(super) fn holds(&self, script: &str) -> bool {
        let mut kept = self.kept.iter();
        self.kept.is_empty() || kept.any(|scope| in_scope(script, &scope.path))
    }

    pub(super) fn holds_line(&self, script: &str, line: usize) -> bool {
        let holds = |scope: &Scope| {
            let (first, last) = scope.lines.unwrap_or((0, usize::MAX));
            (first..=last).contains(&line) && in_scope(script, &scope.path)
        };
        self.kept.is_empty() || self.kept.iter().any(holds)
    }
}

/// The parts `names` of the scripts in `places`, and of each name none of them
/// has the name with the nearest ones.
fn scopes_of_parts(
    mapping: &ScriptMapping,
    places: &[String],
    names: &[&str],
) -> (Vec<Scope>, Vec<String>) {
    let scripts = mapping.tree().0.iter();
    let scripts = scripts.map(|path| (path, relative(mapping.root, path)));
    let scripts = scripts.filter(|(_, path)| places.iter().any(|place| in_scope(path, place)));
    let scripts = scripts
        .filter_map(|(file, path)| Some((path, luau_parts(&fs::read_to_string(file).ok()?).ok()?)));
    let scripts = scripts.collect::<Vec<_>>();
    let (mut scopes, mut missing) = (Vec::new(), Vec::new());
    for name in names {
        let before = scopes.len();
        for (path, parts) in &scripts {
            scopes.extend(parts_named(parts, name).into_iter().map(|part| Scope {
                path: path.clone(),
                lines: Some((part.first_line, part.last_line)),
            }));
        }
        if scopes.len() == before {
            let parts = scripts.iter().flat_map(|(_, parts)| parts);
            let nearest = nearest_parts(parts, name);
            missing.push(format!("{name}: no function or key{nearest}"));
        }
    }
    (scopes, missing)
}

pub(super) fn in_scope(relative: &str, scope: &str) -> bool {
    scope.is_empty()
        || relative == scope
        || relative
            .strip_prefix(scope)
            .is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Instant;

    use serde_json::{Value, json};

    use super::{
        ScriptMapping, lines_asked, script_grep_shaped, script_hits_text, script_read_with,
        store_search,
    };
    use crate::project::sourcemap::SourcemapNode;

    fn read_at(
        root: &Path,
        source: &Path,
        asked: &Value,
    ) -> Result<Value, crate::automation::Failure> {
        script_read_with(&ScriptMapping::new(root, source), asked, None)
    }

    #[test]
    fn nobody_waits_until_the_tree_of_a_big_place_is_freed() {
        let node = |children| SourcemapNode {
            name: "Part".into(),
            class_name: "Part".into(),
            file_paths: vec!["src/Part.luau".into()],
            children,
        };
        let waits = |free: fn(SourcemapNode)| {
            let tree = node(vec![node(Vec::new()); 100_000]);
            let began = Instant::now();
            free(tree);
            began.elapsed()
        };
        let of_a_command = |tree| {
            let mapping = ScriptMapping::new(Path::new("."), Path::new("."));
            mapping.built.set(tree).ok().unwrap();
        };
        // A busy computer can hold one up, but not each.
        assert!((0..5).any(|_| waits(of_a_command) * 4 < waits(drop)));
    }

    #[test]
    fn a_store_search_asks_for_what_was_typed() {
        use crate::tests::web::Web;
        use clap::Parser as _;

        let item = json!({
            "asset": { "id": 7, "name": "Hit", "durationSeconds": 0, "audioType": "SoundEffect" },
            "creator": { "name": "Ann", "userId": 42, "verified": true },
            "voting": { "upVotes": 3, "downVotes": 1 },
        });
        let page = json!({ "creatorStoreAssets": [item], "nextPageToken": "more" });
        let web = Web::saying(move |asked| {
            let user = asked.address.ends_with("/usernames/users");
            let found = || json!({ "data": [{ "id": 42 }] });
            Some(if user { found() } else { page.clone() }.into())
        });
        let found = |words: &[&str]| {
            let typed = [&["rbx", "as"][..], words].concat();
            let typed = crate::cli::Cli::try_parse_from(typed).unwrap().command;
            let crate::cli::Commands::AssetSearch(args) = typed else {
                unreachable!()
            };
            let found = store_search(&args, &args.query.join(" ")).unwrap();
            let line = web.lines().pop().unwrap();
            let (page, query) = line.split_once('?').unwrap();
            assert_eq!(page, "GET apis.roblox.com/toolbox-service/v2/assets:search");
            (query.to_string(), found)
        };
        for (words, query) in [
            (
                &["old", "tree"][..],
                "searchCategoryType=Model&query=old+tree&maxPageSize=5",
            ),
            (
                &["hit", "--type", "sound", "-l", "2"],
                "searchCategoryType=Audio&query=hit&maxPageSize=2",
            ),
            (
                &["hit", "-l", "500"],
                "searchCategoryType=Model&query=hit&maxPageSize=100",
            ),
            (
                &["hit", "--type", "mesh"],
                "searchCategoryType=MeshPart&query=hit&maxPageSize=5",
            ),
            (
                &["hit", "--type", "picture"],
                "searchCategoryType=Decal&query=hit&maxPageSize=5",
            ),
            (
                &["hit", "--type", "sfx"],
                "searchCategoryType=Audio&query=hit&maxPageSize=5&audioTypes=SoundEffect",
            ),
            (
                &["hit", "--type", "music", "--cursor", "more"],
                "searchCategoryType=Audio&query=hit&maxPageSize=5&pageToken=more&audioTypes=Music",
            ),
            (
                &["hit", "--creator", "Ann"],
                "searchCategoryType=Model&query=hit&maxPageSize=5&userId=42",
            ),
        ] {
            assert_eq!(found(words).0, query, "{words:?}");
        }
        let told = found(&["hit", "--type", "sfx"]).1;
        assert_eq!(told["nextPageCursor"], "more");
        assert_eq!(
            told["results"],
            json!([{
                "id": 7, "name": "Hit", "seconds": "<1", "audioType": "SoundEffect",
                "creator": "Ann", "creatorId": 42, "verified": true,
            }])
        );
        let details = found(&["hit", "--details"]).1["results"][0].take();
        assert_eq!([&details["upVotes"], &details["downVotes"]], [3, 1]);
    }

    #[test]
    fn a_script_beside_the_project_is_named_as_one_in_it() -> anyhow::Result<()> {
        let folder = crate::tests::support::temp_dir("script-beside");
        let _clean = crate::system::files::OnDrop::new(|| {
            let _ = std::fs::remove_dir_all(&folder);
        });
        let tree = r#"{"name": "lobby", "tree": {"$className": "DataModel", "ReplicatedStorage": {
            "Common": {"$path": "../common"}, "Own": {"$path": "src"}, "Packages": {"$path": "Packages"}}}}"#;
        for (file, text) in [
            ("lobby/default.project.json", tree),
            ("lobby/src/A.luau", "return 1\n"),
            ("lobby/Packages/Coins.luau", "return 'cheap'\n"),
            ("common/Prices.luau", "return 'dear'\n"),
            ("Private.luau", "return 2\n"),
            ("other/Far.luau", "return 3\n"),
        ] {
            let file = folder.join(file);
            std::fs::create_dir_all(file.parent().unwrap())?;
            std::fs::write(file, text)?;
        }
        let project = folder.join("lobby/default.project.json");
        let (root, source) = super::script_roots(Some(&project))?;
        let whole = folder.join("common/Prices.luau");
        for asked in [
            "Prices",
            "../common/Prices.luau",
            "ReplicatedStorage.Common.Prices",
            &whole.to_string_lossy(),
        ] {
            let found = super::script_named(&root, &source, asked)?;
            assert_eq!(
                super::relative(&root, &found),
                "../common/Prices.luau",
                "{asked}"
            );
        }
        for (word, path) in [
            ("dear", "../common/Prices.luau"),
            ("cheap", "Packages/Coins.luau"),
        ] {
            let hits = super::script_search_at(&root, &source, &json!({"keywords": word}), false);
            let hits = hits.map_err(|failure| anyhow::anyhow!(failure.0.m))?;
            assert_eq!(hits["results"][0]["path"], path, "{hits}");
        }
        for asked in ["../../Private.luau", "../Private.luau", "../other/Far.luau"] {
            assert!(
                super::script_named(&root, &source, asked).is_err(),
                "{asked}"
            );
        }
        Ok(())
    }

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
            super::creator_command(op::GENERATE_MODEL, None, json!({}), None, Some(12.)).map(drop)
        });
        assert!(result.is_err());
        assert_eq!(output.unwrap()["ok"], false);
        let started = super::creator_command(op::GENERATE_MODEL, None, json!({}), None, None);
        crate::daemon::TEST_DAEMON.set(None);
        assert_eq!(started.unwrap()["next"], "rbx js one --wait-seconds 120");
    }

    #[test]
    fn a_search_result_is_one_record_with_the_image_and_the_price() {
        let item = |image: u64, cents: u64| {
            json!({
                "asset": {"id": 7, "name": "Coin", "textureId": image, "description": "Shiny"},
                "creator": {"name": "Ada", "userId": 5},
                "creatorStoreProduct": {"purchasePrice": {"currencyCode": "USD", "quantity": {"significand": cents, "exponent": -2}}},
                "voting": {"upVotes": 3, "downVotes": 1},
            })
        };
        let plain = json!({"id": 7, "name": "Coin", "creator": "Ada", "creatorId": 5});
        let mut told = plain.clone();
        assert_eq!(super::store_result(&item(0, 0), false), plain);
        told["textureId"] = json!(9);
        told["price"] = json!("4.99 USD");
        assert_eq!(super::store_result(&item(9, 499), false), told);
        let details = super::store_result(&item(9, 499), true);
        assert_eq!(
            (&details["description"], &details["upVotes"]),
            (&json!("Shiny"), &json!(3))
        );
    }

    #[test]
    fn a_search_in_a_part_of_a_script_leaves_out_the_rest_of_it() {
        let root = crate::tests::support::temp_dir("search-part");
        let source = root.join("src");
        std::fs::create_dir_all(&source).unwrap();
        let shop = "local function buy()\n\tprint(1)\nend\nlocal function sell()\n\tprint(2)\nend";
        std::fs::write(source.join("Shop.luau"), shop).unwrap();
        let hits = |asked: Value| {
            script_grep_shaped(&root, &source, &asked, false).map_err(|failure| failure.0.m)
        };
        for asked in [
            json!({ "query": "print", "scope": "Shop:sell" }),
            json!({ "query": "print", "words": ["Shop:sell"] }),
        ] {
            let found = hits(asked).unwrap();
            assert_eq!(found["totalMatches"], 1, "{found}");
            assert_eq!(found["results"][0]["hits"][0]["line"], 5, "{found}");
        }
        let first = hits(json!({ "query": "print", "scope": "Shop:buy" })).unwrap();
        assert_eq!(first["totalMatches"], 1, "{first}");
        let unknown = hits(json!({ "query": "print", "scope": "Shop:sel" })).unwrap_err();
        assert!(
            unknown.contains("Shop:sel: no function or key"),
            "{unknown}"
        );
        assert!(unknown.contains("sell"), "{unknown}");
    }

    #[test]
    fn a_path_names_a_function_only_where_nothing_else_does() {
        let root = crate::tests::support::temp_dir("function-in-path");
        let source = root.join("src");
        std::fs::create_dir(&source).unwrap();
        let text = "local function buy() end\nlocal function shared() end";
        std::fs::write(source.join("Shop.luau"), text).unwrap();
        let read = |asked: Value| read_at(&root, &source, &asked).map_err(|e| e.0.m);
        let once = read(json!({ "path": "Shop.buy" })).unwrap();
        assert_eq!(once["path"], "src/Shop.luau");
        assert!(read(json!({ "path": "Shop.buy", "fn": ["shared"] })).is_err());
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
        let read = |names: &str| {
            let names = names.split(',').collect::<Vec<_>>();
            read_at(&root, &source, &json!({ "path": "Shop", "fn": names })).map_err(|e| e.0.m)
        };
        for names in ["sell", "sell,byuu", "selll"] {
            assert_eq!(read(names).unwrap()["path"], "src/B/Shop.luau", "{names}");
        }
        let none = read("zzzz").unwrap_err();
        assert!(
            none.starts_with("None has zzzz: Shop names 2 scripts: "),
            "{none}"
        );
        std::fs::create_dir_all(source.join("Client/Ui/Panel")).unwrap();
        std::fs::write(source.join("Client/Ui/Panel/init.client.luau"), "print(1)").unwrap();
        for (named, file) in [
            ("B/Shop", "src/B/Shop.luau"),
            ("src/A/Shop", "src/A/Shop.luau"),
            ("Ui/Panel", "src/Client/Ui/Panel/init.client.luau"),
            ("Ui.Panel", "src/Client/Ui/Panel/init.client.luau"),
            ("panel", "src/Client/Ui/Panel/init.client.luau"),
            ("Ui/Panel.client", "src/Client/Ui/Panel/init.client.luau"),
            ("init.client", "src/Client/Ui/Panel/init.client.luau"),
            ("b/shop.luau", "src/B/Shop.luau"),
            ("SRC/B/SHOP", "src/B/Shop.luau"),
            ("client.ui.panel", "src/Client/Ui/Panel/init.client.luau"),
        ] {
            let found = read_at(&root, &source, &json!({ "path": named }));
            assert_eq!(found.map_err(|e| e.0.m).unwrap()["path"], file);
            let hits = json!({ "query": "n", "scope": named });
            let hits = script_grep_shaped(&root, &source, &hits, false).map_err(|e| e.0.m);
            assert_eq!(hits.unwrap()["results"][0]["path"], file);
        }
        let below = json!({ "query": "print", "scope": "Client/Ui" });
        let below = script_grep_shaped(&root, &source, &below, false).map_err(|e| e.0.m);
        assert_eq!(below.unwrap()["totalMatches"], 1);
        std::fs::write(source.join("Client/Build.luau"), "print(2)").unwrap();
        let folder = json!({ "query": "print", "scope": "ui" });
        let folder = script_grep_shaped(&root, &source, &folder, false).map_err(|e| e.0.m);
        assert_eq!(folder.unwrap()["totalMatches"], 1);
        let far = json!({ "path": "Panel", "startLine": 7 });
        let far = read_at(&root, &source, &far).map_err(|e| e.0.m);
        assert!(far.unwrap_err().ends_with("has 1 lines, none at 7"));
        for typed in [
            "Panle",
            "Panle.luau",
            "Ui/Panle",
            "ui.panle",
            "Panle.client",
        ] {
            let unknown = read_at(&root, &source, &json!({ "path": typed }));
            let unknown = unknown.map_err(|e| e.0.m).unwrap_err();
            assert!(
                unknown.ends_with("; nearest: src/Client/Ui/Panel/init.client.luau"),
                "{unknown}"
            );
        }
        for typed in ["Client", "src/client/"] {
            let folder = read_at(&root, &source, &json!({ "path": typed }));
            assert_eq!(
                super::script_read_text(&folder.map_err(|e| e.0.m).unwrap()),
                "src/Client is a folder; its scripts and their lines, read one with sr NAME:\n\
                 src/Client: Build 1\nsrc/Client/Ui/Panel: init 1"
            );
        }
        let nowhere = json!({ "query": "print", "scope": "Client/Shop" });
        assert!(script_grep_shaped(&root, &source, &nowhere, false).is_err());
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
        // The name can also be read as a function of a script.
        for (dir, text) in [("A", "local function server() end"), ("B", "print(1)")] {
            std::fs::write(source.join(dir).join("Main.server.luau"), text).unwrap();
        }
        let main = read_at(&root, &source, &json!({ "path": "Main.server" }));
        let main = main.map_err(|e| e.0.m).unwrap_err();
        assert!(main.starts_with("Main.server names 2 scripts"), "{main}");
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
    fn an_instance_path_leads_to_its_file_by_the_names_of_the_files() {
        let root = crate::tests::support::temp_dir("script-by-place");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = std::fs::remove_dir_all(&root);
        });
        let tree = json!({"ReplicatedStorage": {
            "Lib": {"$path": "lib"},
            "One": {"$path": "single.luau"},
        }});
        for (file, text) in [
            ("src/ReplicatedStorage/Shop/init.luau", "return 1"),
            ("src/ReplicatedStorage/Shop/Prices.v2.luau", "return 1"),
            ("src/ReplicatedStorage/Twin.luau", "return 1"),
            ("src/ReplicatedStorage/Twin_1.luau", "return 1"),
            ("src/ServerScriptService/Main.server.luau", "print(1)"),
            ("lib/init.luau", "return 1"),
            ("lib/Util.luau", "return 1"),
            ("single.luau", "return 1"),
            (
                "renium.project.jsonc",
                &json!({"schemaVersion": 1, "tree": tree}).to_string(),
            ),
        ] {
            let file = root.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }
        let source = root.join("src");
        let mapping = super::ScriptMapping::new(&root, &source);
        for (named, file) in [
            (
                "game.ReplicatedStorage.Shop",
                "src/ReplicatedStorage/Shop/init.luau",
            ),
            (
                "ReplicatedStorage.Shop.Prices.v2",
                "src/ReplicatedStorage/Shop/Prices.v2.luau",
            ),
            (
                "ServerScriptService.Main",
                "src/ServerScriptService/Main.server.luau",
            ),
            ("ReplicatedStorage.Lib", "lib/init.luau"),
            ("ReplicatedStorage.Lib.Util", "lib/Util.luau"),
            ("ReplicatedStorage.One", "single.luau"),
        ] {
            let found = mapping.file(named).map_err(|error| error.0.m);
            assert_eq!(found.unwrap(), file);
            assert_eq!(mapping.first_file(named).unwrap(), file);
        }
        let twin = mapping.first_file("ReplicatedStorage.Twin").unwrap();
        assert_eq!(twin, "src/ReplicatedStorage/Twin.luau");
        assert_eq!(mapping.first_file("ReplicatedStorage.Lib.Main"), None);
        assert_eq!(mapping.first_file("CorePackages.Shop"), None);
        for (named, is_module) in [
            ("ReplicatedStorage.Shop", true),
            ("ReplicatedStorage.Lib.Util", true),
            ("ReplicatedStorage.One", true),
            ("ServerScriptService.Main", false),
            ("ReplicatedStorage.Lib.Bank", false),
        ] {
            assert_eq!(mapping.has_module_at(named), is_module, "{named}");
        }
        assert!(mapping.built.get().is_none(), "The names were enough");
        let path = mapping.instance_path(&root.join("lib/Util.luau"));
        let path = path.map_err(|error| error.0.m).unwrap();
        assert_eq!(path.as_deref(), Some("ReplicatedStorage.Lib.Util"));
        let twin = mapping.file("ReplicatedStorage.Twin");
        let twin = twin.map_err(|error| error.0.m).unwrap();
        assert_eq!(twin, "src/ReplicatedStorage/Twin.luau");
        assert!(mapping.file("ReplicatedStorage.Shop.Prices").is_err());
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
        assert_eq!(named("Main:5-9,Buy,20"), ("Main", 2, vec!["Buy"]));
        assert_eq!(named("src/A.luau:1-60,200-"), ("src/A.luau", 2, vec![]));
        assert_eq!(named("Main:1:60"), ("Main", 1, vec![]));
        assert_eq!(named("Main:L1-L60"), ("Main", 1, vec![]));
        assert_eq!(named("C:/x/A.luau"), ("C:/x/A.luau", 0, vec![]));
        assert_eq!(named("C:\\x\\A.luau:16-19"), ("C:\\x\\A.luau", 1, vec![]));
        assert_eq!(named("C:/x/A.luau:Buy"), ("C:/x/A.luau", 0, vec!["Buy"]));
        assert_eq!(
            named("Main:On(\"Shop:Buy, Sell\"), Items[\"a,b\"]"),
            ("Main", 0, vec!["On(\"Shop:Buy, Sell\")", "Items[\"a,b\"]"])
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

    #[test]
    fn an_outline_tells_what_a_script_is_made_of_in_names_a_read_takes() {
        let root = crate::tests::support::temp_dir("script-outline");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = std::fs::remove_dir_all(&root);
        });
        let source = root.join("src");
        std::fs::create_dir_all(&source).unwrap();
        let products = (1..=40).map(|index| {
            format!("\t[\"Pack {index}\"] = {{\n\t\tId = {index},\n\t\tBuy = function(player)\n\t\tend,\n\t}},\n")
        });
        let speeds = (1..=30).map(|index| format!("\tSpeed{index} = {index},\n"));
        let config = "\
local Config = {
\tCash = 5,
\tGems = 6,
\tShop = {
\t\tOpen = true,
\t},
\t{
\t\tName = \"Sword\",
\t},
\tKinds = {
\t\t{
\t\t\tType = \"A\",
\t\t},
\t\t{
\t\t\tType = \"A\",
\t\t},
\t\t{ 1 },
\t\t{ 2 },
\t},
}
local Small = { 1 }
Config.Shop.Buy = function(player) end
Remotes.On(\"Buy\", function(player)
end)
return Config
";
        for (name, text) in [
            ("Config", config.to_owned()),
            (
                "Products",
                format!("return {{\n{}}}\n", products.collect::<String>()),
            ),
            (
                "Speeds",
                format!("return {{\n{}}}\n", speeds.collect::<String>()),
            ),
            ("Steps", "print(1)\n".repeat(20)),
            (
                "Fruits",
                "local RATE = 2\nreturn {\n\tNames = { Apple = \"Big\" },\n\t{ Name = \"Apple\" },\n}\n".to_owned(),
            ),
        ] {
            std::fs::write(source.join(format!("{name}.luau")), text).unwrap();
        }
        let mapping = super::ScriptMapping::new(&root, &source);
        let read = |path: &str, names: &[&str]| {
            let request = json!({ "path": path, "fn": names });
            let value = super::script_read_with(&mapping, &request, Some(10));
            super::script_read_text(&value.map_err(|error| error.0.m).unwrap())
        };
        let listed = |path: &str| read(path, &[]).split_once('\n').unwrap().1.to_owned();
        assert_eq!(
            listed("Config"),
            "2-3 Config.Cash, Gems\n4-6 Config.Shop\n7-9 Config[Name=\"Sword\"]\n\
             10-19 Config.Kinds\n22 Config.Shop.Buy(player)\n23-24 Remotes.On(\"Buy\")"
        );
        let products = listed("Products");
        assert!(products.starts_with("4-200 [\"Pack 1\"].Buy(player), [\"Pack 2\"].Buy, "));
        assert!(products.contains(", \u{2026} +") && !products.contains('\n'));
        assert!(listed("Speeds").starts_with("2-31 Speed1, Speed2, "));
        assert_eq!(read("Steps", &[]).lines().count(), 11);
        for (path, name, first) in [
            (
                "Config",
                "Remotes.On(\"Buy\")",
                "23-24/25 Remotes.On(\"Buy\")",
            ),
            ("Config", "Buy", "22/25 Config.Shop.Buy"),
            ("Config", "Gems", "3/25 Config.Gems"),
            ("Config", "Sword", "7-9/25 Config[Name=\"Sword\"]"),
            ("Config", "gems", "3/25 Config.Gems"),
            ("Products", "Pack 2", "7-11/202 [\"Pack 2\"]"),
            ("Fruits", "RATE", "1/5 RATE"),
        ] {
            let text = read(path, &[name]);
            assert_eq!(text.lines().next(), Some(first), "{name}");
        }
        assert!(read("Config.Shop.Buy", &[]).starts_with("22/25 Config.Shop.Buy\n"));
        assert_eq!(
            read("Fruits", &["Apple", "Ratte"]),
            "No function or key Ratte in src/Fruits.luau; nearest: RATE\n\
             3/5 Names.Apple\n\tNames = { Apple = \"Big\" },\n\
             4/5 [Name=\"Apple\"]\n\t{ Name = \"Apple\" },"
        );
        let missing = read("Config.Shopp", &[]);
        assert!(missing.starts_with("No function or key Shopp in src/Config.luau; nearest: Shop"));
        assert!(missing.contains("; its outline instead\n2-3 Config.Cash, Gems\n"));
        let search = |words: &[&str]| {
            let request = json!({ "keywords": words });
            let found = super::script_search_at(&root, &source, &request, true);
            script_hits_text(&found.map_err(|failure| failure.0.m).unwrap())
        };
        assert_eq!(search(&["gems Sword"]), "src/Config.luau 25 lines");
        assert_eq!(
            search(&["Cash,Speed1", "Apple"]),
            "no script holds all of these; the number that holds each: Cash 1, Speed1 1, Apple 1"
        );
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
            script_grep_shaped(&root, &source, &parameters, false).map_err(|failure| failure.0.m)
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
        for (query, told) in [
            (
                json!({
                    "query": "grant\\w+", "regex": true, "caseInsensitive": true,
                    "onlyMatching": true, "scope": "src/Server",
                }),
                "src/Server/Shop.server.luau\n1: grantSpins\n3: GrantSpins\n3: grantSpins",
            ),
            (
                json!({ "query": "SPINS", "caseInsensitive": true, "onlyMatching": true }),
                "src/Server/Shop.server.luau\n1: Spins\n3: Spins\n3: Spins",
            ),
            (
                json!({ "query": "grant", "caseInsensitive": true, "count": true }),
                "src/Server/Shop.server.luau 2\nsrc/ServerOther/Wheel.luau 1",
            ),
            (
                json!({ "query": "grant", "caseInsensitive": true, "count": true, "limit": 1 }),
                "src/Server/Shop.server.luau 2\n1 of 2 scripts shown; -l N shows more",
            ),
            (
                json!({ "query": "", "count": true }),
                "src/Server/Shop.server.luau 3 lines\nsrc/ServerOther/Wheel.luau 1 lines",
            ),
        ] {
            assert_eq!(script_hits_text(&grep(query).unwrap()), told);
        }
        assert!(grep(json!({ "query": "Grant", "onlyMatching": true, "count": true })).is_err());
        let around =
            grep(json!({ "query": "Grant", "scope": "src/Server", "context": 1 })).unwrap();
        assert_eq!(
            script_hits_text(&around),
            "src/Server/Shop.server.luau\n2- end\n3: GrantSpins = grantSpins"
        );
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
        for (query, instead) in [
            (
                "grantSpins(|Revive(",
                r"unclosed group; use rbx sg -E 'grantSpins\(|Revive\('",
            ),
            (
                "Grant(?!s)",
                "is not supported; use rbx sg -E 'Grant([^s]|$)'",
            ),
            (
                r"(?<![.:\w])(wait|spawn)\(",
                r"use rbx sg -E '(^|[^.:\w])(wait|spawn)\('",
            ),
            (
                r"(?<!task\.)wait\(",
                r"use rbx sg -E 'wait\(' --not 'task.wait('",
            ),
            ("(?<!a|b)c", "is not supported; --not TEXT leaves lines out"),
            (
                r"coins\.(\w+",
                "is not a regular expression: unclosed group",
            ),
            (
                r"(a)\1",
                "is not a regular expression: backreferences are not supported",
            ),
        ] {
            let refused = grep(json!({ "query": query, "regex": true })).unwrap_err();
            assert!(refused.ends_with(instead), "{refused}");
        }
        let texts = |query: &str, more: serde_json::Value| {
            let mut request = json!({ "query": query });
            request
                .as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            let value = super::script_grep_shaped(&root, &source, &request, true);
            script_hits_text(&value.map_err(|failure| failure.0.m).unwrap())
        };
        std::fs::write(
            source.join("ServerOther/Buy.client.luau"),
            "\
local function buy()
\tGrant(1)
end
Grant(2)
Remotes.On(\"Grant:Buy\", function()
\tGrant(3)
end)
Grant(4)
",
        )
        .unwrap();
        let client = "src/ServerOther/Buy.client.luau";
        for (query, more, told) in [
            (
                "Grant(",
                json!({}),
                format!(
                    "{client}\n1-3 buy\n2: Grant(1)\ntop level\n4: Grant(2)\n\
                     5-7 Remotes.On(\"Grant:Buy\")\n6: Grant(3)\ntop level\n8: Grant(4)"
                ),
            ),
            (
                "Grant:Buy",
                json!({ "fn": true }),
                format!(
                    "{client}\n5-7 Remotes.On(\"Grant:Buy\")\n\
                     Remotes.On(\"Grant:Buy\", function()\n\tGrant(3)\nend)"
                ),
            ),
            (
                "Grant",
                json!({ "limit": 2 }),
                format!(
                    "src/Server/Shop.server.luau\n3: GrantSpins = grantSpins\n\
                     {client} 1 of 5\n1-3 buy\n2: Grant(1)\n\
                     src/ServerOther: Wheel 1\n2 of 7 lines shown; -l N shows more"
                ),
            ),
            (
                "Grant",
                json!({ "limit": 4, "offset": 3 }),
                format!(
                    "{client} 4 of 5\n4: Grant(2)\n5-7: Remotes.On(\"Grant:Buy\", function()\n\
                     6: Grant(3)\ntop level\n8: Grant(4)\n4-7 of 7 lines shown"
                ),
            ),
            (
                "Grant",
                json!({ "limit": 3, "fn": true }),
                format!(
                    "src/Server/Shop.server.luau\n3: GrantSpins = grantSpins\n\
                     {client} 1 of 5\n1-3 buy\n2: Grant(1)\n\
                     src/ServerOther/Wheel.luau\n1: api.GrantRevive(player)\n\
                     3 of 10 lines shown; -l N shows more"
                ),
            ),
            (
                "Grant\\(2\\)",
                json!({ "scope": "*.client.luau" }),
                format!("no literal match; as a pattern (-E):\n{client}\n4: Grant(2)"),
            ),
            (
                "rant",
                json!({ "scope": "src/**/W*.luau", "count": true }),
                "src/ServerOther/Wheel.luau 1/1 lines".to_owned(),
            ),
            (
                "",
                json!({ "count": true }),
                "src/Server/Shop.server.luau 3 lines\nsrc/ServerOther/Buy.client.luau 8 lines\n\
                 src/ServerOther/Wheel.luau 1 lines"
                    .to_owned(),
            ),
            (
                "grantrevive",
                json!({ "scope": "serverother" }),
                "no match in this letter case; in any (-i):\n\
                 src/ServerOther/Wheel.luau\n1: api.GrantRevive(player)"
                    .to_owned(),
            ),
            (
                "grant\\w+\\(",
                json!({ "scope": "Wheel" }),
                "no match as typed; as a pattern in any letter case (-Ei):\n\
                 src/ServerOther/Wheel.luau\n1: api.GrantRevive(player)"
                    .to_owned(),
            ),
            (
                "Grant",
                json!({ "word": true, "scope": "Wheel" }),
                "no matches in any letter case in src/ServerOther/Wheel.luau".to_owned(),
            ),
            (
                "rbxassetid://10066931761",
                json!({ "scope": "'Wheel'" }),
                "no matches in any letter case in src/ServerOther/Wheel.luau; \
                 `rbx f --contains rbxassetid://10066931761` searches the values of instances"
                    .to_owned(),
            ),
            (
                "Grant",
                json!({ "word": true, "scope": ["Wheel,Buy:1-3", "Wheell"] }),
                "--in Wheell: no script, folder or instance; nearest: src/ServerOther/Wheel.luau\n\
                 src/ServerOther/Buy.client.luau\n1-3 buy\n2: Grant(1)"
                    .to_owned(),
            ),
            (
                "Grant",
                json!({ "scope": "buy.client.luau:4-5" }),
                "src/ServerOther/Buy.client.luau\n4: Grant(2)\n\
                 5-7: Remotes.On(\"Grant:Buy\", function()"
                    .to_owned(),
            ),
        ] {
            assert_eq!(texts(query, more.clone()), told, "{query} {more}");
        }
        for (file, text) in [
            (
                "Names",
                "local Names = {\n\tSell = \"SHOP:Sell\",\n}\nreturn Names\n",
            ),
            (
                "Server",
                "\
const Names = require(script.Parent.Names)
local BUY = \"SHOP:Buy\"
const PREFIX = \"SHOP:\"
local sellAll = Remotes:WaitForChild(\"SellAll\")
On(BUY, onBuy)
On(Names.Sell, onSell)
On(`SHOP:{self.Kind}:Drop`, onDrop)
sellAll.OnServerEvent:Connect(onAll)
On(PREFIX .. \"Trade\", onTrade)
local mode = \"SHOP:Buy\"
mode = other
",
            ),
            (
                "Docs",
                "--[[\nTrade\n]]\nlocal x = 1 -- Trade\nconst function Trade() end\n",
            ),
        ] {
            std::fs::create_dir_all(source.join("Net")).unwrap();
            std::fs::write(source.join(format!("Net/{file}.luau")), text).unwrap();
        }
        let server = "src/Net/Server.luau";
        for (query, more, told) in [
            (
                "SHOP:Buy",
                json!({}),
                format!(
                    "{server}\n2: local BUY = \"SHOP:Buy\"\n5: On(BUY, onBuy)\n\
                     10: local mode = \"SHOP:Buy\""
                ),
            ),
            (
                "SHOP:Sell",
                json!({}),
                format!(
                    "src/Net/Names.luau\n2: Sell = \"SHOP:Sell\",\n{server}\n6: On(Names.Sell, onSell)"
                ),
            ),
            (
                "SellAll",
                json!({}),
                format!(
                    "{server}\n4: local sellAll = Remotes:WaitForChild(\"SellAll\")\n\
                     8: sellAll.OnServerEvent:Connect(onAll)"
                ),
            ),
            (
                "SHOP:Trade",
                json!({}),
                format!("{server}\n9: On(PREFIX .. \"Trade\", onTrade)"),
            ),
            (
                "SHOP:Pets:Drop",
                json!({}),
                format!(
                    "a name built from pieces may be this one: {server}:7\n\
                     {server}\n7: On(`SHOP:{{self.Kind}}:Drop`, onDrop)"
                ),
            ),
            (
                "Drop",
                json!({ "words": ["Trade", "Net/Server"] }),
                format!(
                    "read as rbx sg -e Drop -e Trade; a script or folder to search goes after --in\n\
                     {server}\n7: On(`SHOP:{{self.Kind}}:Drop`, onDrop)\n\
                     9: On(PREFIX .. \"Trade\", onTrade)"
                ),
            ),
            (
                "Drop",
                json!({ "words": ["Names"] }),
                "searched only in Names; rbx sg -e Drop -e Names finds any of the texts\n\
                 no matches in any letter case in src/Net/Names.luau"
                    .to_owned(),
            ),
            (
                "Trade",
                json!({ "scope": "Docs", "limit": 1 }),
                "src/Net/Docs.luau 1 of 3\n5: const function Trade() end\n\
                 1 of 3 lines shown; -l N shows more"
                    .to_owned(),
            ),
        ] {
            assert_eq!(texts(query, more.clone()), told, "{query} {more}");
        }
        std::fs::create_dir_all(source.join("Many")).unwrap();
        for number in 10..61 {
            let text = format!("Grab({number})\n");
            std::fs::write(source.join(format!("Many/Grab{number}.luau")), text).unwrap();
            let gap = " ".repeat(400);
            let text = format!("local kept = 1{gap}Hide()\n");
            std::fs::write(source.join(format!("Many/Weld{number}.luau")), text).unwrap();
        }
        assert_eq!(
            texts("Hide", json!({})),
            "src/Many/Weld10.luau (50 more scripts have this text, all in src/Many)\n\
             1: \u{2026} [400 spaces] Hide()"
        );
        let told = texts("Grab", json!({}));
        assert!(
            told.starts_with("src/Many/Grab10.luau\n1: Grab(10)\n"),
            "{told}"
        );
        assert!(told.contains("\nsrc/Many: Grab30 1, Grab31 1, "), "{told}");
        assert!(
            told.ends_with(
                "Grab60 1\n20 of 51 lines shown; --in FOLDER, a longer text or -l N shows more"
            ),
            "{told}"
        );
        assert!(grep(json!({ "query": "Grant", "scope": "*.server.lua" })).is_err());
    }
}
