//! Who requires which module, read from the `require` calls in the project's
//! script files.
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use rayon::prelude::*;
use regex::Regex;
use serde_json::{Value, json};

use super::Failure;
use super::block_move::word_at;
use super::luau_names::{Globals, undefined, undefined_among};
use super::luau_words::{Word, words};
use super::tools::{
    Scopes, ScriptMapping, failure, first_reading, has_script_extension, in_scope, is_filed_as,
    named_places, path_names, read_script, relative, script_files,
};
use crate::app::mcp::checks::{self, Chunk};
use crate::cli::ScriptGrepArgs;
use crate::editor::types::EditorSourcePathSpec;
use crate::project::config;
use crate::project::package_links::refuse_read_only_copy;
use crate::project::sourcemap::SourcemapNode;
use crate::system::files::canonical_path;

const LISTED: usize = 50;
/// How many of the lines a move or a new name rewrote an answer shows.
const REWRITTEN: usize = 5;
/// A name on the way to a module that the script works out as it runs, as
/// `Modules[kind]` does.
const ANY: &str = "*";
/// What a player holds, and where the files hold what it is a copy of.
const COPIED: [(&str, &[&str]); 3] = [
    ("PlayerScripts", &["StarterPlayer", "StarterPlayerScripts"]),
    ("PlayerGui", &["StarterGui"]),
    ("Backpack", &["StarterPack"]),
];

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
    /// The word its path begins with.
    path: usize,
}

/// An instance that an edit gave another name or parent, or a new one that has
/// the name of a sibling. A `copy` stands beside the one it came `from`.
pub(crate) struct Placed {
    pub(crate) from: Option<Vec<String>>,
    pub(crate) to: Vec<String>,
    pub(crate) copy: bool,
}

/// Where the instance at `path` went, or was where `back`, by the closest of
/// `placed` around it.
fn followed(placed: &[&Placed], path: &[String], back: bool) -> Option<Vec<String>> {
    let sides = placed.iter().filter_map(|placed| {
        let from = placed.from.as_ref()?;
        Some(if back {
            (&placed.to, from)
        } else {
            (from, &placed.to)
        })
    });
    let around = sides.filter(|(side, _)| path.starts_with(side));
    let (side, other) = around.max_by_key(|(side, _)| side.len())?;
    Some([other, &path[side.len()..]].concat())
}

/// A script read for the instances its expressions name.
struct Reader<'a> {
    source: &'a str,
    words: Vec<(Word<'a>, usize, Range<usize>)>,
    script: &'a [String],
    locals: HashMap<String, Target>,
    /// The word the value of each local begins with, and whether it is one of
    /// the whole script.
    values: HashMap<String, (usize, bool)>,
}

impl<'a> Reader<'a> {
    fn new(source: &'a str, script: &'a [String]) -> Self {
        Self {
            source,
            words: words(source),
            script,
            locals: HashMap::new(),
            values: HashMap::new(),
        }
    }

    fn sign(&self, at: usize, sign: &str) -> bool {
        matches!(self.words.get(at), Some((Word::Sign(word), ..)) if *word == sign)
    }

    fn name(&self, at: usize) -> Option<&str> {
        match self.words.get(at) {
            Some((Word::Name(name), ..)) => Some(name),
            _ => None,
        }
    }

    fn text(&self, at: usize) -> Option<&str> {
        match self.words.get(at) {
            Some((Word::Text(text), ..)) => Some(text),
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
    fn instance(&self, at: usize) -> (Target, usize) {
        self.steps(at).pop().unwrap_or_else(|| (unknown(), at))
    }

    /// The instances on the way through the expression at `at`, each with the
    /// word after what names it.
    fn steps(&self, mut at: usize) -> Vec<(Target, usize)> {
        let mut target = match self.name(at) {
            Some("script") => Target::At(self.script.to_vec()),
            Some("game") => Target::At(Vec::new()),
            Some("workspace") => Target::At(vec!["Workspace".into()]),
            Some(name) => self.locals.get(name).cloned().unwrap_or_else(unknown),
            None if self.sign(at, "(") => self.instance(at + 1).0,
            None => return Vec::new(),
        };
        at = match self.sign(at, "(") {
            true => self.closed(at),
            false => at + 1,
        };
        let mut steps = Vec::new();
        loop {
            steps.push((target.clone(), at));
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
                return steps;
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
            || [".", ":", "function"].iter().any(|sign| before(sign))
            || at > 0 && self.declares(at - 1)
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

    /// The module the `require` at `at` names and the word its path begins with,
    /// none where nothing calls it. `pcall(require, PATH)` and its like call it
    /// with their last argument.
    fn required(&self, at: usize) -> Option<(Target, usize)> {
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
        if let Some(text) = self.text(path) {
            return Some((self.by_text(text), path));
        }
        if !called
            || matches!(self.words.get(path), Some((Word::Sign(word), ..)) if word.starts_with(|first: char| first.is_ascii_digit()))
        {
            return None;
        }
        let (target, end) = self.instance(path);
        let whole = [")", "::", "or"].iter().any(|sign| self.sign(end, sign));
        let target = if whole { target.in_place() } else { unknown() };
        Some((target, path))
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

    fn declares(&self, at: usize) -> bool {
        self.sign(at, "local") || self.name(at) == Some("const")
    }

    /// The name of the local the word at `at` begins, and the word its value
    /// begins with.
    fn local(&self, at: usize) -> Option<(String, Option<usize>)> {
        let name = self.name(at + 1).filter(|_| self.declares(at))?;
        let mut value = at + 2;
        if self.sign(value, ":") {
            value += (value..self.words.len())
                .take_while(|&at| !self.sign(at, "=") && !self.declares(at))
                .count();
        }
        let is_given = self.sign(value, "=");
        Some((name.to_string(), is_given.then_some(value + 1)))
    }

    /// Learns the local, loop variable or parameters the word at `at` begins.
    fn learn(&mut self, at: usize) {
        if let Some((name, value)) = self.local(at) {
            let target = value.map_or_else(unknown, |value| self.instance(value).0);
            let start = self.words[at].2.start;
            let is_whole = start == 0 || self.source[..start].ends_with('\n');
            match value {
                Some(value) => _ = self.values.insert(name.clone(), (value, is_whole)),
                None => _ = self.values.remove(&name),
            }
            self.locals.insert(name, target);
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

/// `names` as steps below an instance: `.Shop["Old kit"]`, or with `waits`
/// `:WaitForChild("Shop")`.
fn steps_to(names: &[String], waits: bool) -> String {
    let step = |name: &String| {
        let mut letters = name.chars();
        let plain = letters.next().is_some_and(|first| !first.is_ascii_digit())
            && name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            && ![
                "and", "do", "end", "for", "function", "if", "in", "local", "nil", "not", "or",
                "repeat", "return", "then", "Parent", "Name", "Changed",
            ]
            .contains(&name.as_str());
        match waits {
            true => format!(":WaitForChild({})", json!(name)),
            false if plain => format!(".{name}"),
            false => format!("[{}]", json!(name)),
        }
    };
    names.iter().map(step).collect()
}

pub(super) fn from_service(names: &[String], waits: bool) -> String {
    let service = json!(names[0]);
    format!("game:GetService({service}){}", steps_to(&names[1..], waits))
}

/// A text in place of the bytes of a script.
pub(super) type Edit = (Range<usize>, String);

impl Reader<'_> {
    /// What the expression at `at` begins with, past the locals it goes through.
    fn root(&self, at: usize) -> Option<&str> {
        let first = (at..).find(|&at| !self.sign(at, "("))?;
        let name = self.name(first)?;
        match self.values.get(name) {
            Some(&(value, _)) if value < at => self.root(value),
            _ => Some(name),
        }
    }

    /// The expression for the instance at `wanted` in place of the one at `at`,
    /// written as that one is.
    fn written(&self, at: usize, wanted: &[String], waits: bool) -> Option<String> {
        let is_near = self.root(at) == Some("script");
        let near = is_near
            .then(|| self.way_from_script(wanted, waits))
            .flatten();
        near.or_else(|| self.way_from_top(wanted, waits))
    }

    /// The way from the script to an instance of its service.
    fn way_from_script(&self, wanted: &[String], waits: bool) -> Option<String> {
        let script = self.script;
        (script.first() == wanted.first()).then(|| {
            let shared = script.iter().zip(wanted).take_while(|(a, b)| a == b);
            let shared = shared.count();
            let up = ".Parent".repeat(script.len() - shared);
            format!("script{up}{}", steps_to(&wanted[shared..], waits))
        })
    }

    /// The way to an instance from the nearest local above it, or its service.
    fn way_from_top(&self, wanted: &[String], waits: bool) -> Option<String> {
        let copied = COPIED.iter().any(|(_, place)| place[0] == wanted[0]);
        let locals = self.values.iter().filter(|(_, (_, whole))| *whole);
        let local = locals
            .filter_map(|(name, (value, _))| {
                let target = self.locals.get(name)?;
                let place = target.place()?;
                let of_player = target
                    .names()
                    .get(1)
                    .is_some_and(|name| name == "LocalPlayer");
                let is_there = !copied || of_player || self.root(*value) == Some("script");
                (!place.is_empty() && wanted.starts_with(&place) && is_there)
                    .then_some((place.len(), name))
            })
            .max();
        match local {
            Some((known, name)) => Some(format!("{name}{}", steps_to(&wanted[known..], waits))),
            None if copied => None,
            None => Some(from_service(wanted, waits)),
        }
    }

    /// The text of a `require` that names the module at `wanted` as `text` does.
    fn text_to(&self, text: &str, wanted: &[String]) -> Option<String> {
        let script = self.script;
        let folder = &script[..script.len() - 1];
        if text.starts_with("@game") || folder.first() != wanted.first() {
            let copied = COPIED.iter().any(|(_, place)| place[0] == wanted[0]);
            return (!copied).then(|| format!("@game/{}", wanted.join("/")));
        }
        if let Some(below) = wanted.strip_prefix(script) {
            return Some(format!("@self/{}", below.join("/")));
        }
        let shared = folder.iter().zip(wanted).take_while(|(a, b)| a == b);
        let shared = shared.count();
        let up = match folder.len() - shared {
            0 => "./".to_string(),
            up => "../".repeat(up),
        };
        Some(format!("{up}{}", wanted[shared..].join("/")))
    }

    /// The edit that leads the expression at `at` where `follow` says that what
    /// it named for `old` is now, with that place. None where it leads there.
    /// `is_goal` tells which of the instances it goes through that may be.
    fn led(
        &self,
        old: &Reader,
        at: usize,
        is_goal: impl Fn(&[String]) -> bool,
        follow: impl Fn(&[String], Option<&[String]>) -> Option<Vec<String>>,
    ) -> Option<(Edit, Vec<String>)> {
        let bytes = |at: usize| self.words[at].2.clone();
        if let Some(text) = self.text(at) {
            let now = self.by_text(text).place();
            let wanted = follow(&old.by_text(text).place()?, now.as_deref())?;
            let quote = &self.source[bytes(at).start..][..1];
            let text = self.text_to(text, &wanted)?;
            return Some(((bytes(at), format!("{quote}{text}{quote}")), wanted));
        }
        let (was, now) = (old.steps(at), self.steps(at));
        let place = |step: &(Target, usize)| step.0.place();
        let goal = was
            .iter()
            .rposition(|step| place(step).is_some_and(|place| is_goal(&place)))?;
        let wanted = follow(&place(&was[goal])?, place(now.get(goal)?).as_deref())?;
        let end = bytes(now[goal].1 - 1).end;
        let kept = now[..goal].iter().rev().find_map(|step| {
            let place = place(step)?;
            let above = wanted.starts_with(&place) && place.len() < wanted.len();
            (above).then_some((place.len(), bytes(step.1 - 1).end))
        });
        let start = kept.map_or(bytes(at).start, |(_, start)| start);
        let replaced = &self.source[start..end];
        let waits = replaced.contains("WaitForChild");
        let text = match kept {
            Some((0, _)) if replaced.contains("GetService") => {
                let service = format!(":GetService({})", json!(wanted[0]));
                service + &steps_to(&wanted[1..], waits)
            }
            Some((known, _)) => steps_to(&wanted[known..], waits),
            None => self.written(at, &wanted, waits)?,
        };
        Some(((start..end, text), wanted))
    }
}

/// The edits that lead the requires of the script now at `now`, and the folders
/// it passes on whole, to where the `placed` instances are. A local they go
/// through is rewritten where it names such an instance itself. `stands` tells
/// of a path whether there is an instance.
fn followed_edits(
    source: &str,
    now: &[String],
    placed: &[&Placed],
    stands: &dyn Fn(&[String]) -> bool,
) -> Vec<Edit> {
    let was = followed(placed, now, true);
    let is_copy = placed.iter().any(|placed| placed.copy);
    let was = was.as_deref().unwrap_or(now);
    let (found, folders) = requires(source, was);
    let paths = found.iter().chain(&folders).map(|found| found.path);
    let paths = paths.collect::<HashSet<_>>();
    let mut old = Reader::new(source, was);
    let (mut behind, mut bases) = (HashSet::new(), HashMap::new());
    for at in 0..old.words.len() {
        let base = |reader: &Reader, at: usize| {
            let first = (at..).find(|&at| !reader.sign(at, "("))?;
            Some(reader.values.get(reader.name(first)?)?.0)
        };
        if let Some((_, Some(value))) = old.local(at) {
            bases.insert(value, base(&old, value));
        }
        old.learn(at);
        let mut value = base(&old, at).filter(|_| paths.contains(&at));
        while let Some(at) = value.filter(|at| behind.insert(*at)) {
            value = bases.get(&at).copied().flatten();
        }
    }
    let follow = |itself: bool| {
        move |was: &[String], now: Option<&[String]>| {
            let moved = followed(placed, was, false).filter(|_| !is_copy);
            let wanted = match itself {
                true => moved.filter(|moved| moved != was)?,
                false => moved.unwrap_or_else(|| was.to_vec()),
            };
            let is_right = now == Some(&wanted) || is_copy && now.is_some_and(stands);
            (!is_right && stands(&wanted)).then_some(wanted)
        }
    };
    let is_goal = |place: &[String]| place.len() > 1;
    let (mut old, mut new) = (Reader::new(source, was), Reader::new(source, now));
    let mut edits = Vec::<Edit>::new();
    for at in 0..new.words.len() {
        let local = new.local(at);
        let value = local.as_ref().and_then(|(_, value)| *value);
        let led = value.filter(|value| behind.contains(value));
        let led = led.and_then(|value| new.led(&old, value, is_goal, follow(true)));
        old.learn(at);
        new.learn(at);
        if let (Some((edit, place)), Some((name, _))) = (led, local) {
            new.locals.insert(name, Target::At(place));
            edits.push(edit);
        }
        if paths.contains(&at) {
            edits.extend(
                new.led(&old, at, is_goal, follow(false))
                    .map(|(edit, _)| edit),
            );
        }
    }
    edits
}

/// `source` with its `followed_edits`, where it has any.
fn rewritten(
    source: &str,
    now: &[String],
    placed: &[&Placed],
    stands: &dyn Fn(&[String]) -> bool,
) -> Option<String> {
    let edits = followed_edits(source, now, placed, stands);
    let mut text = source.to_string();
    for (range, with) in edits.iter().rev() {
        text.replace_range(range.clone(), with);
    }
    (!edits.is_empty()).then_some(text)
}

/// The edits that make what the script at `was` reaches from its own place
/// lead there from the place `now`.
pub(super) fn edits_for_place(
    source: &str,
    was: &[String],
    now: &[String],
    stands: &dyn Fn(&[String]) -> bool,
) -> Vec<Edit> {
    let paths = requires(source, was).0;
    let paths = paths.iter().map(|found| found.path).collect::<HashSet<_>>();
    let follow = |was: &[String], now: Option<&[String]>| {
        (now != Some(was) && stands(was)).then(|| was.to_vec())
    };
    let (mut old, mut new) = (Reader::new(source, was), Reader::new(source, now));
    let mut edits = Vec::<Edit>::new();
    for at in 0..new.words.len() {
        let local = new.local(at);
        old.learn(at);
        new.learn(at);
        let is_own = |at: usize| new.name(at) == Some("script");
        let value = local.as_ref().and_then(|(_, value)| *value);
        let at = value.filter(|at| is_own(*at)).unwrap_or(at);
        let is_text = paths.contains(&at) && new.text(at).is_some();
        if !is_own(at) && !is_text {
            continue;
        }
        let Some((edit, place)) = new.led(&old, at, stands, follow) else {
            continue;
        };
        if let Some((name, _)) = local {
            new.locals.insert(name, Target::At(place));
        }
        if edits
            .last()
            .is_none_or(|(before, _)| before.end <= edit.0.start)
        {
            edits.push(edit);
        }
    }
    edits
}

/// The bytes where the script at `script` names the module at `wanted` for a
/// `require`.
pub(super) fn required_at(source: &str, script: &[String], wanted: &[String]) -> Vec<usize> {
    let words = words(source);
    let found = requires(source, script).0.into_iter();
    let found = found.filter(|found| found.target.place().is_some_and(|place| place == wanted));
    found.map(|found| words[found.path].2.start).collect()
}

/// A script of the project with the modules it requires.
pub(super) struct Linked {
    pub(super) path: Vec<String>,
    pub(super) file: String,
    pub(super) text: String,
    pub(super) module: bool,
    /// The byte where a `require` names a module, and that one's place among
    /// the scripts.
    pub(super) required: Vec<(usize, usize)>,
}

/// The project's scripts that have a file.
pub(super) fn linked(root: &Path, map: &SourcemapNode) -> Vec<Linked> {
    let scripts = Scripts::of(map, |script| script.file.is_some());
    let read = scripts.par_iter().map(|script| {
        let file = script.file.clone().unwrap_or_default();
        let text = read_script(&root.join(&file), "script-grep").unwrap_or_default();
        let requires = match text.contains("require") {
            true => requires(&text, &script.path).0,
            false => Vec::new(),
        };
        let words = if requires.is_empty() {
            Vec::new()
        } else {
            words(&text)
        };
        let required = requires.iter().filter_map(|found| {
            let module = *found.target.found(&scripts).first()?;
            Some((words[found.path].2.start, scripts.place(module)?))
        });
        Linked {
            path: script.path.clone(),
            file,
            required: required.collect(),
            text,
            module: script.module,
        }
    });
    read.collect()
}

/// The names of the instance that the expression at these bytes leads to, as
/// far as the script tells.
pub(super) fn named_at(
    source: &str,
    script: &[String],
    expression: &Range<usize>,
) -> Option<Vec<String>> {
    let mut reader = Reader::new(source, script);
    let mut words = reader.words.iter();
    let place = words.position(|(_, _, bytes)| bytes.start == expression.start)?;
    (0..place).for_each(|at| reader.learn(at));
    let steps = reader.steps(place);
    let ends = |next: usize| reader.words[next - 1].2.end;
    let mut whole = steps.iter();
    let (target, _) = whole.find(|(_, next)| ends(*next) == expression.end)?;
    let names = target.names().iter().filter(|name| *name != ANY);
    Some(names.cloned().collect::<Vec<_>>()).filter(|names| !names.is_empty())
}

/// The circle in which the module at `path` would require itself once the
/// scripts at these paths have these texts.
pub(super) fn circle_with(
    root: &Path,
    map: &SourcemapNode,
    path: &[String],
    texts: [(&[String], &str); 2],
) -> Option<String> {
    let mut read = Requires::read(root, map);
    for (path, text) in texts {
        let at = read.scripts.iter().position(|script| script.path == path)?;
        read.read.retain(|read| read.script != at);
        let new = Reading::of(at, &read.scripts[at], text.to_string());
        read.read.extend(new);
    }
    read.circle(path).map(|names| names.join(" > "))
}

/// How the script at `script` can name the instance at `wanted` from the byte
/// `before` on: from a local for its parent, from the script itself, or from
/// the nearest local or service.
pub(super) fn way_to(source: &str, before: usize, script: &[String], wanted: &[String]) -> String {
    let mut reader = Reader::new(source, script);
    let learned = reader
        .words
        .partition_point(|(_, _, bytes)| bytes.start < before);
    (0..learned).for_each(|at| reader.learn(at));
    let waits = source.contains(":WaitForChild(") && !source.contains("require(script.");
    let parent = &wanted[..wanted.len() - 1];
    let has_parent = reader.values.iter().any(|(name, (_, whole))| {
        *whole && reader.locals.get(name).and_then(Target::place).as_deref() == Some(parent)
    });
    let near = (!has_parent || parent.len() == 1).then(|| reader.way_from_script(wanted, waits));
    let way = near
        .flatten()
        .or_else(|| reader.way_from_top(wanted, waits));
    way.unwrap_or_else(|| {
        let held = COPIED.iter().find_map(|(held, place)| {
            let (above, below) = wanted.split_at_checked(place.len())?;
            (above == *place).then(|| [&[held.to_string()], below].concat())
        });
        match held {
            Some(held) => format!(
                "game:GetService(\"Players\").LocalPlayer{}",
                steps_to(&held, true)
            ),
            None => from_service(wanted, waits),
        }
    })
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

    /// Where the files hold what this names in full.
    fn place(&self) -> Option<Vec<String>> {
        let Self::At(names) = self else {
            return None;
        };
        if self.is_computed() {
            return None;
        }
        if names.get(1).is_none_or(|name| name != "LocalPlayer") {
            return Some(names.clone());
        }
        let held = names.get(2)?;
        let (_, place) = COPIED.iter().find(|(name, _)| name == held)?;
        let place = place.iter().map(|name| name.to_string());
        Some(place.chain(names[3..].iter().cloned()).collect())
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
    fn found<'a>(&self, scripts: &'a Scripts) -> Vec<&'a Script> {
        let is_named = |script: &&Script| self.names_path(&script.path, |name, part| name == part);
        match self {
            Self::At(names) | Self::Ending(names) => match names.last() {
                Some(last) if last != ANY => scripts.named(last).filter(is_named).collect(),
                Some(_) => scripts.iter().filter(is_named).collect(),
                None => Vec::new(),
            },
            Self::Called(names) => {
                let named = names.iter().filter_map(|name| scripts.named.get(name));
                let named = named.flatten().copied().collect::<BTreeSet<_>>();
                named.into_iter().map(|at| &scripts.all[at]).collect()
            }
            Self::Below(_) => scripts.iter().filter(is_named).collect(),
        }
    }

    /// The scripts this names; where none is there, those of that name, which
    /// a running game may have put there.
    fn meant<'a>(&self, scripts: &'a Scripts) -> Vec<&'a Script> {
        let found = self.found(scripts);
        match self {
            Self::At(names) | Self::Ending(names) if found.is_empty() && !self.is_computed() => {
                let last = names.last().into_iter();
                last.flat_map(|last| scripts.named(last)).collect()
            }
            _ => found,
        }
    }
}

/// The requires of a script, and the folders it passes on whole.
fn requires(source: &str, script: &[String]) -> (Vec<Require>, Vec<Require>) {
    let mut reader = Reader::new(source, script);
    let (mut found, mut folders) = (Vec::new(), Vec::new());
    for at in 0..reader.words.len() {
        reader.learn(at);
        let line = reader.words[at].1;
        if reader.name(at) == Some("require")
            && let Some((target, path)) = reader.required(at)
        {
            found.push(Require { line, target, path });
        } else if let Some(target) = reader.folder(at) {
            let path = at;
            folders.push(Require { line, target, path });
        }
    }
    (found, folders)
}

/// Scripts of the project in the order of its tree.
struct Scripts {
    all: Vec<Script>,
    /// Where those of each name are.
    named: HashMap<String, Vec<usize>>,
}

impl std::ops::Deref for Scripts {
    type Target = [Script];

    fn deref(&self) -> &[Script] {
        &self.all
    }
}

impl Scripts {
    fn of(map: &SourcemapNode, takes: impl Fn(&Script) -> bool) -> Self {
        let mut all = Vec::new();
        add_scripts(map, &mut Vec::new(), &mut all);
        all.retain(takes);
        let mut named = HashMap::<String, Vec<usize>>::new();
        for (at, script) in all.iter().enumerate() {
            let name = script.path.last().cloned().unwrap_or_default();
            named.entry(name).or_default().push(at);
        }
        Self { all, named }
    }

    fn named(&self, name: &str) -> impl Iterator<Item = &Script> {
        self.named
            .get(name)
            .into_iter()
            .flatten()
            .map(|at| &self.all[*at])
    }

    fn place(&self, script: &Script) -> Option<usize> {
        let named = self.named.get(script.path.last()?)?;
        let mut named = named.iter().copied();
        named.find(|at| std::ptr::eq(&raw const self.all[*at], script))
    }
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

/// The project's scripts, those that require something, and the services the
/// files hold.
struct Requires {
    scripts: Scripts,
    read: Vec<Reading>,
    services: Vec<String>,
}

impl Reading {
    fn of(at: usize, script: &Script, source: String) -> Option<Self> {
        let found = source.contains("require");
        let (requires, folders) = found.then(|| requires(&source, &script.path))?;
        (!requires.is_empty()).then_some(Self {
            script: at,
            source,
            requires,
            folders,
        })
    }
}

impl Requires {
    fn read(root: &Path, map: &SourcemapNode) -> Self {
        let scripts = Scripts::of(map, |_| true);
        let read = scripts
            .par_iter()
            .enumerate()
            .filter_map(|(at, script)| {
                let file = root.join(script.file.as_ref()?);
                let source = read_script(&file, "script-grep").ok()?;
                Reading::of(at, script, source)
            })
            .collect();
        Self {
            read,
            ..Self::of_scripts(map, scripts)
        }
    }

    /// The way the requires lead from the module at `path` back to it.
    fn circle(&self, path: &[String]) -> Option<Vec<&str>> {
        let start = self.scripts.iter().position(|script| script.path == path)?;
        let (mut open, mut from) = (vec![start], HashMap::new());
        while let Some(at) = open.pop() {
            let read = self.read.iter().find(|read| read.script == at);
            let requires = read.into_iter().flat_map(|read| &read.requires);
            for script in requires.flat_map(|require| require.target.found(&self.scripts)) {
                let next = self.scripts.place(script)?;
                if next == start {
                    let mut way = vec![start, at];
                    while way.last() != Some(&start) {
                        way.push(*from.get(way.last()?)?);
                    }
                    let names = way
                        .iter()
                        .rev()
                        .filter_map(|at| self.scripts[*at].path.last());
                    return Some(names.map(String::as_str).collect());
                }
                if let std::collections::hash_map::Entry::Vacant(free) = from.entry(next) {
                    free.insert(at);
                    open.push(next);
                }
            }
        }
        None
    }

    fn of_scripts(map: &SourcemapNode, scripts: Scripts) -> Self {
        let services = map.children.iter().map(|service| service.name.clone());
        let services = services.collect();
        Self {
            scripts,
            read: Vec::new(),
            services,
        }
    }

    /// Whether this names a place of the files in full where no module is.
    fn leads_nowhere(&self, target: &Target) -> bool {
        let is_whole = matches!(target, Target::At(names) if names.len() > 1);
        is_whole
            && !target.is_computed()
            && self.services.contains(&target.names()[0])
            && !target
                .found(&self.scripts)
                .iter()
                .any(|script| script.module)
    }

    /// Writes the scripts anew whose requires a move or a new name led astray,
    /// and returns the lines that changed and the files.
    fn rewrite(
        &mut self,
        loaded: &config::LoadedProject,
        map: &SourcemapNode,
        placed: &[Placed],
    ) -> anyhow::Result<(Vec<String>, Vec<PathBuf>)> {
        let stands = |path: &[String]| stands_at(map, path);
        // A path that a sibling of the old name still has says nothing.
        let taken =
            |from: &Vec<String>| stands(from) && !placed.iter().any(|placed| placed.to == *from);
        let followed = placed.iter().filter(|placed| {
            let from = placed.from.as_ref();
            from.is_some_and(|from| *from != placed.to && (placed.copy || !taken(from)))
        });
        let followed = followed.collect::<Vec<_>>();
        let names = followed
            .iter()
            .filter_map(|placed| placed.from.as_ref()?.last());
        let names = names.collect::<HashSet<_>>();
        let rewritten = self.read.par_iter().enumerate().filter_map(|(at, read)| {
            let path = &self.scripts[read.script].path;
            let around = |placed: &&&Placed| path.starts_with(&placed.to);
            let of_script = followed
                .iter()
                .filter(|placed| !placed.copy || around(placed));
            let of_script = of_script.copied().collect::<Vec<_>>();
            let named = names.iter().any(|name| read.source.contains(name.as_str()));
            (named || of_script.iter().any(|placed| around(&placed)))
                .then(|| rewritten(&read.source, path, &of_script, &stands))
                .flatten()
                .map(|source| (at, source))
        });
        let rewritten = rewritten.collect::<Vec<_>>();
        let (mut lines, mut writes) = (Vec::new(), BTreeMap::new());
        for (at, source) in rewritten {
            let script = self.read[at].script;
            let name = self.scripts[script].file.clone().unwrap_or_default();
            let file = loaded.root.join(&name);
            if refuse_read_only_copy(loaded, &file).is_err() {
                continue;
            }
            let texts = self.read[at].source.lines().zip(source.lines());
            let texts = texts.enumerate().filter(|(_, (was, now))| was != now);
            lines.extend(texts.map(|(at, (_, now))| format!("{name}:{}: {}", at + 1, now.trim())));
            writes.insert(file, source.clone().into_bytes());
            if let Some(read) = Reading::of(script, &self.scripts[script], source) {
                self.read[at] = read;
            }
        }
        if !writes.is_empty() {
            let _editing = crate::system::project_access::edit_scripts(&loaded.root)?;
            crate::bytecode::apply_file_mutations(&writes, &[])?;
        }
        Ok((lines, writes.into_keys().collect()))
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
                .map(|found| (found.line, self.leads_nowhere(&found.target)))
                .collect::<Vec<_>>();
            found.dedup();
            if !found.is_empty() {
                let hits = found.iter().map(|(line, leads_nowhere)| {
                    let mut hit = json!({ "line": line, "text": lines[line - 1] });
                    if *leads_nowhere {
                        hit["mark"] = json!("leads to no module");
                    }
                    hit
                });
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
        None => read.of_none(&mapping, |script| {
            let file = script.file.as_deref().unwrap_or_default();
            scope.holds(file) && !left_out(file)
        })?,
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
    /// one of them. One that only a variable's name can lead to, as in
    /// `require(Services[name])`, is required where a script has its name.
    fn of_none(
        &self,
        mapping: &ScriptMapping,
        searched: impl Fn(&Script) -> bool,
    ) -> Result<Value, Failure> {
        let requires = || self.read.iter().flat_map(|read| &read.requires);
        let (by_name, by_path) = requires().partition::<Vec<_>, _>(|require| {
            (require.target.names().last()).is_some_and(|name| name == ANY)
        });
        let meant = |requires: Vec<&Require>| {
            let meant = requires.into_iter();
            let meant = meant.flat_map(|require| require.target.meant(&self.scripts));
            meant.map(std::ptr::from_ref).collect::<HashSet<_>>()
        };
        let (mut required, mut by_name) = (meant(by_path), meant(by_name));
        by_name.retain(|script| !required.contains(script));
        if !by_name.is_empty() {
            let texts = mapping.texts(|_| true)?;
            let named = |script: &&Script| {
                let name = script.path.last().map_or("", String::as_str);
                let mut texts = texts.iter();
                texts.any(|(file, text)| {
                    script.file.as_ref() != Some(file) && word_at(text, name).next().is_some()
                })
            };
            let modules = self.scripts.iter();
            let modules = modules.filter(|script| by_name.contains(&std::ptr::from_ref(*script)));
            required.extend(modules.filter(named).map(std::ptr::from_ref));
        }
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
        let results = unused.iter().map(|script| {
            let place = script.path.join(".");
            let mut row = json!({ "path": script.file.as_ref().unwrap_or(&place) });
            let below = self.scripts.iter().filter(|below| {
                below.path.len() > script.path.len() && below.path.starts_with(&script.path)
            });
            let mut below = below.filter(|below| required.contains(&std::ptr::from_ref(*below)));
            if let Some(below) = below.next() {
                let below = below.path[script.path.len()..].join(".");
                row["mark"] = json!(format!("{below} in it is required"));
            } else if by_name.contains(&std::ptr::from_ref(*script)) {
                row["mark"] =
                    json!("only a name in a variable could load it, and no script has its name");
            }
            row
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
        Ok(result)
    }
}

fn hits(results: &[Value]) -> usize {
    let hits = results
        .iter()
        .filter_map(|result| result["hits"].as_array());
    hits.map(Vec::len).sum()
}

/// Where an edit's result says that it put an instance, with the path it came
/// `from`, which the answer does without.
pub(crate) fn placed_path(result: &mut Value, copy: bool) -> Vec<Placed> {
    let from = result.as_object_mut().and_then(|held| held.remove("from"));
    let from = from.and_then(|from| serde_json::from_value(from).ok());
    let to = serde_json::from_value(result["pathSegments"].clone());
    to.into_iter()
        .map(|to| Placed {
            from: from.clone(),
            to,
            copy,
        })
        .collect()
}

/// Leads the requires on to where a change of the files put the `placed`
/// instances, in the open place too where it `pushes`, and adds to its result
/// what it did to them. `rewrittenRequires` are the lines that changed.
/// `brokenRequires` are those that name no module now: of a script the change
/// took from its place, and of a script it put elsewhere. `sameName` tells of
/// a sibling with the same name and `ambiguousRequires` lists the requires
/// that may mean either.
pub(crate) fn note_requires(
    result: &mut Value,
    placed: &[Placed],
    pushes: bool,
) -> anyhow::Result<()> {
    let changed = result["changedPaths"].as_array().into_iter().flatten();
    let changed = changed
        .filter_map(Value::as_str)
        .map(PathBuf::from)
        .filter(|path| has_script_extension(path))
        .collect::<Vec<_>>();
    if changed.is_empty() || placed.is_empty() && changed.iter().all(|path| path.exists()) {
        return Ok(());
    }
    let Some(loaded) = config::try_load_project(None, changed[0].parent())
        .ok()
        .flatten()
    else {
        return Ok(());
    };
    let Some((told, rewritten)) = changes_to_requires(&loaded, &changed, placed)? else {
        return Ok(());
    };
    for (key, lines) in told {
        if !lines.is_empty() {
            result[key] = json!(lines);
        }
    }
    if rewritten.is_empty() {
        return Ok(());
    }
    if pushes && result["push"]["pushed"] != false {
        let push = super::script_edit::push_files(&loaded.root, &rewritten)
            .unwrap_or_else(|error| json!({"pushed": false, "error": format!("{error:#}")}));
        if push["verified"] != true && push["reason"] != "liveSync" {
            result["verified"] = json!(false);
            result["requiresPush"] = push;
        }
    }
    Ok(())
}

/// A script as an edit or a check finds it, and its text `before` the edit.
pub(crate) struct Written<'a> {
    pub(crate) file: &'a Path,
    pub(crate) before: Option<&'a str>,
    pub(crate) now: &'a str,
    /// Its globals, where they are known.
    pub(crate) globals: Option<&'a Globals>,
}

/// What scripts name that is not there, by the key an answer lists it under:
/// the requires that lead to no module, and the names defined nowhere. What a
/// script named before the edit too is left out.
pub(crate) fn astray(
    loaded: &config::LoadedProject,
    scripts: &[Written],
) -> Vec<(&'static str, Vec<String>)> {
    astray_in(loaded, scripts, None)
}

/// `astray` of scripts laid over the project: `laid` has its instances before
/// and with them. A require that led nowhere before is left out.
pub(super) fn astray_in(
    loaded: &config::LoadedProject,
    scripts: &[Written],
    laid: Option<[&SourcemapNode; 2]>,
) -> Vec<(&'static str, Vec<String>)> {
    let source = loaded.root.join(&loaded.project.source_root);
    let mapping = ScriptMapping::new(&loaded.root, &source);
    let place = |file: &Path| service_path(&source, file);
    // The files tell of most modules without the stores.
    let filed = OnceCell::<Vec<Vec<String>>>::new();
    let is_filed = |target: &Target| {
        let filed = filed.get_or_init(|| {
            let files = script_files(&source);
            let places = files.par_iter().filter_map(|file| place(file));
            let modules = places.filter(|spec| spec.class_name == "ModuleScript");
            modules.map(|spec| spec.path_segments).collect()
        });
        let mut filed = filed.iter();
        filed.any(|path| target.names_path(path, is_filed_as))
    };
    let read = scripts.par_iter().map(|script| {
        let path = place(script.file).map(|spec| spec.path_segments);
        let of = |source: &str| match &path {
            Some(path) if source.contains("require") => requires(source, path).0,
            _ => Vec::new(),
        };
        let before = script.before.map(&of).unwrap_or_default();
        let mut found = of(script.now);
        if laid.is_none() {
            found.retain(|now| before.iter().all(|before| before.target != now.target));
        } else if script.before == Some(script.now) {
            return (found, Vec::new());
        }
        let before = script
            .before
            .map(|before| undefined(&script.file.to_string_lossy(), before));
        let before = before.unwrap_or_default();
        let path = script.file.to_string_lossy();
        let mut names = undefined_among(&path, script.now, script.globals);
        names.retain(|(name, _)| before.iter().all(|(before, _)| before != name));
        (found, names)
    });
    let read = read.collect::<Vec<_>>();
    let map = OnceCell::new();
    let of_map = |map| Requires::of_scripts(map, Scripts::of(map, |_| true));
    let laid = laid.map(|both| both.map(of_map));
    let leads_nowhere = |target: &Target| {
        let is_whole = matches!(target, Target::At(names) if names.len() > 1);
        if !is_whole || target.is_computed() {
            return false;
        }
        if let Some([before, now]) = &laid {
            return now.leads_nowhere(target) && !before.leads_nowhere(target);
        }
        if is_filed(target) {
            return false;
        }
        // Once the map is there, it tells of the mapped files as well.
        if map.get().is_none() && mapping.has_module_at(&target.names().join(".")) {
            return false;
        }
        let map = map.get_or_init(|| {
            let built = mapping.built().ok();
            built.map(of_map)
        });
        map.as_ref().is_some_and(|map| map.leads_nowhere(target))
    };
    let at_line = |file: &str, text: &str, line: usize| {
        let text = text.lines().nth(line - 1).unwrap_or_default();
        format!("{file}:{line}: {}", text.trim())
    };
    let (mut broken, mut names) = (Vec::new(), Vec::new());
    for (script, (requires, undefined)) in scripts.iter().zip(read) {
        let file = relative(&loaded.root, script.file);
        let astray = requires.iter().filter(|found| leads_nowhere(&found.target));
        broken.extend(astray.map(|found| at_line(&file, script.now, found.line)));
        names.extend(undefined.into_iter().map(|(name, lines)| {
            let lines = lines.iter().map(usize::to_string).collect::<Vec<_>>();
            format!("{file}:{}: {name}", lines.join(","))
        }));
    }
    let chunks = checks::chunks(&loaded.root);
    let mut checks = match laid {
        Some(_) => Vec::new(),
        None => calls_of_none(&mapping, &chunks, &[], |file| told_file(&loaded.root, file)),
    };
    for chunk in &chunks {
        let (found, _) = requires(&chunk.text, &["ServerScriptService".into(), "".into()]);
        let astray = found.iter().filter(|found| leads_nowhere(&found.target));
        let file = told_file(&loaded.root, &chunk.file);
        checks.extend(astray.map(|found| at_line(&file, &chunk.text, found.line)));
    }
    let told = [
        ("brokenRequires", broken),
        ("undefinedNames", names),
        ("brokenChecks", checks),
    ];
    let told = told.into_iter().filter(|(_, lines)| !lines.is_empty());
    told.map(|(key, lines)| (key, first_lines(lines, &[])))
        .collect()
}

/// A file of a kept check, which can stand above the folder of the place.
pub(super) fn told_file(project: &Path, file: &Path) -> String {
    let project = canonical_path(project).unwrap_or_default();
    let around = checks::root(&project).unwrap_or_default();
    relative(&around, Path::new(&relative(&project, file)))
}

/// Where a script file stands in the place by its folders alone.
pub(super) fn service_path(source: &Path, file: &Path) -> Option<EditorSourcePathSpec> {
    let service = file.strip_prefix(source).ok()?.iter().next()?.to_str()?;
    crate::editor::paths::infer_editor_source_path_spec(source, service, file)
}

/// The lines of Luau that runs in the game where a `require` leads to no module.
pub(super) fn required_nowhere(map: &SourcemapNode, text: &str) -> Vec<usize> {
    let (found, _) = requires(text, &["ServerScriptService".into(), "".into()]);
    if found.is_empty() {
        return Vec::new();
    }
    let scripts = Requires::of_scripts(map, Scripts::of(map, |_| true));
    let astray = found
        .iter()
        .filter(|found| scripts.leads_nowhere(&found.target));
    astray.map(|found| found.line).collect()
}

/// The lines of Luau that runs in the game which call a function of a module by
/// a name that no script of the project and none of `texts` has.
pub(super) fn calls_of_none(
    mapping: &ScriptMapping,
    chunks: &[Chunk],
    texts: &[&str],
    told: impl Fn(&Path) -> String,
) -> Vec<String> {
    static MODULE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(\w+)\s*(?::[^=\n]+)?=\s*require\b").unwrap());
    static CALL: LazyLock<Regex> = LazyLock::new(|| {
        let required = r"require\s*\([^()\n]*(?:\([^()\n]*\)[^()\n]*)*\)";
        Regex::new(&format!(r"({required}|\w+)\s*[.:]\s*([A-Za-z_]\w*)\s*\(")).unwrap()
    });
    static OWN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[.]\s*(\w+)\s*=[^=]|function\s+[\w.]+[.:](\w+)").unwrap());
    let own = chunks
        .iter()
        .flat_map(|chunk| OWN.captures_iter(&chunk.text));
    let own = own.filter_map(|found| found.iter().skip(1).flatten().next());
    let own = own.map(|name| name.as_str()).collect::<HashSet<_>>();
    let mut calls = Vec::new();
    for chunk in chunks {
        let modules = MODULE.captures_iter(&chunk.text);
        let modules = modules.map(|found| found.extract::<1>().1[0]);
        let modules = modules.collect::<HashSet<_>>();
        for found in CALL.captures_iter(&chunk.text) {
            let (of, name) = (&found[1], found.get(2).expect("the pattern has it"));
            let is_module = of.starts_with("require") || modules.contains(of);
            if is_module && !own.contains(name.as_str()) {
                calls.push((chunk, name));
            }
        }
    }
    let missing = calls.iter().map(|(_, name)| name.as_str());
    let mut missing = missing.collect::<BTreeSet<_>>();
    missing.retain(|name| !texts.iter().any(|text| text.contains(name)));
    // Most stand in the modules the checks name.
    let is_named = |file: &&PathBuf| {
        let name = file.file_name().and_then(|name| name.to_str());
        let name = name
            .and_then(|name| name.split('.').next())
            .unwrap_or_default();
        chunks.iter().any(|chunk| chunk.text.contains(name))
    };
    let (first, others) = match missing.is_empty() {
        true => return Vec::new(),
        false => mapping.tree().0.iter().partition::<Vec<_>, _>(is_named),
    };
    for files in [first, others] {
        if missing.is_empty() {
            break;
        }
        let any = missing.iter().copied().collect::<Vec<_>>().join("|");
        let any = Regex::new(&format!(r"\b(?:{any})\b")).expect("names are words");
        let had = files.par_iter().flat_map_iter(|file| {
            let text = read_script(file, "ck").unwrap_or_default();
            let had = any.find_iter(&text).map(|found| found.as_str().to_owned());
            had.collect::<HashSet<_>>()
        });
        for name in had.collect::<HashSet<_>>() {
            missing.remove(name.as_str());
        }
    }
    let gone = calls
        .iter()
        .filter(|(_, name)| missing.contains(name.as_str()));
    let gone = gone.map(|(chunk, name)| {
        let line = chunk.text[..name.start()].matches('\n').count() + 1;
        format!(
            "{}:{line}: no script has {}",
            told(&chunk.file),
            name.as_str()
        )
    });
    let mut gone = gone.collect::<Vec<_>>();
    gone.dedup();
    gone
}

/// Adds to the result of a command what is `astray`.
pub(crate) fn note_astray(result: &mut Value, astray: Vec<(&'static str, Vec<String>)>) {
    for (key, lines) in astray {
        let told = result[key].as_array().cloned().unwrap_or_default();
        let new = lines.into_iter().map(Value::String);
        let new = new.filter(|line| !told.contains(line)).collect::<Vec<_>>();
        result[key] = json!([told, new].concat());
    }
}

/// `astray` of a push that names no scripts, which leaves the kept checks.
pub(crate) fn astray_checks(project: &Path) -> Vec<(&'static str, Vec<String>)> {
    let loaded = config::try_load_project(None, Some(project)).ok().flatten();
    loaded.map_or_else(Vec::new, |loaded| astray(&loaded, &[]))
}

/// `astray` of script files as they are.
pub(crate) fn astray_files(files: &[PathBuf]) -> Vec<(&'static str, Vec<String>)> {
    let read = files.par_iter().filter_map(|file| {
        let script = has_script_extension(file);
        let source = script.then(|| read_script(file, "ck").ok()).flatten()?;
        Some((&**file, source))
    });
    let read = read.collect::<Vec<_>>();
    let read = read.iter().map(|(file, source)| (*file, &**source, None));
    astray_sources(&read.collect::<Vec<_>>())
}

/// A file with its text and, where they are known, its globals.
type Read<'a> = (&'a Path, &'a str, Option<&'a Globals>);

/// `astray` of files as they were read; only scripts count.
pub(crate) fn astray_sources(read: &[Read]) -> Vec<(&'static str, Vec<String>)> {
    let scripts = read.iter().filter(|(file, ..)| has_script_extension(file));
    let scripts = scripts.filter_map(|(file, source, globals)| {
        let file = std::path::absolute(file).ok()?;
        Some((file, *source, *globals))
    });
    let scripts = scripts.collect::<Vec<_>>();
    let folder = scripts.first().and_then(|(file, ..)| file.parent());
    let Some(loaded) =
        folder.and_then(|folder| config::try_load_project(None, Some(folder)).ok()?)
    else {
        return Vec::new();
    };
    let scripts = scripts.iter().map(|(file, source, globals)| Written {
        file,
        before: None,
        now: source,
        globals: *globals,
    });
    astray(&loaded, &scripts.collect::<Vec<_>>())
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

/// Whether the files hold an instance at `path`.
pub(super) fn stands_at(map: &SourcemapNode, path: &[String]) -> bool {
    namesakes(map, path) > 0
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

type Told = [(&'static str, Vec<String>); 4];

/// What `note_requires` tells, and the files it wrote.
fn changes_to_requires(
    loaded: &config::LoadedProject,
    changed: &[PathBuf],
    placed: &[Placed],
) -> anyhow::Result<Option<(Told, Vec<PathBuf>)>> {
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
    let Ok(map) = mapping.built() else {
        return Ok(None);
    };
    let mut read = Requires::read(&loaded.root, map);
    let (mut rewritten, files) = read.rewrite(loaded, map, placed)?;
    if rewritten.len() > REWRITTEN {
        let (lines, scripts) = (rewritten.len(), files.len());
        rewritten.truncate(REWRITTEN);
        rewritten.push(format!("{lines} lines in {scripts} scripts in all"));
    }
    let shared = placed.iter().map(|placed| &placed.to);
    let shared = shared.filter(|path| namesakes(map, path) > 1);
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
        for Require { line, target, .. } in requires {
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
    let told = [
        ("rewrittenRequires", rewritten),
        ("brokenRequires", first_lines(broken, &left)),
        ("sameName", same_name),
        ("ambiguousRequires", first_lines(ambiguous, &[])),
    ];
    Ok(Some((told, files)))
}

#[cfg(test)]
mod tests {
    use super::super::tools::script_grep_shaped;
    use super::*;

    #[test]
    fn a_kept_check_that_uses_what_is_gone_is_told() {
        let root = crate::tests::support::temp_dir("broken-checks");
        let write = |file: &str, text: &str| {
            let file = root.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        };
        let services = "src/ServerScriptService/Services";
        write("renium.project.jsonc", "{\"schemaVersion\": 1}");
        write(
            &format!("{services}/Shop.luau"),
            "local Shop = {}\nfunction Shop.Open() end\nreturn Shop",
        );
        write(
            "tools/probe.luau",
            "local Services = game.ServerScriptService.Services\nlocal Shop = require(Services.Shop)\nShop.Open()\nShop.Fake = print\nShop.Fake(1)\nShop:Close()\nworkspace:Raise()",
        );
        write(
            "RENIUM/checks/shop.txt",
            "# proves: it opens\n\n> play -s\n| Shop.Sell()\n\n> l --server 'require(game.ServerScriptService.Services.Shop).Buy(1)\n  require(game.ServerScriptService.Services.Bank)'\n\n> l --server -f tools/probe.luau\n",
        );
        let shop = root.join(services).join("Shop.luau");
        let told = astray_files(&[shop]);
        assert_eq!(
            told,
            [(
                "brokenChecks",
                vec![
                    "RENIUM/checks/shop.txt:6: no script has Buy".to_owned(),
                    "tools/probe.luau:6: no script has Close".to_owned(),
                    "RENIUM/checks/shop.txt:7: require(game.ServerScriptService.Services.Bank)"
                        .to_owned(),
                ]
            )]
        );
        assert_eq!(astray_checks(&root), told, "a push that names no scripts");
        let source = root.join("src");
        for (word, file) in [
            ("Close", "tools/probe.luau"),
            ("Bank", "RENIUM/checks/shop.txt"),
        ] {
            let hits = script_grep_shaped(&root, &source, &json!({ "query": word }), false);
            let hits = hits.map_err(|failure| failure.0.m).unwrap();
            assert_eq!(hits["results"][0]["path"], file, "{hits}");
        }
        let answers = script_grep_shaped(&root, &source, &json!({ "query": "Sell" }), false);
        let answers = answers.map_err(|failure| failure.0.m).unwrap();
        assert_eq!(answers["results"], json!([]));
    }

    #[test]
    fn a_require_follows_what_a_move_or_a_new_name_took_away() {
        let path = |path: &str| path.split('.').map(String::from).collect::<Vec<_>>();
        let game = [
            "ReplicatedStorage.Common.Config",
            "ReplicatedStorage.Common.Kits.Old kit",
            "ReplicatedStorage.Common.Shop",
            "ReplicatedStorage.Common.Shop.Prices",
            "ServerScriptService.Server.Main",
            "ServerScriptService.Server.Lib.Rules",
            "ServerStorage.Data",
            "ServerStorage.Data.Store",
        ]
        .map(path);
        let stands = |path: &[String]| game.iter().any(|place| place.starts_with(path));
        let main = "ServerScriptService.Server.Main";
        let renamed = ("ReplicatedStorage.Shared", "ReplicatedStorage.Common");
        let moved = ("ServerScriptService.Data", "ServerStorage.Data");
        let shop = ("ServerScriptService.Shop", "ReplicatedStorage.Common.Shop");
        for (script, placed, before, after) in [
            // Only the names that changed are written anew, as they were written.
            (
                main,
                renamed,
                "require(game.ReplicatedStorage.Shared.Config)",
                "require(game.ReplicatedStorage.Common.Config)",
            ),
            (
                main,
                renamed,
                "require(game:GetService('ReplicatedStorage'):WaitForChild('Shared', 5).Config) :: any",
                "require(game:GetService('ReplicatedStorage'):WaitForChild(\"Common\"):WaitForChild(\"Config\")) :: any",
            ),
            // The local that names the instance is rewritten, not what goes through it.
            (
                main,
                renamed,
                "local Shared = game.ReplicatedStorage.Shared\nlocal Kits = Shared.Kits\nlocal A = require(Shared.Config)\nrequire(Kits[\"Old kit\"])",
                "local Shared = game.ReplicatedStorage.Common\nlocal Kits = Shared.Kits\nlocal A = require(Shared.Config)\nrequire(Kits[\"Old kit\"])",
            ),
            // Another service is reached through the script's own local for it.
            (
                main,
                moved,
                "local SS = game:GetService(\"ServerStorage\")\nrequire(script.Parent.Parent.Data)\nrequire(script.Parent.Parent.Data.Store)",
                "local SS = game:GetService(\"ServerStorage\")\nrequire(SS.Data)\nrequire(SS.Data.Store)",
            ),
            (
                main,
                moved,
                "local Data = script.Parent.Parent.Data\nrequire(Data)\nrequire(Data.Store)",
                "local Data = game:GetService(\"ServerStorage\").Data\nrequire(Data)\nrequire(Data.Store)",
            ),
            // The moved script's own requires: inside it they stay as they are.
            (
                "ReplicatedStorage.Common.Shop",
                shop,
                "require(script.Prices)\nrequire(script.Parent.Server.Lib.Rules)\nrequire(game.ReplicatedStorage.Common.Config)",
                "require(script.Prices)\nrequire(game:GetService(\"ServerScriptService\").Server.Lib.Rules)\nrequire(game.ReplicatedStorage.Common.Config)",
            ),
            (
                "ReplicatedStorage.Common.Shop",
                ("ReplicatedStorage.Shop", "ReplicatedStorage.Common.Shop"),
                "require(script.Parent.Common.Config)",
                "require(script.Parent.Config)",
            ),
            // Paths in a text.
            (
                "ReplicatedStorage.Common.Shop",
                ("ReplicatedStorage.Shop", "ReplicatedStorage.Common.Shop"),
                "require('./Common/Config')\nrequire(\"@self/Prices\")",
                "require('./Config')\nrequire(\"@self/Prices\")",
            ),
            (
                main,
                renamed,
                "require(\"@game/ReplicatedStorage/Shared/Config\")",
                "require(\"@game/ReplicatedStorage/Common/Config\")",
            ),
            // What led nowhere before, a comment and a computed name stay.
            (
                main,
                renamed,
                "-- require(game.ReplicatedStorage.Shared.Config)\nrequire(game.ReplicatedStorage.Shared.Gone)\nrequire(game.ReplicatedStorage.Common.Shop)",
                "",
            ),
            (
                main,
                renamed,
                "local Shared = game.ReplicatedStorage.Shared\nrequire(Shared.Kits[name])",
                "local Shared = game.ReplicatedStorage.Common\nrequire(Shared.Kits[name])",
            ),
        ] {
            let placed = Placed {
                from: Some(path(placed.0)),
                to: path(placed.1),
                copy: false,
            };
            let now = rewritten(before, &path(script), &[&placed], &stands);
            assert_eq!(now.unwrap_or_default(), after, "{before}");
        }
        // The copy a player has is reached from the script or the player.
        for (source, wanted, way) in [
            (
                "local ui = script.Parent\n",
                "StarterGui.Shop.New",
                "ui.New",
            ),
            (
                "",
                "StarterPlayer.StarterPlayerScripts.New",
                "game:GetService(\"Players\").LocalPlayer:WaitForChild(\"PlayerScripts\"):WaitForChild(\"New\")",
            ),
        ] {
            let script = path("StarterGui.Shop.Main");
            assert_eq!(way_to(source, source.len(), &script, &path(wanted)), way);
        }
    }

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
            let source = source.replace("CASE", case);
            for source in [source.replace("local ", "const "), source] {
                let (found, _) = requires(&source, &script);
                let found = found.iter().map(|require| match &require.target {
                    Target::Called(texts) => format!("({})", texts.join(", ")),
                    Target::At(path) => path.join("."),
                    Target::Ending(names) => format!("…{}", names.join(".")),
                    Target::Below(names) => format!("{}.*", names.join(".")),
                });
                assert_eq!(
                    found.collect::<Vec<_>>(),
                    Vec::from_iter(target),
                    "{source}"
                );
            }
        }
    }

    #[test]
    fn a_search_tells_who_requires_a_module_and_a_rename_who_it_breaks() {
        let root = crate::tests::support::temp_dir("requires");
        let shared = root.join("src/ReplicatedStorage");
        let server = root.join("src/ServerScriptService");
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::create_dir_all(server.join("Kits")).unwrap();
        std::fs::create_dir_all(server.join("Services")).unwrap();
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
            (
                "ServerScriptService/Start.server.luau",
                "for _, name in { \"Coins\" } do require(script.Parent.Services[name]) end",
            ),
            ("ServerScriptService/Services/Coins.luau", "return {}"),
            ("ServerScriptService/Services/Trade.luau", "return {}"),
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
            "src/ReplicatedStorage/Unused.luau\nsrc/ServerScriptService/Services/Trade.luau (only a name in a variable could load it, and no script has its name)\n1 more may be loaded from their folder, which these scripts pass on whole:\nsrc/ServerScriptService/Loader.server.luau\n2: Load(script.Parent.Kits, 1)\nthese scripts require what a variable holds, which may be one of them:\nsrc/ServerScriptService/Loader.server.luau\n1: for _, module in list do require(module) end"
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
        note_requires(&mut result, &[], false).unwrap();
        assert_eq!(
            result["brokenRequires"],
            json!([
                "src/ServerScriptService/Main.server.luau:2: local Shop = require(game.ReplicatedStorage.Shop)"
            ])
        );
        let lost = search(&["--requires", "Shop"]).unwrap();
        assert!(
            lost.contains(main) && lost.contains("leads to no module"),
            "{lost}"
        );
        std::fs::rename(server.join("Kits"), server.join("Sets")).unwrap();
        let many = "require(game.ReplicatedStorage.Shop)\n".repeat(30)
            + "require(game.ServerScriptService.Kits.Sword)";
        std::fs::write(server.join("Many.server.luau"), many).unwrap();
        note_requires(&mut result, &[], false).unwrap();
        let told = result["brokenRequires"].as_array().unwrap();
        assert_eq!(told.len(), 21);
        assert_eq!(
            told[20],
            "11 more: `rbx sg --requires ReplicatedStorage.Shop`"
        );
        let listed = search(&["--requires", "ReplicatedStorage"]).unwrap();
        assert_eq!(listed.matches("ReplicatedStorage.Shop").count(), 31);
        let lost = search(&["--requires", "ServerScriptService.Kits"]).unwrap();
        assert!(
            lost.contains("31: require(game.ServerScriptService.Kits.Sword)"),
            "{lost}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
