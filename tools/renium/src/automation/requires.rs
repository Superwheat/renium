//! Who requires which module, read from the `require` calls in the project's
//! script files.
use std::collections::HashMap;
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
                target = target.below();
                at += (at..self.words.len())
                    .take_while(|&at| !self.sign(at, "]"))
                    .count()
                    + 1;
            } else if self.sign(at, ":")
                && self.sign(at + 2, "(")
                && let Some(method) = self.name(at + 1)
            {
                target = target.call(method, self.text(at + 3));
                at = self.closed(at + 2);
            } else if self.sign(at, "(") {
                target = unknown();
                at = self.closed(at);
            } else {
                return (target, at);
            }
        }
    }

    /// The module the `require` at `at` names, none where it is not a call.
    fn required(&self, at: usize) -> Option<Target> {
        if at > 0
            && [".", ":", "function"]
                .iter()
                .any(|sign| self.sign(at - 1, sign))
        {
            return None;
        }
        let called = self.sign(at + 1, "(");
        if let Some(path) = self.text(at + 1 + usize::from(called)) {
            return Some(self.by_text(path));
        }
        if !called
            || matches!(self.words.get(at + 2), Some((Word::Sign(word), _)) if word.starts_with(|first: char| first.is_ascii_digit()))
        {
            return None;
        }
        let (target, end) = self.instance(at + 2);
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
        let (Self::At(names) | Self::Ending(names) | Self::Below(names)) = self;
        names
    }

    fn push(&mut self, name: &str) {
        if let Self::At(names) | Self::Ending(names) = self {
            names.push(name.to_string());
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

    fn call(mut self, method: &str, name: Option<&str>) -> Self {
        match (method, name, &mut self) {
            ("GetService" | "FindService", Some(name), _) => Self::At(vec![name.into()]),
            ("WaitForChild" | "FindFirstChild", Some(name), _) => {
                self.push(name);
                self
            }
            ("WaitForChild" | "FindFirstChild" | "GetChildren" | "GetDescendants", None, _) => {
                self.below()
            }
            ("FindFirstAncestor", Some(name), Self::At(names)) => {
                let at = names.iter().rposition(|known| known == name);
                names.truncate(at.map_or(0, |at| at + 1));
                self
            }
            _ => unknown(),
        }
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

    /// The scripts that are exactly what this names.
    fn found<'a>(&self, scripts: &'a [Script]) -> Vec<&'a Script> {
        let is_named = |script: &&Script| match self {
            Self::At(path) => script.path == *path,
            Self::Ending(names) => !names.is_empty() && script.path.ends_with(names),
            Self::Below(names) => script.path.len() > names.len() && script.path.starts_with(names),
        };
        scripts.iter().filter(is_named).collect()
    }

    /// The scripts this names; where none is there, those of that name, which
    /// a running game may have put there.
    fn meant<'a>(&self, scripts: &'a [Script]) -> Vec<&'a Script> {
        let found = self.found(scripts);
        match self {
            Self::At(names) | Self::Ending(names) if found.is_empty() => scripts
                .iter()
                .filter(|script| {
                    names
                        .last()
                        .is_some_and(|name| script.path.last() == Some(name))
                })
                .collect(),
            _ => found,
        }
    }
}

fn requires(source: &str, script: &[String]) -> Vec<Require> {
    let mut reader = Reader {
        words: words(source),
        script,
        locals: HashMap::new(),
    };
    let mut found = Vec::new();
    for at in 0..reader.words.len() {
        reader.learn(at);
        if reader.name(at) == Some("require")
            && let Some(target) = reader.required(at)
        {
            let line = reader.words[at].1;
            found.push(Require { line, target });
        }
    }
    found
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

/// The project's scripts, and those with a file and a `require` in it, each
/// with its source and what it requires.
struct Requires {
    scripts: Vec<Script>,
    by_script: Vec<(usize, String, Vec<Require>)>,
}

impl Requires {
    fn read(mapping: &ScriptMapping) -> Result<Self, Failure> {
        let (mut scripts, root) = (Vec::new(), mapping.root);
        add_scripts(mapping.built()?, &mut Vec::new(), &mut scripts);
        let by_script = scripts
            .par_iter()
            .enumerate()
            .filter_map(|(at, script)| {
                let file = root.join(script.file.as_ref()?);
                let source = read_script(&file, "script-grep").ok()?;
                let found = match source.contains("require") {
                    true => requires(&source, &script.path),
                    false => Vec::new(),
                };
                (!found.is_empty()).then_some((at, source, found))
            })
            .collect();
        Ok(Self { scripts, by_script })
    }

    /// The `require` lines `wanted` accepts among those `searched` accepts, as a
    /// search result.
    fn lines(
        &self,
        searched: impl Fn(&Script, usize) -> bool,
        wanted: impl Fn(&Target) -> bool,
    ) -> Vec<Value> {
        let mut results = Vec::new();
        for (at, source, requires) in &self.by_script {
            let script = &self.scripts[*at];
            let lines = source.lines().collect::<Vec<_>>();
            let hits = requires
                .iter()
                .filter(|require| wanted(&require.target) && searched(script, require.line))
                .map(|require| json!({ "line": require.line, "text": lines[require.line - 1] }))
                .collect::<Vec<_>>();
            if !hits.is_empty() {
                results.push(json!({ "path": script.file, "hits": hits }));
            }
        }
        results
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
    let read = Requires::read(&mapping)?;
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
        let results = self.lines(&searched, |target| match modules.is_empty() {
            true => {
                let named = target.names().join(".");
                named == instance || named.ends_with(&format!(".{instance}"))
            }
            false => {
                let meant = target.meant(&self.scripts);
                meant
                    .iter()
                    .any(|script| modules.iter().any(|module| std::ptr::eq(*module, *script)))
            }
        });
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
                "no module goes by {name} now, these scripts still require it:"
            ))
        } else if results.is_empty() {
            let by_variable = self.lines(|_, _| true, Target::is_unknown).len();
            Some(format!(
                "no script requires it by its path; {by_variable} scripts require what a variable holds (`rbx sg --unrequired` lists them)"
            ))
        } else {
            None
        };
        let mut result = json!({ "results": results, "totalMatches": hits(&results) });
        if let Some(note) = note {
            result["note"] = json!(note);
        }
        Ok(result)
    }

    /// The modules no `require` names, and the requires of what a variable
    /// holds, which may be one of them.
    fn of_none(&self, searched: impl Fn(&Script) -> bool) -> Value {
        let mut required = Vec::new();
        for (_, _, requires) in &self.by_script {
            for require in requires {
                required.extend(require.target.meant(&self.scripts));
            }
        }
        let required = required
            .into_iter()
            .map(std::ptr::from_ref)
            .collect::<std::collections::HashSet<_>>();
        let results = self
            .scripts
            .iter()
            .filter(|script| script.module && !required.contains(&std::ptr::from_ref(*script)))
            .filter(|script| searched(script))
            .map(|script| match &script.file {
                Some(file) => json!({ "path": file }),
                None => json!({ "path": script.path.join(".") }),
            })
            .collect::<Vec<_>>();
        let by_variable = self.lines(|_, _| true, Target::is_unknown);
        let mut result = json!({ "results": results, "totalMatches": results.len() });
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

/// Adds to the result of a change of the files, as `brokenRequires`, the
/// requires that name no module now: those of a script the change took from
/// its place, and those of a script it put elsewhere.
pub(crate) fn note_broken(result: &mut Value) {
    let changed = result["changedPaths"].as_array().into_iter().flatten();
    let changed = changed
        .filter_map(Value::as_str)
        .map(PathBuf::from)
        .filter(|path| has_script_extension(path))
        .collect::<Vec<_>>();
    if changed.iter().any(|path| !path.exists())
        && let Some(broken) = broken(&changed)
        && !broken.is_empty()
    {
        result["brokenRequires"] = json!(broken);
    }
}

fn broken(changed: &[PathBuf]) -> Option<Vec<String>> {
    let loaded = config::try_load_project(None, changed.first()?.parent()).ok()??;
    let source = loaded.root.join(&loaded.project.source_root);
    let left = changed
        .iter()
        .filter(|path| !path.exists())
        .filter_map(|path| {
            let service = path.strip_prefix(&source).ok()?.iter().next()?.to_str()?;
            let spec = crate::editor::paths::infer_editor_source_path_spec(&source, service, path);
            Some(spec?.path_segments)
        })
        .collect::<Vec<_>>();
    let moved = changed.iter().map(|path| relative(&loaded.root, path));
    let moved = moved.collect::<Vec<_>>();
    let read = Requires::read(&ScriptMapping::new(&loaded.root, &source)).ok()?;
    let mut broken = Vec::new();
    for (at, source, requires) in &read.by_script {
        let file = read.scripts[*at].file.as_deref().unwrap_or_default();
        let lines = source.lines().collect::<Vec<_>>();
        for Require { line, target } in requires {
            let names_a_left_one = left.iter().any(|left| match target {
                Target::At(path) => path == left,
                Target::Ending(names) => left.ends_with(names),
                Target::Below(_) => false,
            });
            if !matches!(target, Target::Below(_))
                && !target.is_unknown()
                && (names_a_left_one || moved.iter().any(|moved| moved == file))
                && target.found(&read.scripts).is_empty()
            {
                broken.push(format!("{file}:{line}: {}", lines[line - 1].trim()));
            }
        }
    }
    Some(broken)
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
                Some("ServerScriptService.Pets.*"),
            ),
            ("require(script.Link.Value)", Some("…")),
            ("function load(RS) require(RS) end", Some("…")),
            (
                "require(RS:FindFirstChild(\"Shop\") or RS.Old.Shop)",
                Some("ReplicatedStorage.Shop"),
            ),
            ("require(if x then RS.A else RS.B)", Some("…")),
            ("Loader.require(RS.Shop)", None),
            ("require(123456)", None),
        ] {
            let found = requires(&source.replace("CASE", case), &script);
            let found = found.iter().map(|require| match &require.target {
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
        std::fs::create_dir_all(&server).unwrap();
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
                "for _, module in list do require(module) end",
            ),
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
            "src/ReplicatedStorage/Unused.luau\nthese scripts require what a variable holds, which may be one of them:\nsrc/ServerScriptService/Loader.server.luau\n1: for _, module in list do require(module) end"
        );
        assert_eq!(
            search(&["--requires", "Shpo"]).unwrap_err(),
            "No module goes by Shpo, and no script requires one of that name; nearest: Shop"
        );

        std::fs::rename(shared.join("Shop.luau"), shared.join("Store.luau")).unwrap();
        let mut result = json!({
            "changedPaths": [shared.join("Shop.luau"), shared.join("Store.luau")]
        });
        note_broken(&mut result);
        assert_eq!(
            result["brokenRequires"],
            json!([
                "src/ServerScriptService/Main.server.luau:2: local Shop = require(game.ReplicatedStorage.Shop)"
            ])
        );
        assert!(search(&["--requires", "Shop"]).unwrap().ends_with(main));
        let _ = std::fs::remove_dir_all(&root);
    }
}
