//! What Studio's Script Analysis says of the scripts, without Studio: their
//! type errors, by luau-lsp's analyzer, and the names of Roblox's API they use
//! that have a newer one.
use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use rbx_reflection::{PropertyDescriptor as RbxPropertyDescriptor, PropertyKind, PropertyTag};
use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::chunk_names;
use super::kept_types::{self, Kept, Keys, Place, Results};
use super::luau_constants::{Constant, Constants};
use super::luau_names::{Names, with_names};
use super::requires::{Written, astray_in, note_astray, told_file};
use super::tools::{ScriptMapping, has_script_extension, read_script, relative};
use crate::app::mcp::checks::{Chunk, quoted};
use crate::project::config;
use crate::project::sourcemap::SourcemapNode;
use crate::project::unit_tests::is_test;
use crate::project::version_control::{Repository, commit_id};
use crate::settings::bytecode::SettingsBytecode;
use crate::studio::automation::trial::Changed;
use crate::system::LockRecover;
use crate::system::files::{discard_directory, path_key, service_settings_path};
use crate::system::tools::{fetched, fetched_program};

/// The analyzer and the types of Roblox's API of this release, which
/// `tools/generate-type-checker.mjs` renews.
#[derive(Deserialize)]
struct Pinned {
    version: String,
    /// The SHA-256 of the program of each build.
    programs: HashMap<String, String>,
    /// The commit of luau-lsp the types are from, and their SHA-256.
    commit: String,
    types: String,
}

const BUILD: &str = if cfg!(windows) {
    "win64"
} else if cfg!(target_os = "macos") {
    "macos"
} else if cfg!(target_arch = "aarch64") {
    "linux-arm64"
} else {
    "linux-x86_64"
};
/// What Roblox still takes and the definitions leave out: a function, and the
/// old methods of signals, which go before `SIGNAL`. These ask for so many
/// arguments that each call of one is told, and still give the types of what
/// they return and call.
const SPAWN: &str = "\n@[deprecated { use = \"task.spawn\" }]\ndeclare function Spawn(callback: (dt: number, gt: number) -> ())\n";
const SIGNAL: &str = "    Wait: (self: RBXScriptSignal<";
const OLD_SIGNAL: &str = "    wait: (self: RBXScriptSignal<T...>, a: never, b: never, c: never, d: never, e: never, f: never, g: never, h: never) -> T...,\n    connect: (self: RBXScriptSignal<T...>, callback: (T...) -> (), a: never, b: never, c: never, d: never, e: never, f: never, g: never) -> RBXScriptConnection,\n";
const LEFT_OUT_TOLD: [&str; 2] = ["Argument count mismatch. Function", " expects 9 arguments"];
/// A type no script has, which the copy of each script names first: what is
/// told of it says that the analyzer read that script.
const MARK: &str = "local _renium_checked: renium_checked; ";
const MARK_TOLD: &str = "'renium_checked'";
/// The old methods of signals and their connections and the newer ones.
const OF_SIGNALS: [(&str, &str); 3] = [
    ("connect", "Connect"),
    ("wait", "Wait"),
    ("disconnect", "Disconnect"),
];
/// The old methods whose newer one took and gave the same when both were
/// called in Studio, by the class that has the newer one.
const SAME: [(&str, &str, &str); 38] = [
    ("BadgeService", "AwardBadge", "AwardBadgeAsync"),
    ("BasePart", "getMass", "GetMass"),
    ("BasePart", "resize", "Resize"),
    ("BodyPosition", "lastForce", "GetLastForce"),
    ("Humanoid", "ApplyDescription", "ApplyDescriptionAsync"),
    (
        "Humanoid",
        "ApplyDescriptionReset",
        "ApplyDescriptionResetAsync",
    ),
    ("Humanoid", "takeDamage", "TakeDamage"),
    ("Instance", "children", "GetChildren"),
    ("Instance", "clone", "Clone"),
    ("Instance", "destroy", "Destroy"),
    ("Instance", "findFirstChild", "FindFirstChild"),
    ("Instance", "getChildren", "GetChildren"),
    ("Instance", "isDescendantOf", "IsDescendantOf"),
    (
        "Lighting",
        "getMinutesAfterMidnight",
        "GetMinutesAfterMidnight",
    ),
    (
        "Lighting",
        "setMinutesAfterMidnight",
        "SetMinutesAfterMidnight",
    ),
    (
        "MarketplaceService",
        "GetProductInfo",
        "GetProductInfoAsync",
    ),
    (
        "MarketplaceService",
        "PlayerOwnsAsset",
        "PlayerOwnsAssetAsync",
    ),
    (
        "MarketplaceService",
        "PlayerOwnsBundle",
        "PlayerOwnsBundleAsync",
    ),
    ("Model", "move", "MoveTo"),
    ("Model", "moveTo", "MoveTo"),
    ("Object", "isA", "IsA"),
    ("Player", "IsFriendsWith", "IsFriendsWithAsync"),
    ("Player", "IsInGroup", "IsInGroupAsync"),
    ("Player", "LoadCharacter", "LoadCharacterAsync"),
    (
        "Player",
        "LoadCharacterWithHumanoidDescription",
        "LoadCharacterWithHumanoidDescriptionAsync",
    ),
    (
        "Players",
        "CreateHumanoidModelFromDescription",
        "CreateHumanoidModelFromDescriptionAsync",
    ),
    (
        "Players",
        "CreateHumanoidModelFromUserId",
        "CreateHumanoidModelFromUserIdAsync",
    ),
    (
        "Players",
        "GetHumanoidDescriptionFromOutfitId",
        "GetHumanoidDescriptionFromOutfitIdAsync",
    ),
    (
        "Players",
        "GetHumanoidDescriptionFromUserId",
        "GetHumanoidDescriptionFromUserIdAsync",
    ),
    ("Players", "getPlayers", "GetPlayers"),
    ("Players", "playerFromCharacter", "GetPlayerFromCharacter"),
    ("Players", "players", "GetPlayers"),
    ("RocketPropulsion", "fire", "Fire"),
    ("ServiceProvider", "getService", "GetService"),
    ("ServiceProvider", "service", "GetService"),
    ("Sound", "pause", "Pause"),
    ("Sound", "play", "Play"),
    ("Sound", "stop", "Stop"),
];
/// The members of what is no instance that Studio also takes in lower case.
const SAME_OF_VALUES: [(&str, &str); 6] = [
    (
        "CFrame",
        "inverse lerp lookVector pointToObjectSpace pointToWorldSpace rightVector toAxisAngle \
         toEulerAnglesXYZ toEulerAnglesYXZ toObjectSpace toOrientation toWorldSpace upVector \
         vectorToObjectSpace vectorToWorldSpace x y z",
    ),
    ("Color3", "b g lerp r"),
    ("Ray", "unit"),
    ("UDim2", "lerp"),
    ("Vector2", "lerp magnitude unit x y"),
    ("Vector3", "lerp magnitude unit x y z"),
];
/// The old global functions and what is named as the newer one.
const GLOBALS: [(&str, &str); 6] = [
    ("Delay", "task.delay"),
    ("delay", "task.delay"),
    ("Spawn", "task.spawn"),
    ("spawn", "task.spawn"),
    ("Wait", "task.wait"),
    ("wait", "task.wait"),
];
/// The old functions waited for the second frame at least; with this time the
/// newer ones do too, and not for a third one.
const TWO_FRAMES: f64 = 0.029;
/// The type errors listed one by one, of all the scripts and of one alone.
const LISTED: [usize; 2] = [40, 120];
/// So few are listed without a look at what the last commit has of them.
const LISTED_AS_THEY_ARE: usize = 5;
const LISTED_PLACES: usize = 8;
/// Lint that says how code is laid out and not what is wrong with it.
const STYLE: [&str; 6] = [
    "FunctionUnused",
    "ImplicitReturn",
    "ImportUnused",
    "LocalShadow",
    "LocalUnused",
    "SameLineStatement",
];

fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("a pattern of this file")
}

/// The analyzer and the types it reads.
fn tools() -> Result<(PathBuf, String)> {
    let pins = serde_json::from_str::<Pinned>(include_str!("../../type-checker.json"))?;
    let folder = crate::app::update::user_data_dir()?
        .join("cache")
        .join("luau-lsp");
    fs::create_dir_all(&folder)?;
    let version = &pins.version;
    let releases = "https://github.com/JohnnyMorganz/luau-lsp/releases/download";
    let program = format!("{releases}/{version}/luau-lsp-{BUILD}.zip");
    let types = format!(
        "https://raw.githubusercontent.com/JohnnyMorganz/luau-lsp/{}/scripts/globalTypes.None.d.luau",
        pins.commit
    );
    let kept = folder.join("roblox.d.luau");
    let (program, types) = rayon::join(
        || fetched_program("luau-lsp", version, &program, &pins.programs[BUILD]),
        || fetched(&kept, &types, None, &pins.types),
    );
    let mut types = String::from_utf8(types?)?;
    if let Some(at) = types.find(SIGNAL) {
        types.insert_str(at, OLD_SIGNAL);
    }
    types.push_str(SPAWN);
    if let Some(newer) = rbx_reflection_database::additions() {
        super::newer_types::add(&mut types, newer);
    }
    Ok((program?, types))
}

/// What stands before the first token of a script.
pub(crate) struct Head {
    /// The `--!strict`, `--!nonstrict` or `--!nocheck` that counts.
    pub(crate) mode: Option<Range<usize>>,
    /// Where the script begins, after a byte order mark.
    pub(crate) start: usize,
    /// Where its first token is.
    pub(crate) end: usize,
}

impl Head {
    pub(crate) fn of(source: &str) -> Self {
        let start = source.len() - source.trim_start_matches('\u{feff}').len();
        let (mut mode, mut end) = (None, start);
        loop {
            end = source.len() - source[end..].trim_start().len();
            let Some(comment) = source[end..].strip_prefix("--") else {
                return Self { mode, start, end };
            };
            let long = comment.strip_prefix('[').and_then(|opened| {
                let level = opened.trim_start_matches('=');
                let level = level
                    .starts_with('[')
                    .then_some(opened.len() - level.len())?;
                Some(format!("]{}]", "=".repeat(level)))
            });
            let until = match &long {
                Some(close) => comment.find(close).map(|at| at + close.len()),
                None => comment.find('\n'),
            };
            let until = end + 2 + until.unwrap_or(comment.len());
            let text = source[end..until].trim_end();
            if mode.is_none() && ["--!strict", "--!nonstrict", "--!nocheck"].contains(&text) {
                mode = Some(end..end + text.len());
            }
            end = until;
        }
    }
}

/// A script to check: its file, the name an answer gives it and its text.
#[derive(Clone)]
pub(crate) struct Checked {
    file: PathBuf,
    /// It is no script of the game but Luau that a kept check runs in it, so
    /// it has Renium's names, such as `me`.
    of_check: bool,
    pub(crate) name: String,
    pub(crate) text: String,
}

/// Something the analyzer says of a script, and the line and column where what
/// it says it of ends.
struct Told {
    script: usize,
    line: usize,
    column: usize,
    kind: String,
    text: String,
    old: Option<OldName>,
}

/// An old name the analyzer tells of.
struct OldName {
    /// Its last byte and one.
    end: usize,
    name: String,
    /// The newer one, with its class where that is another.
    newer: String,
    /// Whether the newer one does the same.
    is_same: bool,
}

/// The files of a sourcemap by their whole paths, or by those of their copies,
/// which leave `copies`, and each instance by a path of its own: the analyzer
/// checks one script of those it has under one path.
fn place_files(node: &mut SourcemapNode, root: &Path, copies: &mut HashMap<String, PathBuf>) {
    for path in &mut node.file_paths {
        let file = root.join(&*path);
        let file = copies.remove(&path_key(&file)).unwrap_or(file);
        *path = file.to_string_lossy().replace('\\', "/");
    }
    let mut named = HashMap::new();
    for child in &mut node.children {
        let count = named.entry(child.name.clone()).or_insert(0);
        *count += 1;
        if *count > 1 {
            child.name = format!("{}[{count}]", child.name);
        }
        place_files(child, root, copies);
    }
}

/// The `.luaurc` of `folder` as copies of its scripts need it: with whole
/// paths, and with no other mode where all are read as strict.
fn settings_of(folder: &Path, strict: bool) -> Option<String> {
    static ALIASES: LazyLock<Regex> = LazyLock::new(|| pattern(r#""aliases"\s*:\s*\{[^}]*"#));
    static ALIAS: LazyLock<Regex> = LazyLock::new(|| pattern(r#"(:\s*")([^"@~][^"]*)"#));
    static MODE: LazyLock<Regex> = LazyLock::new(|| pattern(r#"("languageMode"\s*:\s*")\w+"#));
    let text = fs::read_to_string(folder.join(".luaurc")).ok()?;
    let whole = |alias: &Captures| {
        let path = folder.join(&alias[2]);
        format!("{}{}", &alias[1], path.to_string_lossy().replace('\\', "/"))
    };
    let text = ALIASES.replace(&text, |aliases: &Captures| {
        ALIAS.replace_all(&aliases[0], whole).into_owned()
    });
    Some(match strict {
        true => MODE.replace(&text, "${1}strict").into_owned(),
        false => text.into_owned(),
    })
}

/// Where copies of the scripts of `folder` go: a folder in `work` for each
/// `.luaurc` that counts for them, one in the other.
fn copies_of(
    folder: &Path,
    (work, strict): (&Path, bool),
    made: &mut HashMap<PathBuf, PathBuf>,
) -> Result<PathBuf> {
    if let Some(copies) = made.get(folder) {
        return Ok(copies.clone());
    }
    let mut copies = match folder.parent() {
        Some(around) => copies_of(around, (work, strict), made)?,
        None => work.to_path_buf(),
    };
    if let Some(settings) = settings_of(folder, strict) {
        copies.push(made.len().to_string());
        fs::create_dir(&copies)?;
        fs::write(copies.join(".luaurc"), settings)?;
    }
    made.insert(folder.to_path_buf(), copies.clone());
    Ok(copies)
}

/// The text of the copy of a script the analyzer reads: with `MARK` before the
/// first token and every line where it was.
fn copy_of(text: &str, strict: bool) -> String {
    let head = Head::of(text);
    let mut before = format!("{}{}", " ".repeat(head.start), &text[head.start..head.end]);
    if let Some(mode) = head.mode.filter(|_| strict) {
        before.replace_range(mode, "--!strict");
    }
    // Nothing follows a comment on its line.
    let ends = if head.end == text.len() { "\n" } else { "" };
    format!("{before}{ends}{MARK}{}", &text[head.end..])
}

/// What the analyzer printed of the copies of these scripts, and which of them
/// it read.
fn read_told(printed: &str, scripts: &[&Checked]) -> (Vec<Told>, BTreeSet<usize>) {
    static LINE: LazyLock<Regex> = LazyLock::new(|| {
        pattern(r"renium_checked_(\d+)\.luau(?: \[game/.*\])?:\d+\.\d+-(\d+)\.(\d+): (\w+): (.*)$")
    });
    static OTHER: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"^\S.*(?: \[game/.*\])?:\d+\.\d+-\d+\.\d+: \w+: "));
    static MODULE: LazyLock<Regex> = LazyLock::new(|| pattern(r"'[^']* \[(game/[^']*)\]'"));
    let marked = scripts.iter().map(|script| {
        let before = &script.text[..Head::of(&script.text).end];
        before.matches('\n').count() + 1
    });
    let marked = marked.collect::<Vec<_>>();
    let mut told = Vec::<Told>::new();
    let (mut checked, mut seen) = (BTreeSet::new(), HashSet::new());
    // Whether the line before belongs to what is told of a script.
    let mut goes_on = false;
    for line in printed.lines() {
        let Some(found) = LINE.captures(line) else {
            goes_on &= !OTHER.is_match(line);
            if goes_on && let Some(last) = told.last_mut() {
                last.text.push(' ');
                last.text.push_str(line.trim());
            }
            continue;
        };
        let number = |part: usize| found[part].parse().unwrap_or(1);
        let (script, at, column) = (number(1), number(2), number(3));
        goes_on = false;
        if found[5].contains(MARK_TOLD) {
            checked.insert(script);
        } else if script < scripts.len() && seen.insert(line) {
            // A test finds describe, it and expect where it runs.
            let checked = scripts[script];
            goes_on = !(found[5].starts_with("Unknown global '")
                && (checked.of_check || is_test(&checked.file)));
        }
        if goes_on {
            told.push(Told {
                script,
                line: at,
                column: match at == marked[script] {
                    true => column.saturating_sub(MARK.len()),
                    false => column,
                },
                kind: found[4].to_string(),
                text: found[5].to_string(),
                old: None,
            });
        }
    }
    for told in &mut told {
        told.text = MODULE.replace_all(&told.text, "'$1'").into_owned();
    }
    told.sort_by_key(|told| (told.script, told.line));
    (told, checked)
}

/// Whether the place turned Luau's new type solver off, by which Studio then
/// tells its errors.
fn has_old_solver(source: &Path) -> Result<bool> {
    let store = service_settings_path(&source.join("Workspace"));
    if !store.exists() {
        return Ok(false);
    }
    let (mut document, rows) = SettingsBytecode::read_by_rows(&store)?;
    let mut instances = document.instances.iter();
    let Some(root) = instances.position(|instance| instance.parent_index.is_none()) else {
        return Ok(false);
    };
    if let Some(mut rows) = rows {
        rows.fill(&mut document, &[root])?;
    }
    let setting = document.instances[root]
        .properties
        .get("UseNewLuauTypeSolver");
    Ok(setting.is_some_and(|setting| setting["name"] == "Disabled"))
}

/// How the analyzer reads the scripts: as if each began with `--!strict`, and
/// with the type solver from before 2025.
#[derive(Clone, Copy)]
struct Reading {
    strict: bool,
    old_solver: bool,
}

/// Runs the analyzer over copies of the scripts: what it tells, and which of
/// them it read.
fn analyze(
    game: &Game,
    scripts: &[&Checked],
    Reading { strict, old_solver }: Reading,
    (program, types): &(PathBuf, String),
) -> Result<(Vec<Told>, BTreeSet<usize>)> {
    let root = game.root;
    static RUNS: AtomicUsize = AtomicUsize::new(0);
    let run = RUNS.fetch_add(1, Ordering::Relaxed);
    let work = std::env::temp_dir().join(format!("renium-types-{}-{run}", std::process::id()));
    let folder = work.join("scripts");
    fs::create_dir_all(&folder)?;
    let checked = (|| {
        let (mut copies, mut made) = (HashMap::new(), HashMap::new());
        for (index, script) in scripts.iter().enumerate() {
            let of = script.file.parent().unwrap_or(root);
            let copy = copies_of(of, (&folder, strict), &mut made)?;
            let copy = copy.join(format!("renium_checked_{index}.luau"));
            fs::write(&copy, copy_of(&script.text, strict))?;
            copies.insert(path_key(&script.file), copy);
        }
        // What these require is read as it is laid over the project.
        let (beside, mut made) = (work.join("beside"), HashMap::new());
        for (index, (file, text)) in game.texts.iter().enumerate() {
            let file = root.join(file);
            let key = path_key(&file);
            if !game.laid.contains(&key) || copies.contains_key(&key) {
                continue;
            }
            fs::create_dir_all(&beside)?;
            let copy = copies_of(file.parent().unwrap_or(root), (&beside, strict), &mut made)?;
            let copy = copy.join(format!("{index}.luau"));
            fs::write(&copy, text)?;
            copies.insert(key, copy);
        }
        // One script more, which has nothing else to read and nothing to stop at.
        let last = scripts.len();
        let proof = folder.join(format!("renium_checked_{last}.luau"));
        fs::write(proof, copy_of("--!strict\n", true))?;
        let mut map = game.map.clone().into_owned();
        place_files(&mut map, root, &mut copies);
        let of_checks = scripts.iter().filter(|script| script.of_check);
        let of_checks = of_checks.filter_map(|script| copies.remove(&path_key(&script.file)));
        map.children.extend(of_checks.map(|copy| {
            SourcemapNode {
                name: copy
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                class_name: "Script".into(),
                file_paths: vec![copy.to_string_lossy().replace('\\', "/")],
                children: Vec::new(),
            }
        }));
        // What a script that is not in the game requires is not known here.
        copies.into_values().try_for_each(fs::remove_file)?;
        let written = |name: &str, bytes: &[u8]| {
            let file = work.join(name);
            fs::write(&file, bytes).map(|()| file.display().to_string())
        };
        let mode = if strict { "strict" } else { "nonstrict" };
        let mode = json!({ "languageMode": mode }).to_string();
        let checker = crate::system::tools::hidden_command(program)
            .args(["analyze", "--formatter=gnu", "--platform=roblox"])
            .arg(format!(
                "--sourcemap={}",
                written("sourcemap.json", &serde_json::to_vec(&map)?)?
            ))
            .arg(format!(
                "--base-luaurc={}",
                written("modes.json", mode.as_bytes())?
            ))
            .arg(format!(
                "--definitions=@roblox={}",
                written("types.d.luau", types.as_bytes())?
            ))
            .arg(format!("--flag:LuauSolverV2={}", !old_solver))
            .arg(&folder)
            .current_dir(&work)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("The type checker did not start")?;
        let _gives_way = crate::system::cores::give_way(checker.id());
        let output = checker.wait_with_output()?;
        let printed = [output.stdout, output.stderr].concat();
        let printed = String::from_utf8_lossy(&printed);
        let (told, mut checked) = read_told(&printed, scripts);
        if !checked.remove(&last) {
            let said = printed.lines().last().unwrap_or_default();
            if said.contains("GLIBC_") {
                bail!(
                    "The type checker needs a newer Linux than this one: {said}. `rbx ck` without --types works here"
                );
            }
            bail!("The type checker failed ({}): {said}", output.status);
        }
        Ok((told, checked))
    })();
    let _ = fs::remove_dir_all(&work);
    checked
}

/// The scripts of a project and the instances they stand in, as the files have
/// them or with others laid over them.
#[derive(Clone)]
struct Game<'a> {
    root: &'a Path,
    map: Cow<'a, SourcemapNode>,
    /// The texts of the scripts by their files, as `map` names those.
    texts: Vec<(String, String)>,
    /// The files whose text here is not the one on the disk.
    laid: HashSet<String>,
}

/// The files of the instances below `node` that are modules without a script,
/// such as those of data.
fn data_files<'a>(node: &'a SourcemapNode, files: &mut Vec<&'a str>) {
    for child in &node.children {
        let is_script = |file: &String| has_script_extension(Path::new(file));
        if child.class_name == "ModuleScript" && !child.file_paths.iter().any(is_script) {
            files.extend(child.file_paths.iter().map(String::as_str));
        }
        data_files(child, files);
    }
}

/// The instance at `path` below `node`, made where there is none.
fn at_path<'n>(node: &'n mut SourcemapNode, path: &[String]) -> &'n mut SourcemapNode {
    let Some((name, below)) = path.split_first() else {
        return node;
    };
    let mut children = node.children.iter();
    let at = children.position(|child| child.name == *name);
    let at = at.unwrap_or_else(|| {
        node.children.push(SourcemapNode {
            name: name.clone(),
            class_name: "Folder".into(),
            file_paths: Vec::new(),
            children: Vec::new(),
        });
        node.children.len() - 1
    });
    at_path(&mut node.children[at], below)
}

/// Takes the instances of a script file out, with all they hold.
fn take_out(node: &mut SourcemapNode, file: &str) {
    let has_file = |child: &SourcemapNode| child.file_paths.iter().any(|path| path == file);
    node.children.retain(|child| !has_file(child));
    node.children
        .iter_mut()
        .for_each(|child| take_out(child, file));
}

impl<'a> Game<'a> {
    fn of(mapping: &'a ScriptMapping) -> Result<Self> {
        let failed = |failure: super::Failure| anyhow::anyhow!(failure.0.m);
        let map = mapping.built().map_err(failed)?;
        let mut texts = mapping.texts(|_| true).map_err(failed)?;
        let mut data = Vec::new();
        data_files(map, &mut data);
        texts.extend(data.into_iter().filter_map(|file| {
            let bytes = fs::read(mapping.root.join(file)).ok()?;
            Some((file.into(), String::from_utf8_lossy(&bytes).into_owned()))
        }));
        Ok(Self {
            root: mapping.root,
            map: Cow::Borrowed(map),
            texts,
            laid: HashSet::new(),
        })
    }

    fn with(&self, changed: &[Changed]) -> Self {
        let mut game = self.clone();
        for Changed {
            file, now, places, ..
        } in changed
        {
            let key = path_key(Path::new(file));
            game.texts
                .retain(|(known, _)| path_key(Path::new(known)) != key);
            let Some(now) = now else {
                take_out(game.map.to_mut(), file);
                continue;
            };
            game.texts.push((file.clone(), now.clone()));
            game.laid.insert(path_key(&self.root.join(file)));
            for (path, class) in places {
                let place = at_path(game.map.to_mut(), path);
                if !place.file_paths.contains(file) {
                    place.class_name.clone_from(class);
                    place.file_paths.insert(0, file.clone());
                }
            }
        }
        game
    }

    fn keys(&self) -> Keys<'_> {
        let texts = self.texts.iter();
        let texts = texts.map(|(file, text)| (path_key(Path::new(file)), &**text));
        let texts = texts.collect::<HashMap<_, _>>();
        let folders = self.texts.iter().flat_map(|(file, _)| {
            let file = self.root.join(file);
            let folders = file.ancestors().skip(1).map(Path::to_path_buf);
            folders.collect::<Vec<_>>()
        });
        let settings = folders.collect::<BTreeSet<_>>().into_iter();
        let settings = settings.filter_map(|folder| settings_of(&folder, false));
        let settings = settings.collect::<Vec<_>>().join("\n");
        let version = env!("CARGO_PKG_VERSION").as_bytes();
        let pins = include_bytes!("../../type-checker.json");
        let newer = rbx_reflection_database::additions().map(|newer| newer.database.version);
        let newer = format!("{newer:?}");
        Keys::new(
            &self.map,
            &[version, &pins[..], newer.as_bytes(), settings.as_bytes()],
            |file| texts.get(&path_key(Path::new(file))).copied(),
        )
    }
}

/// What the type checker tells of the scripts of a game: what an earlier run
/// told, and a new one for the others.
struct Checker<'a> {
    game: &'a Game<'a>,
    keys: &'a Keys<'a>,
    /// The project that keeps the results.
    keeper: &'a Path,
    kept: &'a Results,
    tools: &'a Tools,
}

#[derive(Default)]
struct Tools {
    fetching: Mutex<()>,
    had: OnceLock<(PathBuf, String)>,
}

impl Tools {
    fn get(&self) -> Result<&(PathBuf, String)> {
        let _one_at_a_time = self.fetching.lock_recover();
        if let Some(had) = self.had.get() {
            return Ok(had);
        }
        let tools = tools()?;
        Ok(self.had.get_or_init(|| tools))
    }
}

impl Checker<'_> {
    /// None for a script that is not in the game, which nothing is told of.
    fn key(&self, script: &Checked, reading: Reading) -> Option<String> {
        let key = match script.of_check {
            true => self.keys.of_chunk(&script.text),
            false => (self.keys).of_script(&relative(self.game.root, &script.file))?,
        };
        let Reading { strict, old_solver } = reading;
        Some(format!("{key}{}{}", u8::from(strict), u8::from(old_solver)))
    }

    /// What is told of the scripts, and which of them were read.
    fn told(&self, scripts: &[Checked], reading: Reading) -> Result<(Vec<Told>, BTreeSet<usize>)> {
        let keys = scripts.par_iter().map(|script| self.key(script, reading));
        let keys = keys.collect::<Vec<_>>();
        let missing = |kept: &Results| {
            let open = keys.iter().enumerate().filter_map(|(at, key)| {
                let key = key.as_ref()?;
                (!kept.contains_key(key)).then_some(at)
            });
            open.collect::<Vec<_>>()
        };
        let (mut later, mut new) = (None, Results::new());
        let mut open = missing(self.kept);
        if !open.is_empty() {
            let tools = self.tools.get()?;
            let folder = tools.0.parent().unwrap_or(&tools.0);
            let (_place, waited) = Place::wait(folder);
            if waited {
                open = missing(later.insert(kept_types::results(self.keeper)));
            }
            if !open.is_empty() {
                let asked = open.iter().map(|at| &scripts[*at]).collect::<Vec<_>>();
                let (told, read) = analyze(self.game, &asked, reading, tools)?;
                for (index, at) in open.into_iter().enumerate() {
                    let of_script = told.iter().filter(|told| told.script == index);
                    let said = of_script
                        .map(|told| (told.line, told.column, told.kind.clone(), told.text.clone()));
                    let said = read.contains(&index).then(|| said.collect());
                    new.extend(keys[at].clone().map(|key| (key, Kept::new(said))));
                }
            }
        }
        let mut told = Vec::new();
        let mut read = BTreeSet::new();
        for (script, key) in keys.iter().enumerate() {
            let Some(key) = key else {
                continue;
            };
            let kept = [Some(&new), later.as_ref(), Some(self.kept)];
            let kept = kept.into_iter().flatten().find_map(|kept| kept.get(key));
            let Some(said) = kept.and_then(|kept| kept.told.as_ref()) else {
                continue;
            };
            read.insert(script);
            told.extend(said.iter().map(|(line, column, kind, text)| Told {
                script,
                line: *line,
                column: *column,
                kind: kind.clone(),
                text: text.clone(),
                old: None,
            }));
        }
        let used = || keys.iter().flatten();
        let mut had = used().filter_map(|key| self.kept.get(key));
        if !new.is_empty() || had.any(Kept::is_stale) {
            // Where they cannot be kept the next check runs them again.
            let _ = kept_types::keep(self.keeper, new, used(), self.game.texts.len());
        }
        Ok((told, read))
    }
}

/// An old name a script uses.
pub(crate) struct Old {
    pub(crate) script: usize,
    line: usize,
    name: String,
    newer: Option<String>,
    /// What to write where, if that does the same.
    pub(crate) edit: Option<(Range<usize>, String)>,
    /// Why it is not only another name.
    why: String,
}

/// The names the game gives functions and members of its own, and the script
/// that does.
fn own_names(scripts: &[(String, String)]) -> HashMap<&str, &str> {
    static OWN: LazyLock<Regex> = LazyLock::new(|| {
        pattern(r"function\s+[\w.]+[.:](\w+)|[.{,;\s](\w+)\s*=\s*function\b|[\w\])]\.(\w+)\s*=[^=]")
    });
    let own = scripts.par_iter().flat_map_iter(|(file, text)| {
        let found = OWN.captures_iter(text);
        let named = found.filter_map(|found| found.iter().skip(1).flatten().next());
        named.map(|name| (name.as_str(), file.as_str()))
    });
    own.collect()
}

struct Lines(Vec<usize>);

impl Lines {
    fn of(text: &str) -> Self {
        let ends = text.match_indices('\n').map(|(at, _)| at + 1);
        Self(std::iter::once(0).chain(ends).collect())
    }

    fn at(&self, byte: usize) -> usize {
        self.0.partition_point(|&start| start <= byte)
    }
}

/// The old name an analysis tells of, if it tells of one, in the script `text`.
fn old_name(told: &Told, text: &str, lines: &Lines) -> Option<OldName> {
    static LINT: LazyLock<Regex> = LazyLock::new(|| {
        pattern(
            r"^(?:Member|Function) '(?:[^']*[.:])?(\w+)' is deprecated(?:.* '(?:(\w+)[:.])?(\w+)')?",
        )
    });
    static PROPERTY: LazyLock<Regex> = LazyLock::new(|| {
        pattern(
            r"^(?:Key|Property) '?(\w+)'? (?:not found in external|of) type '(\w+)'(?:.* '(\w+)')?",
        )
    });
    let end = lines.0.get(told.line - 1)? + told.column;
    let before = text.get(..end)?;
    let old = |name: &str, newer: String, is_same: bool| {
        Some(OldName {
            end,
            name: name.to_string(),
            newer,
            is_same: is_same && before.ends_with(name),
        })
    };
    let of_signal = |name: &str| {
        let mut known = OF_SIGNALS.into_iter();
        let (_, newer) = known.find(|(old, _)| *old == name)?;
        old(name, newer.to_string(), true)
    };
    if LEFT_OUT_TOLD.iter().all(|part| told.text.contains(part)) {
        return of_signal(before.rsplit(':').next()?.trim());
    }
    let parts = |found: Captures<'_>| {
        let part = |at: usize| found.get(at).map_or("", |part| part.as_str()).to_string();
        [part(1), part(2), part(3)]
    };
    if let Some(found) = LINT.captures(&told.text) {
        let [name, class, newer] = parts(found);
        if newer.is_empty() {
            return of_signal(&name).or_else(|| old(&name, newer, false));
        }
        let is_same = SAME.contains(&(&*class, &*name, &*newer));
        let newer = match is_same || class.is_empty() {
            true => newer,
            false => format!("{class}:{newer}"),
        };
        return old(&name, newer, is_same);
    }
    let [name, class, mut newer] = parts(PROPERTY.captures(&told.text)?);
    let database = rbx_reflection_database::get().ok()?;
    let known = |name: &str| crate::rbx::encode::rbx_property_descriptor(database, &class, name);
    let is_old = known(&name).filter(|known| {
        matches!(known.kind, PropertyKind::Alias { .. })
            || known.tags.contains(&PropertyTag::Deprecated)
    });
    if let Some(PropertyKind::Alias { alias_for }) = is_old.map(|old| &old.kind) {
        newer = alias_for.to_string();
    }
    let is_spelled = newer.eq_ignore_ascii_case(&name);
    if is_old.is_none() && !is_spelled {
        return None;
    }
    let kind =
        |known: &RbxPropertyDescriptor| format!("{:?} {:?}", known.data_type, known.scriptability);
    let mut values = SAME_OF_VALUES.into_iter();
    let is_same = match is_old {
        Some(old) => known(&newer).is_some_and(|new| kind(old) == kind(new)),
        None => values.any(|(of, names)| of == class && names.split(' ').any(|one| one == name)),
    };
    old(&name, newer, is_spelled && is_same)
}

/// One script, for what does the same as its old global functions.
struct Script<'a> {
    text: &'a str,
    names: &'a Names,
    constants: Constants<'a>,
    /// Whether `task` may be something of the game's own.
    has_own_task: OnceCell<bool>,
}

impl Script<'_> {
    fn has_own_task(&self) -> bool {
        *self.has_own_task.get_or_init(|| {
            let mut uses = self.names.uses.iter();
            self.names.redefines("task")
                || uses.any(|used| ["getfenv", "setfenv"].contains(&&*used.name))
        })
    }

    /// Whether a value is a function of this script that takes nothing, and so
    /// not the times only `spawn` and `delay` give either.
    fn takes_nothing(&self, value: &Range<usize>) -> bool {
        let names = self.names;
        let mut uses = names.uses.iter();
        let named = uses.find(|used| {
            used.start == value.start && used.name.len() == value.len() && !used.writes
        });
        let mut functions = names.functions.iter();
        let function = match named {
            None => functions.find(|function| function.bytes == *value),
            Some(named) => match named.definition {
                Some(definition) => functions.find(|function| {
                    names.definitions[definition].value.as_ref() == Some(&function.bytes)
                        && !names.is_set_again(definition)
                }),
                None => {
                    let sets = names.uses.iter().filter(|used| {
                        used.writes && used.definition.is_none() && used.name == named.name
                    });
                    let sets = sets.map(|used| used.start).collect::<Vec<_>>();
                    functions.find(|function| {
                        function.name.as_deref() == Some(&*named.name)
                            && matches!(sets[..], [set] if function.bytes.contains(&set))
                    })
                }
            },
        };
        function.is_some_and(|function| !function.takes)
    }

    /// What does the same as the old global function read at `used`, or why
    /// nothing does for certain.
    fn newer(&self, used: usize, newer: &str) -> Result<(Range<usize>, String), &'static str> {
        if self.has_own_task() {
            return Err("the script has a task of its own or changes what names mean");
        }
        let start = self.names.uses[used].start;
        let name = start..start + self.names.uses[used].name.len();
        let mut calls = self.names.calls.iter();
        let call = calls.find(|call| {
            let callee = self.text[call.callee.clone()].trim_end();
            call.root == Some(used) && callee.len() == name.len()
        });
        let Some(call) = call else {
            return Err("it is used as a value");
        };
        let given = &call.arguments[..];
        let time = |given: &Range<usize>| match self.constants.at(given) {
            Some(Constant::Number(time)) => Ok(time),
            _ => Err("its time may be too short or no number, which only the old one takes"),
        };
        if newer == "task.wait" {
            if call.open {
                return Err("its second value may be used, which task.wait does not give");
            }
            let time = given.first().map_or(Ok(0.0), time)?;
            return Ok(match time >= TWO_FRAMES {
                true => (name, newer.to_string()),
                false => (call.bytes.clone(), format!("{newer}({TWO_FRAMES})")),
            });
        }
        if !call.dropped {
            return Err("what it returns is used");
        }
        let opened = call.callee.end + 1;
        let (time, before, function) = match given {
            [function] if newer == "task.spawn" => (0.0, start..opened, function),
            [given, function] if newer == "task.delay" => {
                (time(given)?, start..given.end, function)
            }
            _ => return Err("it is given something else than it takes"),
        };
        if !self.takes_nothing(function) {
            return Err("its function may take the times only the old one gives");
        }
        let comma = if before.end == opened { ", " } else { "" };
        Ok(match time >= TWO_FRAMES {
            true => (name, newer.to_string()),
            false => (before, format!("task.delay({TWO_FRAMES}{comma}")),
        })
    }
}

/// The old names the script `index` uses, those of members by what is `told`
/// of it.
fn olds_of(index: usize, text: &str, told: &[&Told], own: &HashMap<&str, &str>) -> Vec<Old> {
    let olds = with_names(text, |names| {
        let lines = Lines::of(text);
        let mut typed = told
            .iter()
            .filter_map(|told| told.old.as_ref().map(|old| (old.end, old)))
            .collect::<BTreeMap<_, _>>();
        let mut olds = Vec::new();
        let mut add = |line: usize, name: &str, newer: Option<&str>, edit: Result<_, String>| {
            let (edit, why) = match edit {
                Ok(edit) => (Some(edit), String::new()),
                Err(why) => (None, why),
            };
            olds.push(Old {
                script: index,
                line,
                name: name.to_string(),
                newer: newer.map(str::to_string),
                edit,
                why,
            });
        };
        let script = Script {
            text,
            names: &names,
            constants: Constants::new(text, &names, false),
            has_own_task: OnceCell::new(),
        };
        let is_set = |name: &str| {
            let mut uses = names.uses.iter();
            uses.any(|used| used.writes && used.definition.is_none() && used.name == name)
        };
        for (at, used) in names.uses.iter().enumerate() {
            let known = GLOBALS.into_iter().find(|(old, _)| *old == used.name);
            let known = known.filter(|(old, _)| used.definition.is_none() && !is_set(old));
            let Some((old, newer)) = known else {
                continue;
            };
            typed.remove(&(used.start + old.len()));
            let edit = script.newer(at, newer).map_err(str::to_string);
            let written = edit
                .as_ref()
                .ok()
                .and_then(|(_, text)| text.split('(').next());
            let newer = written.unwrap_or(newer).to_string();
            add(used.line, old, Some(&newer), edit);
        }
        let database = rbx_reflection_database::get().ok();
        for call in &names.calls {
            let callee = text[call.callee.clone()].trim_end();
            if callee == "Instance.new" {
                let class = call.arguments.first();
                let Some(Constant::Text(class)) = class.and_then(|at| script.constants.at(at))
                else {
                    continue;
                };
                let known = database.and_then(|database| database.classes.get(&*class));
                if known.is_some_and(crate::rbx::decode::is_deprecated_class) {
                    let name = format!("Instance.new {class}");
                    add(call.lines.0, &name, None, Err(String::new()));
                }
                continue;
            }
            let Some((_, name)) = callee.rsplit_once(':') else {
                continue;
            };
            let name = name.trim_start();
            let end = call.callee.start + callee.len();
            let methods = SAME.into_iter().map(|(_, old, newer)| (old, newer));
            let newer = OF_SIGNALS.into_iter().chain(methods);
            let newer = newer.filter(|(old, _)| *old == name && !typed.contains_key(&end));
            if let Some((_, newer)) = { newer }.next() {
                let why = match own.get(name) {
                    Some(file) => format!("unless it is the game's own, as in {file}"),
                    None => "if it is Roblox's; its type is not known here".to_string(),
                };
                add(lines.at(end), name, Some(newer), Err(why));
            }
        }
        for old in typed.into_values() {
            let edit = match old.is_same {
                true => Ok((old.end - old.name.len()..old.end, old.newer.clone())),
                false => Err(String::new()),
            };
            let newer = Some(&*old.newer).filter(|newer| !newer.is_empty());
            add(lines.at(old.end), &old.name, newer, edit);
        }
        olds
    });
    olds.unwrap_or_default()
}

pub(crate) fn scripts_of(count: usize) -> String {
    let more = if count == 1 { "" } else { "s" };
    format!("{count} script{more}")
}

/// The two ends of a text too long to print: a type stands in the middle.
fn ends(text: &str) -> String {
    const END: usize = 150;
    let count = text.chars().count();
    if count <= 2 * END {
        return text.to_string();
    }
    let first = text.chars().take(END);
    let last = text.chars().skip(count - END);
    first.chain(" \u{2026} ".chars()).chain(last).collect()
}

/// `src/A.luau:3,9, src/B.luau:4, +12`.
fn places<'a>(places: impl Iterator<Item = (&'a str, usize)>) -> String {
    let mut listed = Vec::<(&str, Vec<String>)>::new();
    let mut left = 0;
    for (count, (file, line)) in places.enumerate() {
        match listed.last_mut() {
            _ if count >= LISTED_PLACES => left += 1,
            Some((last, lines)) if *last == file => lines.push(line.to_string()),
            _ => listed.push((file, vec![line.to_string()])),
        }
    }
    let listed = listed.iter();
    let mut text = listed
        .map(|(file, lines)| format!("{file}:{}", lines.join(",")))
        .collect::<Vec<_>>();
    if left > 0 {
        text.push(format!("+{left}"));
    }
    text.join(", ")
}

/// A line for each old name: how often those are used that only got another
/// name, and where the others are.
pub(crate) fn told_olds<'a>(
    olds: impl Iterator<Item = &'a Old>,
    scripts: &[Checked],
) -> Vec<String> {
    let mut by_name = BTreeMap::<_, Vec<&Old>>::new();
    for old in olds {
        let key = (old.edit.is_none(), &old.name, &old.newer, &*old.why);
        by_name.entry(key).or_default().push(old);
    }
    let rows = by_name
        .into_iter()
        .map(|((by_hand, name, newer, why), olds)| {
            let newer = newer.as_ref().map(|newer| format!(" -> {newer}"));
            let newer = newer.unwrap_or_default();
            if !by_hand {
                let used_in = olds.iter().map(|old| old.script).collect::<BTreeSet<_>>();
                let used_in = scripts_of(used_in.len());
                return format!("{name}{newer}: {} in {used_in}", olds.len());
            }
            let found = olds.iter();
            let found = places(found.map(|old| (&*scripts[old.script].name, old.line)));
            match why {
                "" => format!("{name}{newer}: {found}"),
                why => format!("{name}{newer} ({why}): {found}"),
            }
        });
    rows.collect()
}

/// `text` with the old names that have an edit written anew, and where the new
/// ones are.
pub(crate) fn modern<'a>(
    text: &str,
    olds: impl Iterator<Item = &'a Old>,
) -> (String, Vec<Range<usize>>) {
    let mut edits = olds.filter_map(|old| old.edit.as_ref()).collect::<Vec<_>>();
    edits.sort_by_key(|(bytes, _)| bytes.start);
    let (mut written, mut spans, mut at) = (String::with_capacity(text.len()), Vec::new(), 0);
    for (bytes, newer) in edits {
        written.push_str(&text[at..bytes.start]);
        spans.push(written.len()..written.len() + newer.len());
        written.push_str(newer);
        at = bytes.end;
    }
    written.push_str(&text[at..]);
    (written, spans)
}

/// What the analyzer finds in `files`, which are scripts of one project: with
/// `strict` as if each began with `--!strict`, or as its own mode has it.
pub(crate) struct Analysis {
    pub(crate) scripts: Vec<Checked>,
    told: Vec<Told>,
    pub(crate) olds: Vec<Old>,
    /// The scripts nothing is known of: the analyzer did not check them.
    pub(crate) unchecked: BTreeSet<usize>,
    /// What kept checks use that the modules no longer have.
    checks: Vec<String>,
}

/// Something told of a script: the script, what is told, and the line of the
/// script it is told of.
type Known = (String, String, String);

/// What the analyzer tells of a project's last commit.
#[derive(Deserialize, Serialize)]
pub(crate) struct LastCommit {
    commit: String,
    /// The analyzer and the mode it read the scripts in.
    checked_by: String,
    told: Vec<Known>,
}

impl LastCommit {
    /// `None` where the commit does not tell: without Git, or where it holds
    /// no such project. It is read once and kept for the next check.
    pub(crate) fn of(loaded: &config::LoadedProject, strict: bool) -> Option<Self> {
        let commit = commit_id(&loaded.root, "HEAD").ok()?;
        let pins = include_str!("../../type-checker.json");
        let checked_by = format!("{} {strict} {pins}", env!("CARGO_PKG_VERSION"));
        let kept = loaded.root.join(".renium").join("type-check.json");
        let known = fs::read(&kept).ok();
        let known = known.and_then(|known| serde_json::from_slice::<Self>(&known).ok());
        if let Some(known) = known
            && (&known.commit, &known.checked_by) == (&commit, &checked_by)
        {
            return Some(known);
        }
        static COPIES: AtomicUsize = AtomicUsize::new(0);
        let copy = COPIES.fetch_add(1, Ordering::Relaxed);
        let copy = format!("renium-commit-{}-{copy}", std::process::id());
        let folder = std::env::temp_dir().join(copy);
        let read = (|| -> Result<_> {
            Repository::of(&loaded.root)?.checkout(&commit, &folder)?;
            let project = folder.join(loaded.path.file_name().context("no project file")?);
            let files = crate::cli::syntax::project_luau_files(Some(&project), &folder)?;
            let then = config::load_project(Some(&project), None)?;
            Ok(Analysis::kept_by(&loaded.root, &then, &files, strict)?.known())
        })();
        discard_directory(&folder);
        let last = Self {
            commit,
            checked_by,
            told: read.ok()?,
        };
        // The next check reads the commit again where this cannot be kept.
        let _ = serde_json::to_vec(&last).map(|last| fs::write(&kept, last));
        Some(last)
    }
}

/// What is told without the types in it, which the type checker prints another
/// way in every run: up to the first sentence, or to a long type.
fn settled(text: &str) -> &str {
    const LONG: usize = 60;
    static TYPE: LazyLock<Regex> = LazyLock::new(|| pattern(r"'([^']*)'|[.:] "));
    let mut ends = TYPE.captures_iter(text).filter_map(|found| {
        let is_type = found.get(1).is_none_or(|named| named.len() >= LONG);
        is_type.then(|| found.get(0).map(|found| found.start()))?
    });
    &text[..ends.next().unwrap_or(text.len())]
}

/// Those of `now` that `then` does not have. Each one there stands for one: in
/// the same script and line, else in the same script, else in the same line of
/// another script, where the code came from, else in the same line, where only
/// a type prints otherwise.
fn new_since(now: &[Known], then: &[Known]) -> Vec<usize> {
    let ways: [fn(&Known) -> [&str; 3]; 4] = [
        |(script, text, line)| [script, text, line],
        |(script, text, _)| [script, text, ""],
        |(_, text, line)| ["", text, line],
        |(script, text, line)| [script, settled(text), line],
    ];
    let mut new = (0..now.len()).collect::<Vec<_>>();
    let mut left = then.iter().collect::<Vec<_>>();
    for way in ways {
        let mut free = HashMap::<_, usize>::new();
        for known in &left {
            *free.entry(way(known)).or_default() += 1;
        }
        let mut taken = HashMap::<_, usize>::new();
        new.retain(|at| {
            let key = way(&now[*at]);
            let Some(free) = free.get_mut(&key).filter(|free| **free > 0) else {
                return true;
            };
            *free -= 1;
            *taken.entry(key).or_default() += 1;
            false
        });
        left.retain(|known| {
            let taken = taken.get_mut(&way(known)).filter(|taken| **taken > 0);
            taken.map(|taken| *taken -= 1).is_none()
        });
    }
    new
}

fn is_error(kind: &str) -> bool {
    kind.ends_with("Error")
}

fn is_warning(kind: &str) -> bool {
    !is_error(kind) && kind != "DeprecatedApi" && !STYLE.contains(&kind)
}

/// Adds the Luau of the kept checks that name one of the scripts. Those of it
/// that were asked for stay where they are.
fn add_checks(root: &Path, source: &Path, scripts: &mut Vec<Checked>) {
    let chunks = crate::app::mcp::checks::chunks(root).into_iter();
    let chunks = chunks.filter(|chunk| !chunk.file.starts_with(source));
    let names = scripts.iter().filter_map(|script| {
        let name = script.file.file_name()?.to_str()?.split('.').next()?;
        let folder = || script.file.parent()?.file_name()?.to_str();
        if name == "init" { folder() } else { Some(name) }
    });
    let names = names.map(str::to_owned).collect::<HashSet<_>>();
    for (number, Chunk { file, text }) in chunks.enumerate() {
        let is_same = |script: &&mut Checked| path_key(&script.file) == path_key(&file);
        if let Some(asked) = scripts.iter_mut().find(is_same) {
            asked.of_check = true;
        } else if text
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|word| names.contains(word))
        {
            scripts.push(Checked {
                name: told_file(root, &file),
                file: file.join(number.to_string()),
                of_check: true,
                text,
            });
        }
    }
}

/// The kind of an error that is told of a script only as if it was strict.
const OF_STRICT: &str = "StrictError";

/// Whether it is told of a use of what a module does not have, or of a call
/// with fewer or more than a function takes.
fn breaks(told: &Told) -> bool {
    let is_gone = told.text.starts_with("Key '") && !told.text.contains("external type");
    is_gone || told.text.starts_with("Argument count mismatch")
}

/// Of what is told of the Luau of kept checks the places that use what a
/// module does not have, or otherwise than it takes it.
fn broken_by(told: &[Told], scripts: &[Checked]) -> Vec<String> {
    let told = told.iter().filter(|told| scripts[told.script].of_check);
    let broken = told.filter(|told| breaks(told));
    let broken = broken.map(|told| {
        let Checked { name, .. } = &scripts[told.script];
        format!("{name}:{}: {}", told.line, ends(&told.text))
    });
    broken.collect()
}

/// Adds to what is told of the scripts the old names it tells of.
fn note_olds(told: &mut [Told], scripts: &[Checked]) {
    let of_scripts = told.par_chunk_by_mut(|one, other| one.script == other.script);
    of_scripts.for_each(|told| {
        let text = &scripts[told[0].script].text;
        let lines = Lines::of(text);
        for told in told {
            told.old = old_name(told, text, &lines);
        }
    });
}

/// The reading in which the type checker knows the most types, and so tells
/// the most old names: by the new solver, with each script strict.
const MOST: Reading = Reading {
    strict: true,
    old_solver: false,
};

impl Analysis {
    pub(crate) fn of(
        loaded: &config::LoadedProject,
        files: &[PathBuf],
        strict: bool,
    ) -> Result<Self> {
        Self::kept_by(&loaded.root, loaded, files, strict)
    }

    /// `of` a project whose results the one at `keeper` keeps.
    fn kept_by(
        keeper: &Path,
        loaded: &config::LoadedProject,
        files: &[PathBuf],
        strict: bool,
    ) -> Result<Self> {
        let failed = |failure: super::Failure| anyhow::anyhow!(failure.0.m);
        let root = loaded.root.as_path();
        let source = root.join(&loaded.project.source_root);
        let mapping = ScriptMapping::new(root, &source);
        let read = |file: &PathBuf| {
            let text = read_script(file, "ck").map_err(failed)?;
            Ok(Checked {
                file: file.clone(),
                name: relative(root, file),
                of_check: false,
                text,
            })
        };
        let mut scripts = files.par_iter().map(read).collect::<Result<Vec<_>>>()?;
        let asked_for = scripts.len();
        add_checks(root, &source, &mut scripts);
        let game = Game::of(&mapping)?;
        let (keys, kept) = rayon::join(|| game.keys(), || kept_types::results(keeper));
        let checker = Checker {
            game: &game,
            keys: &keys,
            keeper,
            kept: &kept,
            tools: &Tools::default(),
        };
        let asked = Reading {
            strict,
            old_solver: has_old_solver(&source)?,
        };
        let (of_types, as_asked) = rayon::join(
            || checker.told(&scripts, MOST),
            || {
                let differs = !strict || asked.old_solver;
                differs.then(|| checker.told(&scripts[..asked_for], asked))
            },
        );
        let (mut of_types, read) = of_types?;
        let checks = broken_by(&of_types, &scripts);
        of_types.retain(|told| told.script < asked_for);
        note_olds(&mut of_types, &scripts);
        let own = own_names(&game.texts);
        let olds = scripts[..asked_for].par_iter().enumerate();
        let olds = olds.flat_map_iter(|(at, script)| {
            let of_script = of_types.iter().filter(|told| told.script == at);
            olds_of(at, &script.text, &of_script.collect::<Vec<_>>(), &own)
        });
        let olds = olds.collect();
        let (told, read) = match as_asked.transpose()? {
            Some((mut told, read)) => {
                note_olds(&mut told, &scripts);
                (told, read)
            }
            None => (of_types, read),
        };
        let unchecked = (0..asked_for).filter(|script| !read.contains(script));
        scripts.truncate(asked_for);
        Ok(Self {
            unchecked: unchecked.collect(),
            scripts,
            told,
            olds,
            checks,
        })
    }

    fn of_kind(&self, fits: impl Fn(&str) -> bool) -> Vec<&Told> {
        let told = self.told.iter().filter(|told| told.old.is_none());
        told.filter(|told| fits(&told.kind)).collect()
    }

    /// The scripts, by their place in `scripts`, that have a type error.
    pub(crate) fn mistyped(&self) -> BTreeSet<usize> {
        let errors = self.of_kind(is_error);
        errors.iter().map(|told| told.script).collect()
    }

    fn known_as(&self, told: &Told) -> Known {
        let script = &self.scripts[told.script];
        let line = script.text.lines().nth(told.line.saturating_sub(1));
        let line = line.unwrap_or_default().trim();
        (script.name.clone(), told.text.clone(), line.to_string())
    }

    fn known(&self) -> Vec<Known> {
        let told = self.of_kind(|kind| is_error(kind) || is_warning(kind));
        told.into_iter().map(|told| self.known_as(told)).collect()
    }

    /// Whether so much is told that nobody sees what is new in it.
    pub(crate) fn is_long(&self) -> bool {
        self.of_kind(|kind| is_error(kind) || is_warning(kind))
            .len()
            > LISTED_AS_THEY_ARE
    }

    /// The rows for `told`: what is said with the script and its lines, or
    /// where there are too many how often it is said and the scripts with the
    /// most.
    fn rows(&self, told: &[&Told]) -> Value {
        let mut rows = Vec::<(usize, String, Vec<String>)>::new();
        for told in told {
            let text = ends(&told.text);
            let line = told.line.to_string();
            match rows
                .iter_mut()
                .rev()
                .take_while(|row| row.0 == told.script)
                .find(|row| row.1 == text)
            {
                Some((.., lines)) => lines.push(line),
                None => rows.push((told.script, text, vec![line])),
            }
        }
        if rows.len() <= LISTED[usize::from(self.scripts.len() == 1)] {
            let rows = rows.into_iter().map(|(script, text, mut lines)| {
                lines.dedup();
                format!("{}:{}: {text}", self.scripts[script].name, lines.join(","))
            });
            return json!(rows.collect::<Vec<_>>());
        }
        static VARIES: LazyLock<Regex> = LazyLock::new(|| pattern(r"\d+"));
        let most = |counted: HashMap<String, usize>, shown: usize| {
            let mut counted = Vec::from_iter(counted);
            counted.sort_by(|one, other| other.1.cmp(&one.1).then(one.0.cmp(&other.0)));
            let left = counted.len().saturating_sub(shown);
            let rows = counted.into_iter().take(shown);
            let rows = rows.map(|(what, count)| format!("{count} {what}"));
            let more = (left > 0).then(|| format!("+{left} more"));
            rows.chain(more).collect::<Vec<_>>()
        };
        let (mut said, mut of_script) = (HashMap::new(), HashMap::new());
        for told in told {
            let text = told.text.chars().take(140).collect::<String>();
            let text = VARIES.replace_all(&text, "N").into_owned();
            *said.entry(text).or_insert(0) += 1;
            let name = self.scripts[told.script].name.clone();
            *of_script.entry(name).or_insert(0) += 1;
        }
        let scripts = of_script.len();
        json!({
            "count": told.len(),
            "scripts": scripts,
            "mostSaid": most(said, 12),
            "most": most(of_script, 20),
        })
    }

    /// Adds what was found to the answer of `rbx ck` for the scripts `asked`,
    /// or for those git named: of the errors and warnings only what the `last`
    /// commit does not have.
    pub(crate) fn tell(
        &self,
        result: &mut Value,
        asked: Option<Vec<String>>,
        last: Option<&LastCommit>,
    ) {
        let last = last.map(|last| {
            let who = format!("the last commit ({})", &last.commit[..9]);
            (&*last.told, who)
        });
        self.tell_since(result, asked, last);
    }

    /// Of the errors and warnings only what is not among those of `last`, which
    /// whoever it names has too.
    fn tell_since(
        &self,
        result: &mut Value,
        asked: Option<Vec<String>>,
        last: Option<(&[Known], String)>,
    ) {
        let mut in_last = Vec::new();
        let mut new_of = |kind: &str, fits: fn(&str) -> bool| {
            let told = self.of_kind(fits);
            let Some((last, _)) = &last else {
                return told;
            };
            let now = told.iter().map(|told| self.known_as(told));
            let new = new_since(&now.collect::<Vec<_>>(), last);
            let known = told.len() - new.len();
            if known > 0 {
                let more = if known == 1 { "" } else { "s" };
                in_last.push(format!("{known} {kind}{more}"));
            }
            new.into_iter().map(|at| told[at]).collect()
        };
        let errors = new_of("type error", is_error);
        let warnings = new_of("warning", is_warning);
        if let Some((_, who)) = last.filter(|_| !in_last.is_empty()) {
            let known = in_last.join(" and ");
            result["asBefore"] = json!(format!("{known} {who} has too; --all lists them"));
        }
        if !errors.is_empty() {
            result["ok"] = json!(false);
            result["typeErrors"] = self.rows(&errors);
            if result["typeErrors"].is_object() {
                result["withoutTypeErrors"] = json!(self.scripts.len() - self.mistyped().len());
            }
        }
        if !warnings.is_empty() {
            result["warnings"] = self.rows(&warnings);
        }
        let known = result["brokenChecks"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let is_known = |row: &&String| {
            let place = |row: &str| row.splitn(3, ':').take(2).collect::<Vec<_>>().join(":");
            let mut known = known.iter().filter_map(Value::as_str);
            known.any(|known| place(known) == place(row))
        };
        let checks = self.checks.iter().filter(|row| !is_known(row));
        let checks = checks.cloned().collect::<Vec<_>>();
        if !checks.is_empty() {
            note_astray(result, vec![("brokenChecks", checks)]);
        }
        if !self.olds.is_empty() {
            result["oldApi"] = json!(told_olds(self.olds.iter(), &self.scripts));
        }
        if !self.unchecked.is_empty() {
            let named = self.unchecked.iter().map(|&at| &*self.scripts[at].name);
            result["notChecked"] = json!({
                "why": "not in the game, --!nocheck, or the type checker failed at them",
                "scripts": named.collect::<Vec<_>>(),
            });
        }
        let edited = |old: &&Old| old.edit.is_some();
        let mut edits = self.olds.iter().filter(edited).collect::<Vec<_>>();
        let asked = asked.unwrap_or_else(|| {
            let of = edits.iter().map(|old| old.script).collect::<BTreeSet<_>>();
            let of = of.into_iter().take(LISTED_PLACES).collect::<Vec<_>>();
            edits.retain(|old| of.contains(&old.script));
            of.into_iter()
                .map(|at| self.scripts[at].name.clone())
                .collect()
        });
        if !edits.is_empty() {
            let asked = asked.iter().map(|name| quoted(name)).collect::<Vec<_>>();
            result["next"] = json!(format!(
                "`rbx se {} --modernize` writes the {} that do the same",
                asked.join(" "),
                edits.len()
            ));
        }
    }
}

/// What is wrong with Luau that commands run in the game, by the key an answer
/// lists it under, once `changed` is laid over the project; with `types` also
/// what it uses otherwise than the modules have it.
pub(crate) fn check_chunks(
    loaded: &config::LoadedProject,
    changed: &[Changed],
    chunks: &[chunk_names::Chunk],
    types: bool,
) -> Result<Vec<(&'static str, Vec<String>)>> {
    let root = loaded.root.as_path();
    let source = root.join(&loaded.project.source_root);
    let mapping = ScriptMapping::new(root, &source);
    let game = Game::of(&mapping)?.with(changed);
    let texts = changed.iter().filter_map(|script| script.now.as_deref());
    let texts = texts.collect::<Vec<_>>();
    let (mut told, whole) = chunk_names::astray(&mapping, &game.map, &texts, chunks);
    if types {
        let scripts = whole
            .into_iter()
            .enumerate()
            .map(|(number, chunk)| Checked {
                name: chunk.file.display().to_string(),
                file: root.join(format!("chunk/{number}")),
                of_check: true,
                text: chunk.text,
            });
        let scripts = scripts.collect::<Vec<_>>();
        let checker = Checker {
            game: &game,
            keys: &game.keys(),
            keeper: root,
            kept: &kept_types::results(root),
            tools: &Tools::default(),
        };
        let (found, read) = checker.told(&scripts, MOST)?;
        anyhow::ensure!(
            read.len() == scripts.len(),
            "The type checker failed at this Luau"
        );
        let broken = broken_by(&found, &scripts);
        if !broken.is_empty() {
            told.push(("typeErrors", broken));
        }
    }
    Ok(told)
}

/// What scripts laid over a project change in what is told of it.
pub(crate) struct Comparison {
    astray: Vec<(&'static str, Vec<String>)>,
    /// What the type checker tells before and with them.
    types: Option<[Analysis; 2]>,
    changed: usize,
    /// How many others reach something that changed.
    others: usize,
}

impl Comparison {
    /// With `strict` types are compared too, as each script has them or as if
    /// all were strict.
    pub(crate) fn of(
        loaded: &config::LoadedProject,
        changed: &[Changed],
        strict: Option<bool>,
    ) -> Result<Self> {
        let root = loaded.root.as_path();
        let source = root.join(&loaded.project.source_root);
        let mapping = ScriptMapping::new(root, &source);
        let before = Game::of(&mapping)?;
        let now = before.with(changed);
        let (was, is) = rayon::join(|| before.keys(), || now.keys());
        let files = before.texts.iter().chain(&now.texts).map(|(file, _)| file);
        let files = files.filter(|file| has_script_extension(Path::new(file)));
        let files = files.collect::<BTreeSet<_>>().into_par_iter();
        let files = files.filter(|file| was.of_script(file) != is.of_script(file));
        let files = files.collect::<HashSet<_>>();
        let scripts_of = |game: &Game| {
            let texts = game.texts.iter().filter(|(file, _)| files.contains(file));
            let scripts = texts.map(|(file, text)| Checked {
                file: root.join(file),
                of_check: false,
                name: file.clone(),
                text: text.clone(),
            });
            let mut scripts = scripts.collect::<Vec<_>>();
            scripts.sort_by(|one, other| one.name.cmp(&other.name));
            scripts
        };
        let scripts = [scripts_of(&before), scripts_of(&now)];
        let texts = scripts[0]
            .iter()
            .map(|script| (&script.name, &*script.text));
        let texts = texts.collect::<HashMap<_, _>>();
        let written = scripts[1].iter().map(|script| Written {
            file: &script.file,
            before: texts.get(&script.name).copied(),
            now: &script.text,
            globals: None,
        });
        let written = written.collect::<Vec<_>>();
        let astray = astray_in(loaded, &written, Some([&before.map, &now.map]));
        let types = |strict: bool| -> Result<_> {
            let chunks = crate::app::mcp::checks::chunks(root).into_iter();
            let chunks = chunks.filter(|chunk| {
                !chunk.file.starts_with(&source)
                    && was.of_chunk(&chunk.text) != is.of_chunk(&chunk.text)
            });
            let chunks = chunks
                .enumerate()
                .map(|(number, Chunk { file, text })| Checked {
                    name: told_file(root, &file),
                    file: file.join(number.to_string()),
                    of_check: true,
                    text,
                });
            let chunks = chunks.collect::<Vec<_>>();
            let asked = Reading {
                strict,
                old_solver: has_old_solver(&source)?,
            };
            let (kept, tools) = (kept_types::results(root), Tools::default());
            let side = |game, keys, scripts: Vec<Checked>| -> Result<_> {
                let checker = Checker {
                    game,
                    keys,
                    keeper: root,
                    kept: &kept,
                    tools: &tools,
                };
                let count = scripts.len();
                let mut all = scripts;
                all.extend(chunks.iter().map(Checked::clone));
                let (asked, most) = rayon::join(
                    || checker.told(&all[..count], asked),
                    || checker.told(&all, MOST),
                );
                let ((mut told, read), (most, _)) = (asked?, most?);
                let checks = broken_by(&most, &all);
                // Also a script that is not strict breaks at these.
                let places = told
                    .iter()
                    .map(|told| (told.script, told.line, told.column));
                let places = places.collect::<HashSet<_>>();
                let most = most.into_iter().filter(|told| {
                    told.script < count
                        && breaks(told)
                        && !places.contains(&(told.script, told.line, told.column))
                });
                told.extend(most.map(|told| Told {
                    kind: OF_STRICT.into(),
                    ..told
                }));
                told.sort_by_key(|told| (told.script, told.line));
                all.truncate(count);
                let scripts = all;
                note_olds(&mut told, &scripts);
                Ok(Analysis {
                    unchecked: (0..scripts.len()).filter(|at| !read.contains(at)).collect(),
                    checks,
                    olds: Vec::new(),
                    scripts,
                    told,
                })
            };
            let [of_before, of_now] = scripts;
            let (then, now) = rayon::join(
                || side(&before, &was, of_before),
                || side(&now, &is, of_now),
            );
            Ok([then?, now?])
        };
        let types = strict.map(types).transpose()?;
        let changed = changed.iter().map(|script| &script.file);
        let changed = changed.collect::<HashSet<_>>();
        let others = files.iter().filter(|file| !changed.contains(*file)).count();
        Ok(Self {
            astray,
            types: types.map(|sides| sides_told(sides, &changed)),
            changed: changed.len(),
            others,
        })
    }

    /// Adds to an answer what the scripts change, and with `all` also what the
    /// project tells of them without them.
    pub(crate) fn tell(self, result: &mut Value, all: bool) {
        note_astray(result, self.astray);
        let Some([before, now]) = self.types else {
            return;
        };
        let (known, of_now) = (before.known(), now.known());
        let last = (!all).then(|| (&*known, "the project".to_string()));
        now.tell_since(result, None, last);
        let of_errors = |analysis: &Analysis| {
            let told = analysis.of_kind(is_error);
            let told = told.into_iter().map(|told| analysis.known_as(told));
            told.collect::<Vec<_>>()
        };
        let errors = [&before, &now].map(of_errors);
        let new = new_since(&errors[1], &known).len();
        let scripts = scripts_of(self.changed);
        let others = match self.others {
            0 => String::new(),
            1 => " and 1 other that may use them".to_string(),
            others => format!(" and {others} others that may use them"),
        };
        result["types"] = json!(match new {
            0 => format!("no new type error in {scripts}{others}"),
            1 => format!("1 new type error in {scripts}{others}"),
            new => format!("{new} new type errors in {scripts}{others}"),
        });
        let gone = new_since(&errors[0], &of_now);
        if !gone.is_empty() {
            let told = before.of_kind(is_error);
            let gone = gone.into_iter().map(|at| told[at]).collect::<Vec<_>>();
            result["gone"] = before.rows(&gone);
        }
    }
}

/// Leaves of what is told with changed scripts what the kept checks did not
/// have before, and of the scripts not read those that changed or were read.
/// What only strict scripts are told of counts where it is new or gone.
fn sides_told([mut before, mut now]: [Analysis; 2], changed: &HashSet<&String>) -> [Analysis; 2] {
    let (then, of_now) = (before.known(), now.known());
    let differ = [new_since(&then, &of_now), new_since(&of_now, &then)];
    for (analysis, differ) in [&mut before, &mut now].into_iter().zip(differ) {
        let told =
            |told: &Told| told.old.is_none() && (is_error(&told.kind) || is_warning(&told.kind));
        let mut at = 0;
        analysis.told.retain(|one| {
            let number = at;
            at += usize::from(told(one));
            one.kind != OF_STRICT || differ.contains(&number)
        });
    }
    now.checks.retain(|check| !before.checks.contains(check));
    let not_read = |analysis: &Analysis| {
        let names = analysis.unchecked.iter();
        let names = names.map(|at| analysis.scripts[*at].name.clone());
        names.collect::<HashSet<_>>()
    };
    let not_before = not_read(&before);
    now.unchecked.retain(|at| {
        let name = &now.scripts[*at].name;
        changed.contains(name) || !not_before.contains(name)
    });
    [before, now]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn script(text: &str) -> Checked {
        Checked {
            file: "A.luau".into(),
            of_check: false,
            name: "A".into(),
            text: text.into(),
        }
    }

    #[test]
    fn an_old_name_gives_way_to_what_does_the_same() {
        let read = |source: &str, (until, text): &(&str, &str)| {
            let end = source.find(until).unwrap() + until.len();
            let line = source[..end].rfind('\n').map_or(0, |at| at + 1);
            let mut told = Told {
                script: 0,
                line: source[..end].matches('\n').count() + 1,
                column: end - line,
                kind: String::new(),
                text: text.to_string(),
                old: None,
            };
            told.old = old_name(&told, source, &Lines::of(source));
            told
        };
        let of_time = "its time may be too short or no number, which only the old one takes";
        let of_times = "its function may take the times only the old one gives";
        let of_second = "its second value may be used, which task.wait does not give";
        let of_type = "if it is Roblox's; its type is not known here";
        for (source, lints, now, left) in [
            (
                "wait() wait(0.5) wait(1e-3) local T = 2 while wait(T) do local a = wait() end",
                vec![],
                "task.wait(0.029) task.wait(0.5) task.wait(0.029) local T = 2 while task.wait(T) do local a = task.wait(0.029) end",
                String::new(),
            ),
            (
                "local T = 2 T = nil wait(T) wait(\"1\") wait(Config.Time)",
                vec![],
                "local T = 2 T = nil wait(T) wait(\"1\") wait(Config.Time)",
                format!("wait -> task.wait ({of_time}): A:1,1,1"),
            ),
            (
                "local a, b = wait(1)\nprint(select(2, wait()))\nlocal t = { wait() }\nreturn wait()",
                vec![],
                "local a, b = wait(1)\nprint(select(2, wait()))\nlocal t = { wait() }\nreturn wait()",
                format!("wait -> task.wait ({of_second}): A:1,2,3,4"),
            ),
            (
                "local s, w = spawn, wait s(f) w()\nlocal x = spawn(function() end) wait \"1\"",
                vec![],
                "local s, w = spawn, wait s(f) w()\nlocal x = spawn(function() end) wait \"1\"",
                format!(
                    "spawn -> task.spawn (it is used as a value): A:1\nspawn -> task.spawn (what it returns is used): A:2\nwait -> task.wait (it is used as a value): A:1\nwait -> task.wait ({of_time}): A:2"
                ),
            ),
            (
                "local function f() end spawn(f) spawn( -- g\nfunction() wait() end) delay(1, f) delay(0, f)\nlocal function h(delay) delay(1, f) end",
                vec![],
                "local function f() end task.delay(0.029, f) task.delay(0.029,  -- g\nfunction() task.wait(0.029) end) task.delay(1, f) task.delay(0.029, f)\nlocal function h(delay) delay(1, f) end",
                String::new(),
            ),
            (
                "function g() end spawn(g) local function f(t) end spawn(f)\nspawn(M.run) delay(1, function(...) end)",
                vec![],
                "function g() end task.delay(0.029, g) local function f(t) end spawn(f)\nspawn(M.run) delay(1, function(...) end)",
                format!("delay -> task.delay ({of_times}): A:2\nspawn -> task.spawn ({of_times}): A:1,2"),
            ),
            (
                "local task = {} wait()",
                vec![],
                "local task = {} wait()",
                "wait -> task.wait (the script has a task of its own or changes what names mean): A:1".to_string(),
            ),
            (
                "local function wait() end wait() x.wait() -- wait()\nlocal s = \"wait()\"",
                vec![],
                "local function wait() end wait() x.wait() -- wait()\nlocal s = \"wait()\"",
                String::new(),
            ),
            (
                "a:connect(f)\nb:connect(f) c:fire()",
                vec![(
                    "b:connect",
                    "Argument count mismatch. Function 'b.connect' expects 9 arguments, but only 2 are specified",
                )],
                "a:connect(f)\nb:Connect(f) c:fire()",
                format!("connect -> Connect ({of_type}): A:1\nfire -> Fire (unless it is the game's own, as in Signal): A:2"),
            ),
            (
                "c:children() p:CreateCollisionGroup(\"A\")",
                vec![
                    (
                        "c:children",
                        "Member 'Instance.children' is deprecated, use 'Instance:GetChildren' instead",
                    ),
                    (
                        "p:CreateCollisionGroup",
                        "Member 'PhysicsService.CreateCollisionGroup' is deprecated, use 'PhysicsService:RegisterCollisionGroup' instead",
                    ),
                ],
                "c:GetChildren() p:CreateCollisionGroup(\"A\")",
                "CreateCollisionGroup -> PhysicsService:RegisterCollisionGroup: A:1".to_string(),
            ),
            (
                "v.maxForce = p.userId print(b.Velocity, b.Foo)",
                vec![
                    (
                        "v.maxForce",
                        "Property maxForce of type 'BodyVelocity' is read-only",
                    ),
                    (
                        "p.userId",
                        "Key 'userId' not found in external type 'Player'.  Did you mean 'UserId'?",
                    ),
                    (
                        "b.Velocity",
                        "Key 'Velocity' not found in external type 'Part'",
                    ),
                    ("b.Foo", "Key 'Foo' not found in external type 'Part'"),
                ],
                "v.MaxForce = p.UserId print(b.Velocity, b.Foo)",
                "Velocity: A:1".to_string(),
            ),
            (
                "print(v.unit, v:dot(v))",
                vec![
                    (
                        "v.unit",
                        "Key 'unit' not found in external type 'Vector3'.  Did you mean 'Unit'?",
                    ),
                    (
                        "v:dot",
                        "Key 'dot' not found in external type 'Vector3'.  Did you mean 'Dot'?",
                    ),
                ],
                "print(v.Unit, v:dot(v))",
                "dot -> Dot: A:1".to_string(),
            ),
            (
                "h:LoadAnimation(a)\nInstance.new(\"BodyVelocity\") -- Instance.new(\"BodyVelocity\")",
                vec![(
                    "h:LoadAnimation",
                    "Member 'LoadAnimation' is deprecated, use 'Animator:LoadAnimation' instead",
                )],
                "h:LoadAnimation(a)\nInstance.new(\"BodyVelocity\") -- Instance.new(\"BodyVelocity\")",
                "Instance.new BodyVelocity: A:2\nLoadAnimation -> Animator:LoadAnimation: A:1".to_string(),
            ),
        ] {
            let own = HashMap::from([("fire", "Signal")]);
            let told = lints.iter().map(|lint| read(source, lint));
            let told = told.collect::<Vec<_>>();
            let olds = olds_of(0, source, &told.iter().collect::<Vec<_>>(), &own);
            assert_eq!(modern(source, olds.iter()).0, now);
            let by_hand = olds.iter().filter(|old| old.edit.is_none());
            let by_hand = told_olds(by_hand, &[script(source)]);
            assert_eq!(by_hand.join("\n"), left, "{source}");
        }
    }

    #[test]
    fn only_what_stands_before_the_first_token_says_how_a_script_is_checked() {
        for (source, strict) in [
            (
                "\u{feff}-- Shop\r\n--!nocheck \r\n--!strict\r\nreturn 1",
                "   -- Shop\r\n--!strict \r\n--!strict\r\nMARKreturn 1",
            ),
            (
                "--[==[\n--!nocheck\n]]\n]==] local s = [[\n--!nocheck\n]]",
                "--[==[\n--!nocheck\n]]\n]==] MARKlocal s = [[\n--!nocheck\n]]",
            ),
            ("--!strictly\n--!native", "--!strictly\n--!native\nMARK"),
        ] {
            assert_eq!(copy_of(source, true).replace(MARK, "MARK"), strict);
        }
    }

    #[test]
    fn instances_of_one_name_have_paths_of_their_own() {
        let script =
            |file: &str| json!({ "name": "A", "className": "Script", "filePaths": [file] });
        let map = json!({ "name": "game", "className": "DataModel", "children": [script("a"), script("b")] });
        let mut map = serde_json::from_value::<SourcemapNode>(map).unwrap();
        let copies = ["b", "c"].map(|file| path_key(&Path::new("/game").join(file)));
        let mut copies = HashMap::from(copies.map(|file| (file, "/copy".into())));
        place_files(&mut map, Path::new("/game"), &mut copies);
        assert_eq!(copies.len(), 1, "c is in no instance");
        let told = map
            .children
            .iter()
            .map(|node| (&*node.name, &*node.file_paths[0]));
        let told = told.collect::<Vec<_>>();
        assert_eq!(told, [("A", "/game/a"), ("A[2]", "/copy")]);
    }

    #[test]
    fn what_the_last_commit_tells_too_is_not_new() {
        fn known(told: &str) -> Known {
            let mut parts = told.split('|').map(str::to_string);
            let mut part = || parts.next().unwrap();
            (part(), part(), part())
        }
        fn new<'a>(now: &[&'a str], then: &[&str]) -> Vec<&'a str> {
            let then = then.iter().map(|told| known(told)).collect::<Vec<_>>();
            let known = now.iter().map(|told| known(told)).collect::<Vec<_>>();
            let new = new_since(&known, &then);
            new.into_iter().map(|at| now[at]).collect()
        }
        let then = ["A|no number|f(x)", "A|no number|g(x)", "B|no key|t.a"];
        assert_eq!(new(&then, &then), [""; 0]);
        // One line more has the same error.
        let now = ["A|no number|f(x)", "A|no number|h(x)", "A|no number|g(x)"];
        assert_eq!(new(&now, &then), ["A|no number|h(x)"]);
        // The line was written anew, and the script is another now.
        assert_eq!(new(&["A|no number|f(y)", "C|no key|t.a"], &then), [""; 0]);
        let now = ["A|no number|f(x)", "A|no text|f(x)", "C|no key|t.b"];
        assert_eq!(new(&now, &then), ["A|no text|f(x)", "C|no key|t.b"]);
        // Only a type prints otherwise.
        let cut = |end: &str| {
            format!(
                "A|Expected this to be 'nil', but got '{}{end}|g(y)",
                "{ a: b } ".repeat(200)
            )
        };
        for (then, now, count) in [
            (
                format!("A|no 'K' in '{}'|t.K", "a, ".repeat(30)),
                format!("A|no 'K' in '{}'|t.K", "b, ".repeat(30)),
                0,
            ),
            (
                format!("A|no 'K' in '{}'|t.K", "a, ".repeat(30)),
                format!("A|no 'K' in '{}'|u.K", "b, ".repeat(30)),
                1,
            ),
            (
                "A|No fit. It was at least: B & nil|f(x)".into(),
                "A|No fit. It was at most: C|f(x)".into(),
                0,
            ),
            (
                "A|No fit. It was at least: B & nil|f(x)".into(),
                "A|No 'K' in 'T'. Did you mean 'k'?|f(x)".into(),
                1,
            ),
            (
                "A|No 'K' in 'T'|f(x)".into(),
                "A|No 'L' in 'T'|f(x)".into(),
                1,
            ),
            (cut("t10"), cut("t9 }"), 0),
        ] {
            assert_eq!(new(&[&*now], &[&*then]).len(), count, "{now}");
        }
    }

    #[test]
    fn what_the_analyzer_prints_is_read_by_script() {
        let scripts = ["-- A\nreturn 1", "return 2", "return 3"].map(script);
        let of = |script: usize| format!("C:\\T p\\0\\renium_checked_{script}.luau [game/A/B [x]]");
        let mark = MARK.len();
        let printed = format!(
            "[INFO] Loading\n{1}:1.1-3.9: TypeError: Expected 'T' from '{0}'\n\tto be so\n{1}:1.1-3.9: TypeError: Expected 'T' from '{0}'\nsrc/C.luau:1.1-1.2: TypeError: not asked\n\tfor\n../0/renium_checked_0.luau:2.2-2.{2}: LocalUnused: Variable 'x'\n{0}:2.24-2.37: TypeError: Unknown type 'renium_checked'\n",
            of(0),
            of(1),
            mark + 6
        );
        let (told, checked) = read_told(&printed, &scripts.each_ref());
        let told = told.iter().map(|told| {
            let Told {
                script,
                line,
                column,
                kind,
                text,
                ..
            } = told;
            format!("{script} {line}.{column} {kind} {text}")
        });
        assert_eq!(
            told.collect::<Vec<_>>().join("\n"),
            "0 2.6 LocalUnused Variable 'x'\n1 3.9 TypeError Expected 'T' from 'game/A/B [x]' to be so"
        );
        assert_eq!(checked, BTreeSet::from([0]));
    }

    fn analysis(told: &[(usize, usize, &str, &str)]) -> Analysis {
        let named = |name: &str, text: &str| Checked {
            name: name.into(),
            ..script(text)
        };
        let told = told.iter().map(|(script, line, kind, text)| Told {
            script: *script,
            line: *line,
            column: 1,
            kind: kind.to_string(),
            text: text.to_string(),
            old: None,
        });
        Analysis {
            scripts: vec![named("A", "one\n  two\nthree"), named("B", "four")],
            told: told.collect(),
            olds: Vec::new(),
            unchecked: BTreeSet::new(),
            checks: Vec::new(),
        }
    }

    #[test]
    fn a_check_tells_what_the_last_commit_does_not_have() {
        let long = "a".repeat(200) + &"b".repeat(200);
        let mut now = analysis(&[
            (0, 2, "TypeError", "was there"),
            (0, 1, "TypeError", "new"),
            (0, 3, "TypeError", "new"),
            (1, 1, "SyntaxError", &long),
            (1, 1, "UnknownGlobal", "unused"),
            (1, 1, "ImplicitReturn", "a matter of style"),
            (1, 1, "DeprecatedApi", "old"),
        ]);
        now.unchecked.insert(1);
        let last = LastCommit {
            commit: "123456789abc".into(),
            checked_by: String::new(),
            told: vec![("A".into(), "was there".into(), "two".into())],
        };
        let mut result = json!({"ok": true});
        now.tell(&mut result, None, Some(&last));
        let (a, b) = ("a".repeat(150), "b".repeat(150));
        assert_eq!(
            result,
            json!({
                "ok": false,
                "typeErrors": ["A:1,3: new", format!("B:1: {a} \u{2026} {b}")],
                "warnings": ["B:1: unused"],
                "asBefore": "1 type error the last commit (123456789) has too; --all lists them",
                "notChecked": {
                    "why": "not in the game, --!nocheck, or the type checker failed at them",
                    "scripts": ["B"],
                },
            })
        );
        assert!(!now.is_long());

        let texts = (0..41)
            .map(|at| format!("no {at} here"))
            .collect::<Vec<_>>();
        let many = texts.iter().map(|text| (0, 1, "TypeError", &**text));
        let many = analysis(&many.collect::<Vec<_>>());
        assert!(many.is_long());
        let mut result = json!({});
        many.tell(&mut result, None, None);
        assert_eq!(result["withoutTypeErrors"], 1);
        assert_eq!(
            result["typeErrors"],
            json!({"count": 41, "scripts": 1, "mostSaid": ["41 no N here"], "most": ["41 A"]})
        );
    }

    #[test]
    fn changed_scripts_are_told_of_with_what_differs_for_the_checks() {
        let of_strict = |text| (0, 1, OF_STRICT, text);
        let mut before = analysis(&[of_strict("both"), of_strict("gone")]);
        let mut now = analysis(&[
            of_strict("both"),
            (1, 1, "TypeError", "any"),
            of_strict("new"),
        ]);
        before.checks = vec!["kept:1: a".into()];
        now.checks = vec!["kept:1: a".into(), "kept:2: b".into()];
        before.unchecked.insert(0);
        now.unchecked.extend([0, 1]);
        let [before, now] = sides_told([before, now], &HashSet::new());
        let texts = |side: &Analysis| {
            side.told
                .iter()
                .map(|told| told.text.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            (texts(&before), texts(&now)),
            (vec!["gone".into()], vec!["any".into(), "new".into()])
        );
        assert_eq!(now.checks, ["kept:2: b"]);
        assert_eq!(now.unchecked, BTreeSet::from([1]));
    }

    /// A kept check is looked at beside a script only where its Luau names it.
    #[test]
    fn a_kept_check_is_read_with_the_scripts_it_names() {
        let root = crate::tests::support::temp_dir("checks-that-name-a-script");
        let root = crate::system::files::canonical_path(&root).unwrap();
        let write = |file: &str, text: &str| {
            crate::system::files::atomic_write_file(&root.join(file), text.as_bytes()).unwrap();
        };
        write("renium.project.jsonc", "{}");
        let steps = "l 'require(game.Shop).A()'\nl 'require(game.Shopping).B()'\n";
        write("RENIUM/checks/buy.txt", steps);
        let source = root.join("src");
        for (script, named) in [("Shop", "A()"), ("Shopping/init", "B()"), ("Other", "")] {
            let mut scripts = vec![Checked {
                file: source.join(format!("{script}.luau")),
                of_check: false,
                name: script.into(),
                text: String::new(),
            }];
            add_checks(&root, &source, &mut scripts);
            let added = scripts[1..].iter().map(|check| check.text.trim());
            let added = added.collect::<Vec<_>>();
            assert_eq!(
                added.len(),
                usize::from(!named.is_empty()),
                "{script}: {added:?}"
            );
            assert!(added.iter().all(|text| text.ends_with(named)), "{added:?}");
        }
    }
}
