//! Who requires which module, read from the `require` calls in the project's
//! script files.
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use full_moon::tokenizer::{Lexer, LexerResult, TokenType};
use rayon::prelude::*;
use serde_json::{Value, json};

use super::Failure;
use super::tools::{
    Scopes, ScriptMapping, failure, first_reading, has_script_extension, in_scope, named_places,
    path_names, read_script, relative,
};
use crate::cli::ScriptGrepArgs;
use crate::project::config;
use crate::project::sourcemap::SourcemapNode;

const LISTED: usize = 50;
/// A name on the way to a module that the script works out as it runs, as
/// `Modules[kind]` does.
const ANY: &str = "*";

/// A script and where it is, from its service down.
struct Script {
    path: Vec<String>,
    file: Option<String>,
    module: bool,
}

/// What a `require` names.
#[derive(Clone, Debug, PartialEq)]
enum Target {
    At(Vec<String>),
    /// Names below something only a running game knows; with none of them,
    /// what a variable holds.
    Ending(Vec<String>),
    /// Any instance below this one, as a loop over its children takes them.
    Below(Vec<String>),
    /// What a call with these texts gives, a module one of them names.
    Called(Vec<String>),
}

struct Require {
    line: usize,
    target: Target,
}

enum Word {
    Name(String),
    Text(String),
    Sign(String),
}

/// The words of a script with their lines, without its comments.
fn words(source: &str) -> Vec<(Word, usize)> {
    let tokens = match Lexer::new(source, full_moon::LuaVersion::luau()).collect() {
        LexerResult::Ok(tokens) | LexerResult::Recovered(tokens, _) => tokens,
        LexerResult::Fatal(_) => return Vec::new(),
    };
    tokens
        .iter()
        .filter_map(|token| {
            let word = match token.token_type() {
                TokenType::Identifier { identifier } => Word::Name(identifier.to_string()),
                TokenType::StringLiteral { literal, .. } => Word::Text(literal.to_string()),
                TokenType::Whitespace { .. }
                | TokenType::SingleLineComment { .. }
                | TokenType::MultiLineComment { .. } => return None,
                _ => Word::Sign(token.to_string()),
            };
            Some((word, token.start_position().line()))
        })
        .collect()
}

/// A script read for the instances its expressions name.
struct Reader<'a> {
    words: Vec<(Word, usize)>,
    script: &'a [String],
    locals: HashMap<String, Target>,
}

impl Reader<'_> {
    fn sign(&self, at: usize, sign: &str) -> bool {
        matches!(self.words.get(at), Some((Word::Sign(word), _)) if word == sign)
    }

    fn name(&self, at: usize) -> Option<&str> {
        match self.words.get(at) {
            Some((Word::Name(name), _)) => Some(name),
            _ => None,
        }
    }

    fn text(&self, at: usize) -> Option<&str> {
        match self.words.get(at) {
            Some((Word::Text(text), _)) => Some(text),
            _ => None,
        }
    }

    /// Where the last argument of the call that opens at `open` begins.
    fn last_argument(&self, open: usize) -> usize {
        let mut depth = 0;
        let mut begin = open + 1;
        for at in open..self.closed(open) {
            if ["(", "{", "["].iter().any(|sign| self.sign(at, sign)) {
                depth += 1;
            } else if [")", "}", "]"].iter().any(|sign| self.sign(at, sign)) {
                depth -= 1;
            } else if depth == 1 && self.sign(at, ",") {
                begin = at + 1;
            }
        }
        begin
    }

    /// The word after the parenthesis that closes the one at `open`.
    fn closed(&self, open: usize) -> usize {
        let mut depth = 0;
        for at in open..self.words.len() {
            if self.sign(at, "(") {
                depth += 1;
            } else if self.sign(at, ")") {
                depth -= 1;
                if depth == 0 {
                    return at + 1;
                }
            }
        }
        self.words.len()
    }

    /// The instance the expression at `at` names, and the word after it.
    fn instance(&self, mut at: usize) -> (Target, usize) {
        let mut target = match self.name(at) {
            Some("script") => Target::At(self.script.to_vec()),
            Some("game") => Target::At(Vec::new()),
            Some("workspace") => Target::At(vec!["Workspace".into()]),
            Some(name) => self.locals.get(name).cloned().unwrap_or_else(unknown),
            None if self.sign(at, "(") => self.instance(at + 1).0,
            None => return (unknown(), at),
        };
        at = match self.sign(at, "(") {
            true => self.closed(at),
            false => at + 1,
        };
        loop {
            if self.sign(at, ".")
                && let Some(name) = self.name(at + 1)
            {
                target.step(name);
                at += 2;
            } else if self.sign(at, "[")
                && self.sign(at + 2, "]")
                && let Some(name) = self.text(at + 1)
            {
                target.push(name);
                at += 3;
            } else if self.sign(at, "[") {
                target.push(ANY);
                at += (at..self.words.len())
                    .take_while(|&at| !self.sign(at, "]"))
                    .count()
                    + 1;
            } else if self.sign(at, ":")
                && self.sign(at + 2, "(")
                && let Some(method) = self.name(at + 1)
            {
                let end = self.closed(at + 2);
                target = target
                    .call(method, self.text(at + 3))
                    .unwrap_or_else(|| self.called(at + 2, end));
                at = end;
            } else if self.sign(at, "(") {
                let end = self.closed(at);
                target = self.called(at, end);
                at = end;
            } else {
                return (target, at);
            }
        }
    }

    /// What a call of something else than an instance gives, by its arguments.
    fn called(&self, open: usize, end: usize) -> Target {
        let texts = (open..end).filter_map(|at| self.text(at));
        match texts.map(str::to_string).collect::<Vec<_>>() {
            texts if texts.is_empty() => unknown(),
            texts => Target::Called(texts),
        }
    }

    /// The folder the expression at `at` passes on whole: as an argument or in a
    /// table (`load(script.Modules)`), or as the list of what is in it.
    fn folder(&self, at: usize) -> Option<Target> {
        let name = self.name(at)?;
        let known = matches!(name, "script" | "game" | "workspace")
            || matches!(
                self.locals.get(name),
                Some(Target::At(_) | Target::Below(_))
            );
        let before = |sign| at > 0 && self.sign(at - 1, sign);
        if !known
            || [".", ":", "local", "function"]
                .iter()
                .any(|sign| before(sign))
        {
            return None;
        }
        let (target, end) = self.instance(at);
        let ends = [")", ",", "}"].iter().any(|sign| self.sign(end, sign));
        let given = ["(", ",", "{"].iter().any(|sign| before(sign)) && ends;
        let required = before("(") && at > 1 && self.name(at - 2) == Some("require");
        match target {
            Target::Below(names) => (names.len() > 1).then_some(Target::Below(names)),
            Target::At(names) if given && !required && names.len() > 1 => {
                Some(Target::Below(names))
            }
            _ => None,
        }
    }

    /// The module the `require` at `at` names, none where nothing calls it.
    /// `pcall(require, PATH)` and its like call it with their last argument.
    fn required(&self, at: usize) -> Option<Target> {
        if at > 0
            && [".", ":", "function"]
                .iter()
                .any(|sign| self.sign(at - 1, sign))
        {
            return None;
        }
        let passed = at > 0 && self.sign(at - 1, "(") && self.sign(at + 1, ",");
        let called = passed || self.sign(at + 1, "(");
        let path = match passed {
            true => self.last_argument(at - 1),
            false => at + 1 + usize::from(called),
        };
        if let Some(path) = self.text(path) {
            return Some(self.by_text(path));
        }
        if !called
            || matches!(self.words.get(path), Some((Word::Sign(word), _)) if word.starts_with(|first: char| first.is_ascii_digit()))
        {
            return None;
        }
        let (target, end) = self.instance(path);
        let whole = [")", "::", "or"].iter().any(|sign| self.sign(end, sign));
        Some(if whole { target.in_place() } else { unknown() })
    }

    /// The module a path such as `./Shop` or `@game/ReplicatedStorage/Shop`
    /// names.
    fn by_text(&self, path: &str) -> Target {
        let (first, rest) = path.split_once('/').unwrap_or((path, ""));
        let mut target = match first {
            "@game" => Target::At(Vec::new()),
            "@self" | "." | ".." => Target::At(self.script.to_vec()),
            _ => unknown(),
        };
        let parents = match first {
            "." => 1,
            ".." => 2,
            _ => 0,
        };
        for _ in 0..parents {
            target.step("Parent");
        }
        if !first.starts_with(['@', '.']) {
            target.push(first);
        }
        for name in rest.split('/').filter(|name| !matches!(*name, "" | ".")) {
            match name {
                ".." => target.step("Parent"),
                _ => target.push(name),
            }
        }
        target
    }

    /// Learns the local, loop variable or parameters the word at `at` begins.
    fn learn(&mut self, at: usize) {
        if self.sign(at, "local")
            && let Some(name) = self.name(at + 1)
        {
            let mut value = at + 2;
            if self.sign(value, ":") {
                value += (value..self.words.len())
                    .take_while(|&at| !self.sign(at, "=") && !self.sign(at, "local"))
                    .count();
            }
            let target = match self.sign(value, "=") {
                true => self.instance(value + 1).0,
                false => unknown(),
            };
            self.locals.insert(name.to_string(), target);
        } else if self.sign(at, "for") || self.sign(at, "function") {
            let ends = [")", "in", "="];
            let begin = at + 1;
            let end = (begin..self.words.len())
                .find(|&at| ends.iter().any(|end| self.sign(at, end)))
                .unwrap_or(self.words.len());
            let through = matches!(self.name(end + 1), Some("pairs" | "ipairs"));
            let each = match self.instance(end + 1 + 2 * usize::from(through)).0 {
                each @ Target::Below(_) if self.sign(end, "in") => each,
                _ => unknown(),
            };
            for at in begin..end {
                if let Some(name) = self.name(at).map(str::to_string) {
                    self.locals.insert(name, each.clone());
                }
            }
        }
    }
}

fn unknown() -> Target {
    Target::Ending(Vec::new())
}

impl Target {
    fn names(&self) -> &[String] {
        let (Self::At(names) | Self::Ending(names) | Self::Below(names) | Self::Called(names)) =
            self;
        names
    }

    /// `name` may be `ANY`, which says nothing below what is not known.
    fn push(&mut self, name: &str) {
        if let Self::Called(_) = self {
            *self = unknown();
        }
        if let Self::At(names) | Self::Ending(names) = self {
            match name == ANY && names.is_empty() {
                true => *self = unknown(),
                false => names.push(name.to_string()),
            }
        }
    }

    fn step(&mut self, name: &str) {
        match (name, &mut *self) {
            ("Value", _) => *self = unknown(),
            ("Parent", Self::At(names) | Self::Ending(names)) => drop(names.pop()),
            _ => self.push(name),
        }
    }

    fn below(self) -> Self {
        match self {
            Self::At(names) if !names.is_empty() => Self::Below(names),
            Self::Below(names) => Self::Below(names),
            _ => unknown(),
        }
    }

    /// What a method of an instance gives; `None` for a method of something else.
    fn call(mut self, method: &str, name: Option<&str>) -> Option<Self> {
        Some(match (method, name, &mut self) {
            ("GetService" | "FindService", Some(name), _) => Self::At(vec![name.into()]),
            ("WaitForChild" | "FindFirstChild", name, _) => {
                self.push(name.unwrap_or(ANY));
                self
            }
            ("GetChildren" | "GetDescendants", None, _) => self.below(),
            ("FindFirstAncestor", Some(name), Self::At(names)) => {
                let at = names.iter().rposition(|known| known == name);
                names.truncate(at.map_or(0, |at| at + 1));
                self
            }
            _ => return None,
        })
    }

    /// What a player holds is a copy of what the files hold elsewhere.
    fn in_place(self) -> Self {
        match self {
            Self::At(names) if names.get(1).is_some_and(|name| name == "LocalPlayer") => {
                Self::Ending(names.into_iter().skip(3).collect())
            }
            target => target,
        }
    }

    fn is_unknown(&self) -> bool {
        *self == unknown()
    }

    /// Whether the script works out one of the names as it runs.
    fn is_computed(&self) -> bool {
        self.names().iter().any(|name| name == ANY)
    }

    /// Whether this names the instance at `path`, `same` telling whether one
    /// of its names is one of the path's.
    fn names_path(&self, path: &[String], same: impl Fn(&str, &str) -> bool) -> bool {
        let names = self.names();
        let part = match self {
            Self::At(_) if path.len() == names.len() => path,
            Self::Ending(_) if path.len() >= names.len() && !names.is_empty() => {
                &path[path.len() - names.len()..]
            }
            Self::Below(_) if path.len() > names.len() => &path[..names.len()],
            Self::Called(_) => {
                let last = path.last();
                return last.is_some_and(|last| names.iter().any(|name| same(name, last)));
            }
            _ => return false,
        };
        (names.iter().zip(part)).all(|(name, part)| name == ANY || same(name, part))
    }

    /// The scripts that are exactly what this names.
    fn found<'a>(&self, scripts: &'a [Script]) -> Vec<&'a Script> {
        let is_named = |script: &&Script| self.names_path(&script.path, |name, part| name == part);
        scripts.iter().filter(is_named).collect()
    }

    /// The scripts this names; where none is there, those of that name, which
    /// a running game may have put there.
    fn meant<'a>(&self, scripts: &'a [Script]) -> Vec<&'a Script> {
        let found = self.found(scripts);
        match self {
            Self::At(names) | Self::Ending(names) if found.is_empty() && !self.is_computed() => {
                scripts
                    .iter()
                    .filter(|script| {
                        names
                            .last()
                            .is_some_and(|name| script.path.last() == Some(name))
                    })
                    .collect()
            }
            _ => found,
        }
    }
}

/// The requires of a script, and the folders it passes on whole.
fn requires(source: &str, script: &[String]) -> (Vec<Require>, Vec<Require>) {
    let mut reader = Reader {
        words: words(source),
        script,
        locals: HashMap::new(),
    };
    let (mut found, mut folders) = (Vec::new(), Vec::new());
    for at in 0..reader.words.len() {
        reader.learn(at);
        let line = reader.words[at].1;
        if reader.name(at) == Some("require")
            && let Some(target) = reader.required(at)
        {
            found.push(Require { line, target });
        } else if let Some(target) = reader.folder(at) {
            folders.push(Require { line, target });
        }
    }
    (found, folders)
}

fn add_scripts(node: &SourcemapNode, path: &mut Vec<String>, scripts: &mut Vec<Script>) {
    for child in &node.children {
        path.push(child.name.clone());
        let module = child.class_name == "ModuleScript";
        let mut files = child.file_paths.iter();
        let file = files.find(|file| has_script_extension(Path::new(file)));
        if module || file.is_some() {
            scripts.push(Script {
                path: path.clone(),
                file: file.cloned(),
                module,
            });
        }
        add_scripts(child, path, scripts);
        path.pop();
    }
}

/// A script with a `require` in its file: its place among the scripts, its source,
/// what it requires and the folders it passes on whole, of which it or another
/// may load every module.
struct Reading {
    script: usize,
    source: String,
    requires: Vec<Require>,
    folders: Vec<Require>,
}

/// The project's scripts, and those that require something.
struct Requires {
    scripts: Vec<Script>,
    read: Vec<Reading>,
}

impl Requires {
    fn read(root: &Path, map: &SourcemapNode) -> Self {
        let mut scripts = Vec::new();
        add_scripts(map, &mut Vec::new(), &mut scripts);
        let read = scripts
            .par_iter()
            .enumerate()
            .filter_map(|(at, script)| {
                let file = root.join(script.file.as_ref()?);
                let source = read_script(&file, "script-grep").ok()?;
                let found = source.contains("require");
                let (requires, folders) = found.then(|| requires(&source, &script.path))?;
                (!requires.is_empty()).then_some(Reading {
                    script: at,
                    source,
                    requires,
                    folders,
                })
            })
            .collect();
        Self { scripts, read }
    }

    /// The lines `of` each script that `wanted` accepts among those `searched`
    /// accepts, as a search result.
    fn lines(
        &self,
        of: fn(&Reading) -> &[Require],
        searched: impl Fn(&Script, usize) -> bool,
        wanted: impl Fn(&Target) -> bool,
    ) -> Vec<Value> {
        let mut results = Vec::new();
        for read in &self.read {
            let script = &self.scripts[read.script];
            let lines = read.source.lines().collect::<Vec<_>>();
            let mut found = of(read)
                .iter()
                .filter(|found| wanted(&found.target) && searched(script, found.line))
                .map(|found| found.line)
                .collect::<Vec<_>>();
            found.dedup();
            if !found.is_empty() {
                let hits = found.iter();
                let hits = hits.map(|line| json!({ "line": line, "text": lines[line - 1] }));
                let hits = hits.collect::<Vec<_>>();
                results.push(json!({ "path": script.file, "hits": hits }));
            }
        }
        results
    }

    /// The lines that require what only a running game knows.
    fn by_variable(&self) -> Vec<Value> {
        let unknown = |target: &Target| {
            let called = matches!(target, Target::Called(_));
            target.is_unknown() || called && target.found(&self.scripts).is_empty()
        };
        self.lines(|read| &read.requires, |_, _| true, unknown)
    }

    /// The lines that pass on a folder with one of `modules` in it.
    fn by_folder(&self, modules: &[&Script]) -> Vec<Value> {
        let holds = |target: &Target| {
            let mut modules = modules.iter();
            modules.any(|module| target.names_path(&module.path, |name, part| name == part))
        };
        self.lines(|read| &read.folders, |_, _| true, holds)
    }

    /// The modules that go by `name`: those whose file goes by it or lies in the
    /// folder it names, else those whose instance path ends with it.
    fn named(&self, mapping: &ScriptMapping, name: &str) -> Result<Vec<&Script>, Failure> {
        let scripts = mapping.scripts_named(name);
        let places = match scripts.is_empty() {
            true => named_places(mapping, name)?,
            false => (scripts.iter())
                .map(|script| relative(mapping.root, script))
                .collect(),
        };
        let modules = || self.scripts.iter().filter(|script| script.module);
        let in_files = modules().filter(|script| {
            let file = script.file.as_deref().unwrap_or_default();
            places.iter().any(|place| in_scope(file, place))
        });
        let in_files = in_files.collect::<Vec<_>>();
        if !in_files.is_empty() {
            return Ok(in_files);
        }
        let name = name.strip_prefix("game.").unwrap_or(name);
        Ok(first_reading(name, |wanted, any_case| {
            let ends = |script: &&Script| {
                path_names(&script.path.join("/"), false, any_case).ends_with(wanted)
            };
            modules().filter(ends).collect()
        }))
    }
}

/// `rbx sg --requires MODULE` and `rbx sg --unrequired`.
pub(super) fn search(root: &Path, source: &Path, args: &ScriptGrepArgs) -> Result<Value, Failure> {
    let mapping = ScriptMapping::new(root, source);
    let read = Requires::read(root, mapping.built()?);
    let scope = args.scope.iter().chain(&args.paths).cloned();
    let scope = Scopes::named(&mapping, &scope.collect::<Vec<_>>())?;
    let left_out = |file: &str| args.not.iter().any(|text| file.contains(text.as_str()));
    let limit = args.limit.unwrap_or(LISTED);
    let mut result = match &args.requires {
        Some(name) => read.of(&mapping, name, |script, line| {
            let file = script.file.as_deref().unwrap_or_default();
            scope.holds_line(file, line) && !left_out(file)
        })?,
        None => read.of_none(|script| {
            let file = script.file.as_deref().unwrap_or_default();
            scope.holds(file) && !left_out(file)
        }),
    };
    if !scope.unknown.is_empty() {
        let note = result["note"].as_str().map(str::to_string);
        let notes = scope.unknown.into_iter().chain(note);
        result["note"] = json!(notes.collect::<Vec<_>>().join("\n"));
    }
    let rows = result["results"].as_array().map_or(0, Vec::len);
    if rows > limit
        && let Some(results) = result["results"].as_array_mut()
    {
        results.truncate(limit);
        result["truncated"] = json!(true);
        result["totalFiles"] = json!(rows);
    }
    Ok(result)
}

impl Requires {
    fn of(
        &self,
        mapping: &ScriptMapping,
        name: &str,
        searched: impl Fn(&Script, usize) -> bool,
    ) -> Result<Value, Failure> {
        let modules = self.named(mapping, name)?;
        let instance = name.strip_prefix("game.").unwrap_or(name);
        let instance = instance.replace(['/', '\\'], ".");
        let wanted = |target: &Target| {
            let named = format!(".{}.", target.names().join("."));
            named.contains(&format!(".{instance}.")) && target.found(&self.scripts).is_empty()
                || (target.meant(&self.scripts).iter())
                    .any(|script| modules.iter().any(|module| std::ptr::eq(*module, *script)))
        };
        let mut results = self.lines(|read| &read.requires, &searched, wanted);
        if modules.is_empty() && results.is_empty() {
            return Err(failure(
                format!(
                    "No module goes by {name}, and no script requires one of that name{}",
                    mapping.nearest(name)
                ),
                "script-grep",
            ));
        }
        let note = if modules.is_empty() {
            Some(format!(
                "no module goes by {name} now, these scripts require it or what lies below it:"
            ))
        } else if results.is_empty() {
            let by_variable = self.by_variable().len();
            results = match by_variable {
                0 => Vec::new(),
                _ => self.by_folder(&modules),
            };
            Some(if !results.is_empty() {
                "no script requires it by its path, but it may be loaded from its folder, which these pass on whole:".to_string()
            } else if by_variable == 0 {
                "no script requires it".to_string()
            } else {
                format!(
                    "no script requires it by its path; {by_variable} scripts require what a variable holds (`rbx sg --unrequired` lists them)"
                )
            })
        } else {
            None
        };
        let mut result = json!({ "results": results, "totalMatches": hits(&results) });
        if let Some(note) = note {
            result["note"] = json!(note);
        }
        Ok(result)
    }

    /// The modules no `require` names, but for those in a folder a script passes on,
    /// which are counted, and the requires of what a variable holds, which may be
    /// one of them.
    fn of_none(&self, searched: impl Fn(&Script) -> bool) -> Value {
        let requires = self.read.iter().flat_map(|read| &read.requires);
        let required = requires
            .flat_map(|require| require.target.meant(&self.scripts))
            .map(std::ptr::from_ref)
            .collect::<HashSet<_>>();
        let by_variable = self.by_variable();
        let folders = self.read.iter().flat_map(|read| &read.folders);
        let folders = folders.filter(|_| !by_variable.is_empty());
        let folders = folders.map(|folder| &folder.target).collect::<Vec<_>>();
        let same = |name: &str, part: &str| name == part;
        let (in_folder, unused) = self
            .scripts
            .iter()
            .filter(|script| script.module && !required.contains(&std::ptr::from_ref(*script)))
            .filter(|script| searched(script))
            .partition::<Vec<_>, _>(|script| {
                (folders.iter()).any(|folder| folder.names_path(&script.path, same))
            });
        let results = unused.iter().map(|script| match &script.file {
            Some(file) => json!({ "path": file }),
            None => json!({ "path": script.path.join(".") }),
        });
        let mut result =
            json!({ "results": results.collect::<Vec<_>>(), "totalMatches": unused.len() });
        if !in_folder.is_empty() {
            result["inFolder"] = json!(in_folder.len());
            result["byFolder"] = json!(self.by_folder(&in_folder));
        }
        if !by_variable.is_empty() {
            result["byVariable"] = json!(by_variable);
        }
        result
    }
}

fn hits(results: &[Value]) -> usize {
    let hits = results
        .iter()
        .filter_map(|result| result["hits"].as_array());
    hits.map(Vec::len).sum()
}

/// The path an edit's result gives its instance.
pub(crate) fn placed_path(result: &Value) -> Vec<Vec<String>> {
    let path = serde_json::from_value(result["pathSegments"].clone());
    path.into_iter().collect()
}

/// Adds to the result of a change of the files what it did to the requires.
/// `brokenRequires` are those that name no module now: of a script the change
/// took from its place, and of a script it put elsewhere. For the `placed`
/// instances, which have a new name or parent, `sameName` tells of a sibling
/// with the same name and `ambiguousRequires` lists the requires that may
/// mean either.
pub(crate) fn note_requires(result: &mut Value, placed: &[Vec<String>]) {
    let changed = result["changedPaths"].as_array().into_iter().flatten();
    let changed = changed
        .filter_map(Value::as_str)
        .map(PathBuf::from)
        .filter(|path| has_script_extension(path))
        .collect::<Vec<_>>();
    if changed.is_empty() || placed.is_empty() && changed.iter().all(|path| path.exists()) {
        return;
    }
    for (key, lines) in changes_to_requires(&changed, placed).into_iter().flatten() {
        if !lines.is_empty() {
            result[key] = json!(lines);
        }
    }
}

/// The first of `lines`, then how many follow and what lists them: the
/// requires of the place that all the modules `left` were in.
fn first_lines(mut lines: Vec<String>, left: &[Vec<String>]) -> Vec<String> {
    const SHOWN: usize = 20;
    let more = lines.len().saturating_sub(SHOWN);
    if more == 0 {
        return lines;
    }
    lines.truncate(SHOWN);
    let place = left.iter().map(Vec::as_slice).reduce(|place, path| {
        let shared = place.iter().zip(path).take_while(|(a, b)| a == b);
        &place[..shared.count()]
    });
    lines.push(match place {
        Some(place) if place.len() > 1 => {
            let place = crate::app::mcp::checks::quoted(&place.join("."));
            format!("{more} more: `rbx sg --requires {place}`")
        }
        _ => format!("{more} more"),
    });
    lines
}

/// Whether a name of an instance path is the name of a file or a folder,
/// which leaves out what a file name cannot hold and numbers one of several.
fn is_filed_as(name: &str, file: &str) -> bool {
    let rest = file.strip_prefix(&crate::system::files::sanitize_name(name));
    let numbers = |rest: &str| {
        let number = rest.strip_prefix('_');
        number.is_some_and(|number| number.parse::<usize>().is_ok())
    };
    rest.is_some_and(|rest| rest.is_empty() || numbers(rest))
}

/// How many instances the parent of the one at `path` has of its name.
fn namesakes(node: &SourcemapNode, path: &[String]) -> usize {
    let Some((name, below)) = path.split_first() else {
        return 0;
    };
    let named = node.children.iter().filter(|child| child.name == *name);
    match below {
        [] => named.count(),
        _ => named
            .map(|child| namesakes(child, below))
            .max()
            .unwrap_or(0),
    }
}

fn changes_to_requires(
    changed: &[PathBuf],
    placed: &[Vec<String>],
) -> Option<[(&'static str, Vec<String>); 3]> {
    let loaded = config::try_load_project(None, changed.first()?.parent()).ok()??;
    let source = loaded.root.join(&loaded.project.source_root);
    let left = changed
        .iter()
        .filter(|path| !path.exists())
        .filter_map(|path| {
            let service = path.strip_prefix(&source).ok()?.iter().next()?.to_str()?;
            crate::editor::paths::infer_editor_source_path_spec(&source, service, path)
        })
        .filter(|spec| spec.class_name == "ModuleScript")
        .map(|spec| spec.path_segments)
        .collect::<Vec<_>>();
    let moved = changed.iter().map(|path| relative(&loaded.root, path));
    let moved = moved.collect::<Vec<_>>();
    let mapping = ScriptMapping::new(&loaded.root, &source);
    let map = mapping.built().ok()?;
    let read = Requires::read(&loaded.root, map);
    let shared = placed.iter().filter(|path| namesakes(map, path) > 1);
    let shared = shared.collect::<Vec<_>>();
    let (mut broken, mut ambiguous) = (Vec::new(), Vec::new());
    let mut meant = vec![false; shared.len()];
    for Reading {
        script,
        source,
        requires,
        ..
    } in &read.read
    {
        let script = &read.scripts[*script];
        let file = script.file.as_deref().unwrap_or_default();
        let lines = source.lines().collect::<Vec<_>>();
        for Require { line, target } in requires {
            if matches!(target, Target::Below(_)) || target.is_unknown() {
                continue;
            }
            let text = || format!("{file}:{line}: {}", lines[line - 1].trim());
            let gone = left
                .iter()
                .find(|left| target.names_path(left, is_filed_as));
            // A move changes what a script finds from its own place, and that
            // lies in its service.
            let from_there = || {
                moved.iter().any(|moved| moved == file)
                    && matches!(target, Target::At(names) if names.first() == script.path.first())
            };
            if (gone.is_some() || from_there()) && target.found(&read.scripts).is_empty() {
                broken.push(text());
            } else if let Some(name) = gone.and_then(|gone| gone.last())
                && target.is_computed()
            {
                broken.push(format!("{} (a computed name, which may be {name})", text()));
            }
            let mut either = false;
            for (path, meant) in shared.iter().zip(&mut meant) {
                let names = target.names();
                let leads_through = match target {
                    Target::At(_) => names.starts_with(path),
                    _ => path.ends_with(names),
                };
                if leads_through && !script.path.starts_with(path) {
                    (*meant, either) = (true, true);
                }
            }
            if either {
                ambiguous.push(text());
            }
        }
    }
    let told = shared
        .iter()
        .zip(meant)
        .filter(|(path, meant)| *meant || read.scripts.iter().any(|script| script.path == ***path));
    let mut same_name = told
        .filter_map(|(path, _)| {
            let (name, parent) = path.split_last()?;
            Some(format!(
                "{} has {} children named {name} now, and scripts find only the first",
                parent.join("."),
                namesakes(map, path)
            ))
        })
        .collect::<Vec<_>>();
    same_name.sort();
    same_name.dedup();
    Some([
        ("brokenRequires", first_lines(broken, &left)),
        ("sameName", same_name),
        ("ambiguousRequires", first_lines(ambiguous, &[])),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_require_names_the_module_its_expression_leads_to() {
        let script = ["ServerScriptService", "Pets", "Main"].map(String::from);
        let source = r#"
local RS = game:GetService("ReplicatedStorage")
local Shared: Folder = RS:WaitForChild("Shared")
local player = game:GetService("Players").LocalPlayer
-- require(RS.Commented)
CASE
"#;
        for (case, target) in [
            ("require(RS.Shop)", Some("ReplicatedStorage.Shop")),
            (
                "require(Shared.Shop) :: any",
                Some("ReplicatedStorage.Shared.Shop"),
            ),
            (
                "require(script.Parent.Pet)",
                Some("ServerScriptService.Pets.Pet"),
            ),
            (
                "require((script.Parent :: any).Pet)",
                Some("ServerScriptService.Pets.Pet"),
            ),
            (
                "require(script.Parent.Parent[\"A b\"])",
                Some("ServerScriptService.A b"),
            ),
            (
                "require(game.ReplicatedStorage:FindFirstChild(\"Shop\", true))",
                Some("ReplicatedStorage.Shop"),
            ),
            (
                "require(script:FindFirstAncestor(\"Pets\").Pet)",
                Some("ServerScriptService.Pets.Pet"),
            ),
            ("require(\"./Pet\")", Some("ServerScriptService.Pets.Pet")),
            ("require(\"../Shop\")", Some("ServerScriptService.Shop")),
            (
                "require \"@self/Pet\"",
                Some("ServerScriptService.Pets.Main.Pet"),
            ),
            (
                "require(\"@game/ReplicatedStorage/Shop\")",
                Some("ReplicatedStorage.Shop"),
            ),
            ("require(player.PlayerScripts.Ui.Shop)", Some("…Ui.Shop")),
            ("require(\"@pkg/Shop\")", Some("…Shop")),
            ("for _, Shared in list do require(Shared) end", Some("…")),
            (
                "for _, m in ipairs(Shared:GetChildren()) do require(m) end",
                Some("ReplicatedStorage.Shared.*"),
            ),
            (
                "local all = Shared:GetDescendants() for _, m in all do require(m) end",
                Some("ReplicatedStorage.Shared.*"),
            ),
            (
                "require((script.Parent :: any)[kind][name])",
                Some("ServerScriptService.Pets.*.*"),
            ),
            (
                "require(Shared:WaitForChild(kind).Shop)",
                Some("ReplicatedStorage.Shared.*.Shop"),
            ),
            ("require(list[name])", Some("…")),
            (
                "local ok, shop = pcall(require, Shared.Shop)",
                Some("ReplicatedStorage.Shared.Shop"),
            ),
            (
                "xpcall(require, function(a) return a, 1 end, script.Parent.Pet)",
                Some("ServerScriptService.Pets.Pet"),
            ),
            (
                "task.spawn(require, \"./Pet\")",
                Some("ServerScriptService.Pets.Pet"),
            ),
            ("load(require, 1)", None),
            ("require(script.Link.Value)", Some("…")),
            ("function load(RS) require(RS) end", Some("…")),
            (
                "require(RS:FindFirstChild(\"Shop\") or RS.Old.Shop)",
                Some("ReplicatedStorage.Shop"),
            ),
            ("require(if x then RS.A else RS.B)", Some("…")),
            ("Loader.require(RS.Shop)", None),
            ("require(123456)", None),
            (
                "require(Shared.Load(\"Kit\", \"Shop\"))",
                Some("(Kit, Shop)"),
            ),
            ("local shop = get(\"Shop\") require(shop)", Some("(Shop)")),
        ] {
            let (found, _) = requires(&source.replace("CASE", case), &script);
            let found = found.iter().map(|require| match &require.target {
                Target::Called(texts) => format!("({})", texts.join(", ")),
                Target::At(path) => path.join("."),
                Target::Ending(names) => format!("…{}", names.join(".")),
                Target::Below(names) => format!("{}.*", names.join(".")),
            });
            assert_eq!(found.collect::<Vec<_>>(), Vec::from_iter(target), "{case}");
        }
    }

    #[test]
    fn a_search_tells_who_requires_a_module_and_a_rename_who_it_breaks() {
        let root = crate::tests::support::temp_dir("requires");
        let shared = root.join("src/ReplicatedStorage");
        let server = root.join("src/ServerScriptService");
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::create_dir_all(server.join("Kits")).unwrap();
        std::fs::write(
            root.join("renium.project.jsonc"),
            r#"{"schemaVersion":1,"name":"requires"}"#,
        )
        .unwrap();
        for (file, source) in [
            ("ReplicatedStorage/Shop.luau", "return {}"),
            ("ReplicatedStorage/Unused.luau", "return {}"),
            (
                "ServerScriptService/Main.server.luau",
                "local a = 1\nlocal Shop = require(game.ReplicatedStorage.Shop)",
            ),
            (
                "ServerScriptService/Loader.server.luau",
                "for _, module in list do require(module) end\nLoad(script.Parent.Kits, 1)",
            ),
            ("ServerScriptService/Kits/Sword.luau", "return {}"),
        ] {
            std::fs::write(root.join("src").join(file), source).unwrap();
        }
        let source = root.join("src");
        let search = |line: &[&str]| {
            let line = ["rbx", "sg"].iter().chain(line);
            let mut matches = crate::cli::command().try_get_matches_from(line).unwrap();
            let (_, mut matches) = matches.remove_subcommand().unwrap();
            let args = <ScriptGrepArgs as clap::FromArgMatches>::from_arg_matches_mut(&mut matches);
            let value = search(&root, &source, &args.unwrap()).map_err(|failure| failure.0.m)?;
            Ok::<_, String>(super::super::tools::script_hits_text(&value))
        };
        let main = "src/ServerScriptService/Main.server.luau\n2: local Shop = require(game.ReplicatedStorage.Shop)";
        for name in [
            "Shop",
            "game.ReplicatedStorage.Shop",
            "src/ReplicatedStorage/Shop.luau",
            "ReplicatedStorage/Shop",
            "replicatedstorage.shop",
            "shop.luau",
        ] {
            assert_eq!(search(&["--requires", name]).unwrap(), main);
        }
        assert_eq!(
            search(&["--unrequired"]).unwrap(),
            "src/ReplicatedStorage/Unused.luau\n1 more may be loaded from their folder, which these scripts pass on whole:\nsrc/ServerScriptService/Loader.server.luau\n2: Load(script.Parent.Kits, 1)\nthese scripts require what a variable holds, which may be one of them:\nsrc/ServerScriptService/Loader.server.luau\n1: for _, module in list do require(module) end"
        );
        assert!(
            search(&["--requires", "Sword"])
                .unwrap()
                .ends_with("\n2: Load(script.Parent.Kits, 1)")
        );
        assert_eq!(
            search(&["--requires", "Shpo"]).unwrap_err(),
            "No module goes by Shpo, and no script requires one of that name; nearest: src/ReplicatedStorage/Shop.luau"
        );

        std::fs::rename(shared.join("Shop.luau"), shared.join("Store.luau")).unwrap();
        let mut result = json!({
            "changedPaths": [shared.join("Shop.luau"), shared.join("Store.luau")]
        });
        note_requires(&mut result, &[]);
        assert_eq!(
            result["brokenRequires"],
            json!([
                "src/ServerScriptService/Main.server.luau:2: local Shop = require(game.ReplicatedStorage.Shop)"
            ])
        );
        assert!(search(&["--requires", "Shop"]).unwrap().ends_with(main));
        std::fs::rename(server.join("Kits"), server.join("Sets")).unwrap();
        let many = "require(game.ReplicatedStorage.Shop)\n".repeat(30)
            + "require(game.ServerScriptService.Kits.Sword)";
        std::fs::write(server.join("Many.server.luau"), many).unwrap();
        note_requires(&mut result, &[]);
        let told = result["brokenRequires"].as_array().unwrap();
        assert_eq!(told.len(), 21);
        assert_eq!(
            told[20],
            "11 more: `rbx sg --requires ReplicatedStorage.Shop`"
        );
        let listed = search(&["--requires", "ReplicatedStorage"]).unwrap();
        assert_eq!(listed.matches("ReplicatedStorage.Shop").count(), 31);
        assert!(
            search(&["--requires", "ServerScriptService.Kits"])
                .unwrap()
                .ends_with("31: require(game.ServerScriptService.Kits.Sword)")
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
