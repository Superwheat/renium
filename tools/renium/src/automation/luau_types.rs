//! What Studio's Script Analysis says of the scripts, without Studio: their
//! type errors, by luau-lsp's analyzer, and the names of Roblox's API they use
//! that have a newer one.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{Cursor, Read};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use regex::Regex;
use serde_json::{Value, json};

use super::luau_names::{Call, Names, names};
use super::tools::{ScriptMapping, read_script, relative};
use crate::project::config;
use crate::project::sourcemap::SourcemapNode;
use crate::settings::bytecode::SettingsBytecode;
use crate::system::files::{atomic_write_file, path_key, service_settings_path, sha256_hex};

const VERSION: &str = "1.71.0";
#[cfg(windows)]
const BUILD: (&str, &str) = (
    "win64",
    "161e790671463b39b2f5060df1846c2e7cb1caa62bb579d0e49c695045cf1693",
);
#[cfg(target_os = "macos")]
const BUILD: (&str, &str) = (
    "macos",
    "612629aebc90b80d5925409d42958bacbca4921879ed01474308af1324dea726",
);
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const BUILD: (&str, &str) = (
    "linux-x86_64",
    "8da6ed202c577bca5907ba40d43eb8f50c8807f427a866622c8831fdc11418c2",
);
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const BUILD: (&str, &str) = (
    "linux-arm64",
    "840f1a91119fccf677bedebc695bc7ec74cb72be130cab890d7dcc733517036b",
);
const PROGRAM: &str = if cfg!(windows) {
    "luau-lsp.exe"
} else {
    "luau-lsp"
};
const DEFINITIONS: &str = "https://luau-lsp.pages.dev/type-definitions/globalTypes.None.d.luau";
/// Roblox adds to its API every week.
const DEFINITIONS_LAST: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// What Roblox still takes and the definitions leave out: a function, and the
/// old methods of signals, which go before `SIGNAL`. These ask for so many
/// arguments that each call of one is told, and still give the types of what
/// they return and call.
const SPAWN: &str = "\n@[deprecated { use = \"task.spawn\" }]\ndeclare function Spawn(callback: (dt: number, gt: number) -> ())\n";
const SIGNAL: &str = "    Wait: (self: RBXScriptSignal<";
const OLD_SIGNAL: &str = "    wait: (self: RBXScriptSignal<T...>, a: never, b: never, c: never, d: never, e: never, f: never, g: never, h: never) -> T...,\n    connect: (self: RBXScriptSignal<T...>, callback: (T...) -> (), a: never, b: never, c: never, d: never, e: never, f: never, g: never) -> RBXScriptConnection,\n";
const LEFT_OUT_TOLD: [&str; 2] = ["Argument count mismatch. Function", " expects 9 arguments"];
/// The old methods of signals and their connections and the newer ones.
const OF_SIGNALS: [(&str, &str); 3] = [
    ("connect", "Connect"),
    ("wait", "Wait"),
    ("disconnect", "Disconnect"),
];
/// The pace of the old `wait` where it was given less.
const OLD_PACE: f64 = 1.0 / 30.0;
/// Paths of more scripts than this could be too long for a command line.
const NAMED_FILES: usize = 60;
/// The type errors listed one by one, of all the scripts and of one alone.
const LISTED: [usize; 2] = [40, 120];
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

fn download(url: &str) -> Result<Vec<u8>> {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(120))
        .build();
    let response = agent
        .get(url)
        .set("User-Agent", "Renium")
        .call()
        .with_context(|| format!("Could not download {url}"))?;
    let mut bytes = Vec::new();
    let mut body = response.into_reader().take(64 * 1024 * 1024);
    body.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn analyzer(folder: &Path) -> Result<PathBuf> {
    let program = folder.join(format!("{VERSION}-{PROGRAM}"));
    if program.is_file() {
        return Ok(program);
    }
    let (build, digest) = BUILD;
    let url = format!(
        "https://github.com/JohnnyMorganz/luau-lsp/releases/download/{VERSION}/luau-lsp-{build}.zip"
    );
    let bytes = download(&url)?;
    if sha256_hex(&bytes) != digest {
        bail!("{url} is not the type checker Renium knows; nothing of it was run");
    }
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))?;
    let mut unpacked = Vec::new();
    archive.by_name(PROGRAM)?.read_to_end(&mut unpacked)?;
    atomic_write_file(&program, &unpacked)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755))?;
    }
    Ok(program)
}

/// The types of Roblox's API: the copy of this week, or the last one where no
/// newer can be had.
fn definitions(folder: &Path) -> Result<PathBuf> {
    let file = folder.join("roblox.d.luau");
    let age = fs::metadata(&file).and_then(|file| file.modified());
    let age = age.ok().and_then(|written| written.elapsed().ok());
    if age.is_some_and(|age| age < DEFINITIONS_LAST) {
        return Ok(file);
    }
    let written = download(DEFINITIONS).and_then(|text| {
        let mut text = String::from_utf8(text)?;
        if let Some(at) = text.find(SIGNAL) {
            text.insert_str(at, OLD_SIGNAL);
        }
        text.push_str(SPAWN);
        atomic_write_file(&file, text.as_bytes())
    });
    match written {
        Err(error) if age.is_none() => Err(error),
        _ => Ok(file),
    }
}

/// The analyzer and the types it reads, downloaded where they are not here.
fn tools() -> Result<(PathBuf, PathBuf)> {
    let folder = crate::app::update::user_data_dir()?
        .join("cache")
        .join("luau-lsp");
    fs::create_dir_all(&folder)?;
    let (program, types) = rayon::join(|| analyzer(&folder), || definitions(&folder));
    Ok((program?, types?))
}

/// A script to check: its file, the name an answer gives it and its text.
pub(crate) struct Checked {
    file: PathBuf,
    name: String,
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

/// The files of a sourcemap by their whole paths, some by another.
fn place_files(node: &mut SourcemapNode, root: &Path, instead: &HashMap<String, PathBuf>) {
    for path in &mut node.file_paths {
        let file = root.join(&*path);
        let file = instead.get(&path_key(&file)).unwrap_or(&file);
        *path = file.to_string_lossy().replace('\\', "/");
    }
    for child in &mut node.children {
        place_files(child, root, instead);
    }
}

fn read_told(printed: &str, scripts: &HashMap<String, usize>, root: &Path) -> Vec<Told> {
    static LINE: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"^(.+?)(?: \[game/.*\])?:\d+\.\d+-(\d+)\.(\d+): (\w+): (.*)$"));
    let mut told = Vec::<Told>::new();
    let mut seen = HashSet::new();
    // Whether the line before belongs to a script that is asked for.
    let mut goes_on = false;
    for line in printed.lines() {
        let Some(found) = LINE.captures(line) else {
            if goes_on && let Some(last) = told.last_mut() {
                last.text.push(' ');
                last.text.push_str(line.trim());
            }
            continue;
        };
        let script = scripts.get(&path_key(&root.join(&found[1])));
        goes_on = script.is_some() && seen.insert(line);
        if let Some(&script) = script.filter(|_| goes_on) {
            told.push(Told {
                script,
                line: found[2].parse().unwrap_or(1),
                column: found[3].parse().unwrap_or(1),
                kind: found[4].to_string(),
                text: found[5].to_string(),
                old: None,
            });
        }
    }
    told.sort_by_key(|told| (told.script, told.line));
    told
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

/// Runs the analyzer over the scripts.
fn analyze(
    root: &Path,
    map: &SourcemapNode,
    scripts: &[Checked],
    Reading { strict, old_solver }: Reading,
    (program, types): (&Path, &Path),
) -> Result<Vec<Told>> {
    static RUNS: AtomicUsize = AtomicUsize::new(0);
    static MODE: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"(?m)^--!(?:nonstrict|nocheck|strict)\b[^\r\n]*"));
    let run = RUNS.fetch_add(1, Ordering::Relaxed);
    let work = std::env::temp_dir().join(format!("renium-types-{}-{run}", std::process::id()));
    fs::create_dir_all(&work)?;
    let checked = (|| {
        let mut known = HashMap::new();
        let mut instead = HashMap::new();
        let mut asked = BTreeSet::new();
        for (index, script) in scripts.iter().enumerate() {
            let key = path_key(&script.file);
            let mut file = script.file.clone();
            if strict && MODE.is_match(&script.text) {
                file = work.join(format!("{index}.luau"));
                fs::write(&file, &*MODE.replace(&script.text, "--!strict"))?;
                instead.insert(key, file.clone());
            }
            known.insert(path_key(&file), index);
            let within = file.strip_prefix(root).ok();
            let within = within.filter(|_| scripts.len() > NAMED_FILES);
            asked.insert(match within.and_then(|file| file.iter().next()) {
                Some(folder) => root.join(folder),
                None if file.starts_with(&work) && scripts.len() > NAMED_FILES => work.clone(),
                None => file,
            });
        }
        let mut map = map.clone();
        place_files(&mut map, root, &instead);
        let sourcemap = work.join("sourcemap.json");
        fs::write(&sourcemap, serde_json::to_vec(&map)?)?;
        let modes = work.join("modes.json");
        let mode = if strict { "strict" } else { "nonstrict" };
        fs::write(&modes, json!({ "languageMode": mode }).to_string())?;
        let option = |name: &str, path: &Path| format!("--{name}={}", path.display());
        let output = crate::system::tools::hidden_command(program)
            .arg("analyze")
            .args(["--formatter=gnu", "--platform=roblox"])
            .arg(option("sourcemap", &sourcemap))
            .arg(option("base-luaurc", &modes))
            .arg(format!("--definitions=@roblox={}", types.display()))
            .arg(format!("--flag:LuauSolverV2={}", !old_solver))
            .args(asked)
            .current_dir(root)
            .output()
            .context("The type checker did not start")?;
        let printed = [output.stdout, output.stderr].concat();
        let printed = String::from_utf8_lossy(&printed);
        if !matches!(output.status.code(), Some(0 | 1)) {
            let last = printed.lines().last().unwrap_or_default();
            bail!("The type checker stopped ({}): {last}", output.status);
        }
        if printed.contains("Failed to read definitions file") {
            bail!(
                "The type checker cannot read {}; delete that file and check again, which downloads the types of Roblox's API anew",
                types.display()
            );
        }
        Ok(read_told(&printed, &known, root))
    })();
    let _ = fs::remove_dir_all(&work);
    checked
}

/// The old names of Roblox's API and the newer ones that do the same.
struct Api {
    functions: HashMap<String, String>,
    /// By the class that has the method.
    methods: HashMap<(String, String), String>,
    /// The methods no class has under a name that is not old.
    everywhere: HashMap<String, String>,
}

impl Api {
    fn read(definitions: &str) -> Self {
        static CLASS: LazyLock<Regex> =
            LazyLock::new(|| pattern(r"^declare (?:extern type|class) (\w+)"));
        static OLD: LazyLock<Regex> = LazyLock::new(|| {
            pattern(r#"^\s*@\[?deprecated(?:\s*\{\s*use\s*=\s*"(?:(\w+)[:.])?(\w+)")?"#)
        });
        static FUNCTION: LazyLock<Regex> =
            LazyLock::new(|| pattern(r"^(?:declare |\s+)function (\w+)\((.*)\)(?::|$| ->)"));
        static PARAMETER: LazyLock<Regex> = LazyLock::new(|| pattern(r"\b\w+: "));
        let mut class = String::new();
        let mut old = None;
        let mut functions = HashMap::new();
        // Of each method the class, its parameters and what is newer.
        let mut declared = HashMap::<String, Vec<(String, String, Option<_>)>>::new();
        for line in definitions.lines() {
            if let Some(found) = CLASS.captures(line) {
                class = found[1].to_string();
            } else if let Some(found) = OLD.captures(line) {
                let part = |at: usize| found.get(at).map(|part| part.as_str().to_string());
                old = Some((part(1).unwrap_or_default(), part(2).unwrap_or_default()));
            } else if let Some(found) = FUNCTION.captures(line) {
                let (name, old) = (found[1].to_string(), old.take());
                if line.starts_with("declare") {
                    if let Some((library, newer)) = old.filter(|(library, _)| library == "task") {
                        functions.insert(name, format!("{library}.{newer}"));
                    }
                    continue;
                }
                let takes = PARAMETER.replace_all(&found[2], "").into_owned();
                let named = declared.entry(name).or_default();
                named.push((class.clone(), takes, old));
            }
        }
        let mut methods = HashMap::new();
        for (name, all) in &declared {
            for (class, takes, old) in all {
                let newer = old.as_ref().filter(|(of, _)| of == class);
                let newer = newer.map(|(_, newer)| newer);
                let same = newer.filter(|newer| {
                    let mut newer = declared.get(*newer).into_iter().flatten();
                    newer.any(|(of, theirs, old)| of == class && takes == theirs && old.is_none())
                });
                if let Some(newer) = same {
                    methods.insert((class.clone(), name.clone()), newer.clone());
                }
            }
        }
        let mut everywhere = HashMap::new();
        for (name, all) in &declared {
            let newer = all.iter().map(|(class, ..)| {
                let method = (class.clone(), name.clone());
                methods.get(&method)
            });
            let newer = newer.collect::<Option<BTreeSet<_>>>().unwrap_or_default();
            if let (Some(newer), 1) = (newer.first(), newer.len()) {
                everywhere.insert(name.clone(), (*newer).clone());
            }
        }
        for (name, newer) in OF_SIGNALS {
            everywhere.insert(name.to_string(), newer.to_string());
        }
        Self {
            functions,
            methods,
            everywhere,
        }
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

/// Whether the function given to `spawn` or `delay` takes what only they
/// give it, or is the one the call is in: it would start itself in one frame.
fn takes_more(text: &str, names: &Names, call: &Call) -> bool {
    static PARAMETER: LazyLock<Regex> = LazyLock::new(|| pattern(r"^function\s*\(\s*[\w.]"));
    let Some(given) = call.arguments.last().map(|given| &text[given.clone()]) else {
        return false;
    };
    let around = call.function.map(|function| &names.functions[function]);
    PARAMETER.is_match(given) || around.is_some_and(|around| around.name.as_deref() == Some(given))
}

/// What does the same as the old global function `name`, used at `at` and
/// there in `call` unless it is only named.
fn newer_function(
    text: &str,
    names: &Names,
    newer: &str,
    at: &Range<usize>,
    call: Option<&Call>,
) -> Result<(Range<usize>, String), &'static str> {
    static SEVERAL: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[^=()]*,[^=()]*=\s*$"));
    let named = |newer: &str| Ok((at.clone(), newer.to_string()));
    let Some(call) = call else {
        return named(newer);
    };
    if newer != "task.wait" {
        if takes_more(text, names, call) {
            return Err("its function takes the times only the old one gives, or calls itself");
        }
        // `spawn` let the code after it run first.
        return named(newer.replace("task.spawn", "task.defer").as_str());
    }
    let line = text[..at.start].rfind('\n').map_or(0, |end| end + 1);
    if SEVERAL.is_match(&text[line..at.start]) {
        return Err("a second result is used, which task.wait does not give");
    }
    let function = names.holding(at.start);
    let from = function.map_or(0, |function| names.functions[function].bytes.start);
    let is_in = |held: &&Range<usize>| held.start >= from && held.contains(&at.start);
    let steps = names.steps.iter().any(|held| is_in(&held));
    let time = call.arguments.first().map(|time| &text[time.clone()]);
    let is_short = time.is_none_or(|time| time.parse::<f64>().is_ok_and(|time| time < OLD_PACE));
    if steps && is_short {
        return Ok((call.bytes.clone(), "task.wait(1/30)".to_string()));
    }
    named(newer)
}

/// The old name in the script `text` this tells of, if it tells of one.
fn old_name(api: &Api, told: &Told, text: &str, lines: &Lines) -> Option<OldName> {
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
    let old = |name: String, newer: String, is_same: bool| {
        let is_same = is_same && before.ends_with(&name);
        Some(OldName {
            end,
            name,
            newer,
            is_same,
        })
    };
    let of_signal = |name: &str| {
        let mut known = OF_SIGNALS.into_iter();
        let (_, newer) = known.find(|(old, _)| *old == name)?;
        old(name.to_string(), newer.to_string(), true)
    };
    if LEFT_OUT_TOLD.iter().all(|part| told.text.contains(part)) {
        return of_signal(before.rsplit(':').next()?.trim());
    }
    let part = |found: &regex::Captures, at: usize| {
        let part = found.get(at).map_or("", |part| part.as_str());
        part.to_string()
    };
    if let Some(found) = LINT.captures(&told.text) {
        let (name, class, newer) = (part(&found, 1), part(&found, 2), part(&found, 3));
        if newer.is_empty() {
            return of_signal(&name).or_else(|| old(name, newer, false));
        }
        let method = (class, name);
        let is_same = api.methods.get(&method) == Some(&newer);
        let (class, name) = method;
        let newer = match is_same || class.is_empty() {
            true => newer,
            false => format!("{class}:{newer}"),
        };
        return old(name, newer, is_same);
    }
    let found = PROPERTY.captures(&told.text)?;
    let (name, class, newer) = (part(&found, 1), part(&found, 2), part(&found, 3));
    if newer.eq_ignore_ascii_case(&name) {
        return old(name, newer, true);
    }
    let database = rbx_reflection_database::get().ok()?;
    let known = crate::rbx::encode::rbx_property_descriptor(database, &class, &name)?;
    match &known.kind {
        rbx_reflection::PropertyKind::Alias { alias_for } => {
            let is_same = alias_for.eq_ignore_ascii_case(&name);
            old(name, alias_for.to_string(), is_same)
        }
        _ if known
            .tags
            .contains(&rbx_reflection::PropertyTag::Deprecated) =>
        {
            old(name, String::new(), false)
        }
        _ => None,
    }
}

fn olds_of(
    api: &Api,
    (index, text, lines): (usize, &str, &Lines),
    told: &[&Told],
    own: &HashMap<&str, &str>,
) -> Vec<Old> {
    static MADE: LazyLock<Regex> =
        LazyLock::new(|| pattern(r#"(?m)^([^\n]*?)\bInstance\.new\(\s*["'](\w+)["']"#));
    let mut typed = told
        .iter()
        .filter_map(|told| told.old.as_ref().map(|old| (old.end, old)))
        .collect::<BTreeMap<_, _>>();
    let mut olds = Vec::new();
    let mut add = |line: usize, name: &str, newer: Option<String>, edit: Result<_, String>| {
        let (edit, why) = match edit {
            Ok(edit) => (Some(edit), String::new()),
            Err(why) => (None, why),
        };
        olds.push(Old {
            script: index,
            line,
            name: name.to_string(),
            newer,
            edit,
            why,
        });
    };
    let read = names(text).unwrap_or_default();
    let set = |name: &str| {
        let mut uses = read.uses.iter();
        uses.any(|used| used.writes && used.definition.is_none() && used.name == name)
    };
    for (at, used) in read.uses.iter().enumerate() {
        let newer = api.functions.get(&used.name);
        let Some(newer) = newer.filter(|_| used.definition.is_none() && !set(&used.name)) else {
            continue;
        };
        let bytes = used.start..used.start + used.name.len();
        typed.remove(&bytes.end);
        let mut calls = read.calls.iter().filter(|call| call.root == Some(at));
        let call = calls.find(|call| text[call.callee.clone()].trim_end() == used.name);
        let edit = newer_function(text, &read, newer, &bytes, call);
        let newer = edit.as_ref().map_or(newer.as_str(), |(_, newer)| newer);
        let newer = newer.split('(').next().map(str::to_string);
        add(used.line, &used.name, newer, edit.map_err(str::to_string));
    }
    for call in &read.calls {
        let callee = text[call.callee.clone()].trim_end();
        let Some((_, name)) = callee.rsplit_once(':') else {
            continue;
        };
        let name = name.trim_start();
        let end = call.callee.start + callee.len();
        let bytes = end - name.len()..end;
        let line = lines.at(bytes.start);
        if typed.contains_key(&end) {
            continue;
        }
        if let Some(newer) = api.everywhere.get(name) {
            let edit = match own.get(name) {
                Some(file) => Err(format!("unless it is the game's own, as in {file}")),
                None => Ok((bytes, newer.clone())),
            };
            add(line, name, Some(newer.clone()), edit);
        }
    }
    for old in typed.into_values() {
        let edit = match old.is_same {
            true => Ok((old.end - old.name.len()..old.end, old.newer.clone())),
            false => Err(String::new()),
        };
        let newer = Some(old.newer.clone()).filter(|newer| !newer.is_empty());
        add(lines.at(old.end), &old.name, newer, edit);
    }
    let database = rbx_reflection_database::get().ok();
    let classes = database.map(|database| &database.classes);
    for found in MADE.captures_iter(text) {
        let class = classes.and_then(|classes| classes.get(&found[2]));
        let is_old = class.is_some_and(crate::rbx::decode::is_deprecated_class);
        if is_old && !found[1].contains("--") {
            let line = lines.at(found.get(2).map_or(0, |class| class.start()));
            add(
                line,
                &format!("Instance.new {}", &found[2]),
                None,
                Err(String::new()),
            );
        }
    }
    olds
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
}

impl Analysis {
    pub(crate) fn of(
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
                text,
            })
        };
        let scripts = files.par_iter().map(read).collect::<Result<Vec<_>>>()?;
        let (program, types) = tools()?;
        let map = mapping.built().map_err(failed)?;
        let all = mapping.texts(|_| true).map_err(failed)?;
        let run = |reading| analyze(root, map, &scripts, reading, (&program, &types));
        // The new solver knows the most types where each script is strict, and
        // so tells the most old names.
        let most = Reading {
            strict: true,
            old_solver: false,
        };
        let asked = Reading {
            strict,
            old_solver: has_old_solver(&source)?,
        };
        let (of_types, as_asked) = rayon::join(
            || run(most),
            || (!strict || asked.old_solver).then(|| run(asked)),
        );
        let api = Api::read(&fs::read_to_string(&types)?);
        let lines = scripts.par_iter().map(|script| Lines::of(&script.text));
        let lines = lines.collect::<Vec<_>>();
        let with_olds = |mut told: Vec<Told>| {
            for told in &mut told {
                let text = &scripts[told.script].text;
                told.old = old_name(&api, told, text, &lines[told.script]);
            }
            told
        };
        let of_types = with_olds(of_types?);
        let own = own_names(&all);
        let olds = scripts.par_iter().enumerate();
        let olds = olds.flat_map_iter(|(at, script)| {
            let of_script = of_types.iter().filter(|told| told.script == at);
            let of_script = of_script.collect::<Vec<_>>();
            olds_of(&api, (at, &script.text, &lines[at]), &of_script, &own)
        });
        let olds = olds.collect();
        let told = as_asked.transpose()?.map_or(of_types, with_olds);
        Ok(Self {
            scripts,
            told,
            olds,
        })
    }

    fn of_kind(&self, fits: impl Fn(&str) -> bool) -> Vec<&Told> {
        let told = self.told.iter().filter(|told| told.old.is_none());
        told.filter(|told| fits(&told.kind)).collect()
    }

    /// The scripts, by their place in `scripts`, that have a type error.
    pub(crate) fn mistyped(&self) -> BTreeSet<usize> {
        let errors = self.of_kind(|kind| kind.ends_with("Error"));
        errors.iter().map(|told| told.script).collect()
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

    /// Adds what was found to the answer of `rbx ck`.
    pub(crate) fn tell(&self, result: &mut Value, again: &str) {
        let errors = self.of_kind(|kind| kind.ends_with("Error"));
        if !errors.is_empty() {
            result["ok"] = json!(false);
            result["typeErrors"] = self.rows(&errors);
            if result["typeErrors"].is_object() {
                result["withoutTypeErrors"] = json!(self.scripts.len() - self.mistyped().len());
            }
        }
        let kinds = |kind: &str| {
            !kind.ends_with("Error") && kind != "DeprecatedApi" && !STYLE.contains(&kind)
        };
        let warnings = self.of_kind(kinds);
        if !warnings.is_empty() {
            result["warnings"] = self.rows(&warnings);
        }
        if !self.olds.is_empty() {
            result["oldApi"] = json!(told_olds(self.olds.iter(), &self.scripts));
        }
        let renamed = self.olds.iter().filter(|old| old.edit.is_some()).count();
        if renamed > 0 {
            result["next"] = json!(format!(
                "`rbx se {again} --modernize` writes the {renamed} that only got another name"
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TYPES: &str = "@[deprecated { use = \"task.wait\" }]
declare function wait(seconds: number?): (number, number)
@[deprecated { use = \"task.spawn\" }]
declare function spawn(callback: (dt: number, gt: number) -> ())
@[deprecated { use = \"task.delay\" }]
declare function delay(delay: number, callback: (dt: number, gt: number) -> ())
declare extern type Instance extends Object with
	@[deprecated {use = \"Instance:GetChildren\"}]
		function children(self): { Instance }
	@[deprecated {use = \"Instance:FindFirstChild\"}]
		function findFirstChild(self, name: string, recursive: boolean?): Instance
	@deprecated
		function Remove(self): nil
	function FindFirstChild(self, childName: string, recursive: boolean?): Instance?
	function GetChildren(self): { Instance }
end
declare extern type Humanoid extends Instance with
	@[deprecated {use = \"Animator:LoadAnimation\"}]
		function LoadAnimation(self, animation: Animation): AnimationTrack
end
declare extern type Animator extends Instance with
	function LoadAnimation(self, animation: Animation): AnimationTrack
end
";

    #[test]
    fn an_old_name_gives_way_to_what_does_the_same() {
        let api = Api::read(TYPES);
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
            told.old = old_name(&api, &told, source, &Lines::of(source));
            told
        };
        let animation =
            "Member 'LoadAnimation' is deprecated, use 'Animator:LoadAnimation' instead";
        for (source, own, lints, now, left) in [
            (
                "wait() wait(0.5)",
                "",
                vec![],
                "task.wait() task.wait(0.5)",
                "",
            ),
            (
                "while wait() do end for i = 1, 9 do wait(0.01) wait(1) end",
                "",
                vec![],
                "while task.wait(1/30) do end for i = 1, 9 do task.wait(1/30) task.wait(1) end",
                "",
            ),
            (
                "repeat wait() until a while true do spawn(function() wait() end) end",
                "",
                vec![],
                "repeat task.wait() until a while true do task.defer(function() task.wait() end) end",
                "",
            ),
            (
                "local dt, now = wait(1)",
                "",
                vec![],
                "local dt, now = wait(1)",
                "wait -> task.wait (a second result is used, which task.wait does not give): A:1",
            ),
            (
                "local function f() spawn(f) end delay(1, function(dt) end) delay(1, f)",
                "",
                vec![],
                "local function f() spawn(f) end delay(1, function(dt) end) task.delay(1, f)",
                "delay -> task.delay (its function takes the times only the old one gives, or calls itself): A:1\nspawn -> task.spawn (its function takes the times only the old one gives, or calls itself): A:1",
            ),
            (
                "local function wait() end wait() x.wait() -- wait()\nlocal s = \"wait()\"",
                "",
                vec![],
                "local function wait() end wait() x.wait() -- wait()\nlocal s = \"wait()\"",
                "",
            ),
            (
                "a.Touched:connect(f) for _, c in b:children() do c:findFirstChild(\"D\"):Remove() end",
                "",
                vec![],
                "a.Touched:Connect(f) for _, c in b:GetChildren() do c:FindFirstChild(\"D\"):Remove() end",
                "",
            ),
            (
                "a:connect(f)\nb:connect(f)",
                "connect",
                vec![(
                    "b:connect",
                    "Argument count mismatch. Function 'b.connect' expects 9 arguments, but only 2 are specified",
                )],
                "a:connect(f)\nb:Connect(f)",
                "connect -> Connect (unless it is the game's own, as in Signal): A:1",
            ),
            (
                "v.maxForce = p.userId print(b.Velocity, b.Foo)",
                "",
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
                "Velocity: A:1",
            ),
            (
                "h:LoadAnimation(a)\nInstance.new(\"BodyVelocity\")",
                "",
                vec![("h:LoadAnimation", animation)],
                "h:LoadAnimation(a)\nInstance.new(\"BodyVelocity\")",
                "Instance.new BodyVelocity: A:2\nLoadAnimation -> Animator:LoadAnimation: A:1",
            ),
        ] {
            let own = own.split_whitespace().map(|name| (name, "Signal"));
            let own = own.collect();
            let told = lints.iter().map(|lint| read(source, lint));
            let told = told.collect::<Vec<_>>();
            let lines = Lines::of(source);
            let olds = olds_of(
                &api,
                (0, source, &lines),
                &told.iter().collect::<Vec<_>>(),
                &own,
            );
            let scripts = [Checked {
                file: "A.luau".into(),
                name: "A".into(),
                text: source.into(),
            }];
            assert_eq!(modern(source, olds.iter()).0, now);
            let by_hand = olds.iter().filter(|old| old.edit.is_none());
            assert_eq!(told_olds(by_hand, &scripts).join("\n"), left, "{source}");
        }
    }

    #[test]
    fn what_the_analyzer_prints_is_read_by_script() {
        let root = Path::new(if cfg!(windows) { "C:/game" } else { "/game" });
        let known = ["src/A.luau", "src/B [x].client.luau"].map(|file| path_key(&root.join(file)));
        let known = known.into_iter().zip(0..).collect();
        let whole = root.join("src/B [x].client.luau");
        let printed = format!(
            "[INFO] Loading\n{0} [game/A/B [x]]:2.1-3.9: TypeError: Expected this\n\tto be so\n{0} [game/A/B [x]]:2.1-3.9: TypeError: Expected this\nsrc/C.luau:1.1-1.2: TypeError: not asked\n\tfor\nsrc/A.luau:4.2-4.6: LocalUnused: Variable 'x'\n",
            whole.display()
        );
        let told = read_told(&printed, &known, root);
        let told = told
            .iter()
            .map(|told| format!("{} {} {} {}", told.script, told.line, told.kind, told.text));
        assert_eq!(
            told.collect::<Vec<_>>().join("\n"),
            "0 4 LocalUnused Variable 'x'\n1 3 TypeError Expected this to be so"
        );
    }
}
