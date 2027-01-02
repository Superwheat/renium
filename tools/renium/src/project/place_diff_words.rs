//! What two places differ in, in words: the changed lines of each script,
//! and one line for each other instance.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use serde_json::{Map, Value, json};

use super::place_diff::Named;
use super::version_control::{VcMergeConflict, vc_conflict_id};
use crate::bytecode::explorer::compact_path_string;
use crate::bytecode::value_text::{Place, value_text};
use crate::editor::sync::is_lua_source_class;
use crate::rbx::model::is_service_class;
use crate::settings::bytecode::{SettingsBytecode, SettingsBytecodeInstance};
use crate::settings::equivalence::reflection_default_settings_value;

/// The lines of scripts one answer prints before it only counts them.
const SCRIPT_LINES: usize = 500;
const VALUE_CHARACTERS: usize = 120;
/// A change of words made this often is told once.
const REPEATED: usize = 6;
/// How far apart two placements may lie and still be the same move.
const SAME_MOVE_STUDS: f64 = 0.05;
const SAME_MOVE_TURN: f64 = 1e-3;

pub(super) struct Sides<'a> {
    pub(super) before: &'a str,
    pub(super) after: &'a str,
}

pub(super) fn source(instance: &SettingsBytecodeInstance) -> String {
    let source = instance.properties.get("Source");
    let source = source.map(crate::settings::held::resolve);
    let source = source.as_deref().and_then(Value::as_str);
    source.unwrap_or_default().replace("\r\n", "\n")
}

/// The changed lines of a script, each hunk with a line around it.
pub(super) fn source_change(
    before: &SettingsBytecodeInstance,
    after: &SettingsBytecodeInstance,
) -> Value {
    let (before, after) = (source(before), source(after));
    let diff = similar::TextDiff::from_lines(&before, &after);
    let mut lines = Vec::new();
    for hunk in diff.unified_diff().context_radius(1).iter_hunks() {
        lines.push(hunk.header().to_string());
        lines.extend(hunk.iter_changes().map(|change| {
            let sign = match change.tag() {
                similar::ChangeTag::Delete => '-',
                similar::ChangeTag::Insert => '+',
                similar::ChangeTag::Equal => ' ',
            };
            format!("{sign}{}", change.value().trim_end_matches('\n'))
        }));
    }
    json!({"name": "Source", "lines": lines})
}

/// The numbers in which two values that print the same differ, with all
/// their digits: `Size.y 4 -> 4.0002`.
fn exact_changes(name: &str, before: &Value, after: &Value, changes: &mut Vec<String>) {
    let exact = |value: &Value| match value.as_f64() {
        Some(number) if f64::from(number as f32) == number => (number as f32).to_string(),
        _ => value.to_string(),
    };
    match (before, after) {
        (Value::Object(before), Value::Object(after)) => {
            for (key, before) in before {
                if let Some(after) = after.get(key) {
                    exact_changes(&format!("{name}.{key}"), before, after, changes);
                }
            }
        }
        (Value::Array(before), Value::Array(after)) => {
            for (at, (before, after)) in before.iter().zip(after).enumerate() {
                exact_changes(&format!("{name}[{}]", at + 1), before, after, changes);
            }
        }
        _ if before != after => {
            changes.push(format!("{name} {} -> {}", exact(before), exact(after)));
        }
        _ => {}
    }
}

/// What an instance only one place has adds to its entry: a script its text.
pub(super) fn describe_one_sided(entry: &mut Value, instance: &SettingsBytecodeInstance) {
    if is_lua_source_class(&instance.class_name) {
        let source = source(instance);
        entry["lines"] = json!(source.lines().collect::<Vec<_>>());
    }
}

/// What an instance under one that only one place has adds to the entry of
/// that one: its class and, of a script, an entry of its own.
pub(super) fn describe_inside(
    root: &mut Value,
    mut entry: Value,
    instance: &SettingsBytecodeInstance,
) {
    let class = instance.class_name.as_str();
    let count = root["inside"][class].as_u64().unwrap_or_default() + 1;
    root["inside"][class] = json!(count);
    if is_lua_source_class(class) {
        describe_one_sided(&mut entry, instance);
        match root["scripts"].as_array_mut() {
            Some(scripts) => scripts.push(entry),
            None => root["scripts"] = json!([entry]),
        }
    }
}

struct Script {
    title: String,
    lines: Vec<String>,
    indent: &'static str,
    /// Whether the title tells of more than changed lines.
    has_news: bool,
}

/// A rigid move: where it takes a point, as a turn and what is added after.
struct Move {
    turn: [f64; 9],
    by: [f64; 3],
    paths: Vec<String>,
}

fn at<'a>(entry: &'a Value, side: &str) -> Option<(String, &'a str)> {
    let at = entry.get(side)?;
    let names = (at["path"].as_array()?.iter())
        .filter_map(|name| name.as_str().map(str::to_string))
        .collect::<Vec<_>>();
    let path = compact_path_string(&names, None).unwrap_or_else(|| names.join("."));
    Some((path, at["className"].as_str()?))
}

fn cut(text: String) -> String {
    let text = text.replace('\n', "\\n");
    if text.chars().count() <= VALUE_CHARACTERS {
        return text;
    }
    let start = text.chars().take(VALUE_CHARACTERS).collect::<String>();
    format!("{start}…")
}

/// `ClockTime 3 -> 14`: a property a place leaves out has its default there.
fn field_text(class: &str, field: &Value, attribute: bool) -> String {
    let name = field["name"].as_str().unwrap_or_default();
    let side = |key: &str| {
        if field[format!("{key}Present")] != json!(false) {
            return (Some(field[key].clone()), "");
        }
        let default = (!attribute)
            .then(|| rbx_reflection_database::get().ok())
            .flatten()
            .and_then(|database| reflection_default_settings_value(database, class, name));
        (default, " (default)")
    };
    let at = if attribute { "@" } else { "" };
    if name == "Tags" && !attribute {
        return tag_change(field);
    }
    if let Some(change) = field.get("diff") {
        return format!("{at}{name} changed: {}", cut(change.to_string()));
    }
    let (before, after) = (side("before"), side("after"));
    let text = |(value, note): &(Option<Value>, &str)| match value {
        Some(value) => format!("{}{note}", cut(value_text(value, Place::Row))),
        None => "none".to_string(),
    };
    let change = [text(&before), text(&after)];
    if let (Some(before), Some(after)) = (&before.0, &after.0)
        && value_text(before, Place::Row) == value_text(after, Place::Row)
    {
        let mut changes = Vec::new();
        let name = format!("{at}{name}");
        let [before, after] = [before, after].map(crate::settings::held::resolve);
        exact_changes(&name, &before, &after, &mut changes);
        if !changes.is_empty() {
            return cut(changes.join(", "));
        }
    }
    format!("{at}{name} {} -> {}", change[0], change[1])
}

fn tag_change(field: &Value) -> String {
    let tags = |key: &str| strings(field[key].as_array().map_or(&[][..], Vec::as_slice));
    let (before, after) = (tags("before"), tags("after"));
    let mut words = Vec::new();
    for (sign, one, other) in [("-", &before, &after), ("+", &after, &before)] {
        words.extend(
            (one.iter().filter(|tag| !other.contains(tag))).map(|tag| format!("{sign}#{tag}")),
        );
    }
    format!("tags {}", words.join(" "))
}

fn frame(value: &Value) -> Option<[f64; 12]> {
    let value = crate::settings::held::resolve(value);
    let components = value.get("components")?.as_array()?;
    let numbers = (components.iter())
        .map(Value::as_f64)
        .collect::<Option<Vec<_>>>()?;
    numbers.try_into().ok()
}

/// The move that takes a frame to another: `after * before:Inverse()`.
fn moved(before: &[f64; 12], after: &[f64; 12]) -> Step {
    let mut turn = [0.0; 9];
    for row in 0..3 {
        for column in 0..3 {
            turn[row * 3 + column] = (0..3)
                .map(|k| after[3 + row * 3 + k] * before[3 + column * 3 + k])
                .sum();
        }
    }
    let by = std::array::from_fn(|row| {
        after[row] - (0..3).map(|k| turn[row * 3 + k] * before[k]).sum::<f64>()
    });
    (turn, by)
}

fn is_placement(field: &Value) -> bool {
    let name = field["name"].as_str();
    matches!(name, Some("CFrame" | "WorldPivot" | "WorldPivotData"))
}

/// A turn and what is added after it.
type Step = ([f64; 9], [f64; 3]);

/// The move of an entry, and whether its place in the world is all that
/// changed.
fn move_of(entry: &Value) -> Option<(Step, bool)> {
    let fields = entry["properties"].as_array()?;
    let field = fields.iter().find(|field| is_placement(field))?;
    let step = moved(&frame(&field["before"])?, &frame(&field["after"])?);
    let alone = entry["kind"] == "changed"
        && entry["attributes"].as_array()?.is_empty()
        && fields.iter().all(is_placement);
    Some((step, alone))
}

/// Puts an entry that moved with the others the same move took, and tells
/// where; `begins` says whether it may be the first of its move.
fn gather_move(moves: &mut Vec<Move>, (turn, by): Step, path: &str, begins: bool) -> Option<usize> {
    let near = |one: &[f64], other: &[f64], tolerance: f64| {
        (one.iter().zip(other)).all(|(one, other)| (one - other).abs() <= tolerance)
    };
    let mut known = moves.iter_mut().enumerate().rev().take(64);
    let known = known.find(|(_, known)| {
        near(&known.turn, &turn, SAME_MOVE_TURN) && near(&known.by, &by, SAME_MOVE_STUDS)
    });
    let paths = vec![path.to_string()];
    match known {
        Some((at, known)) => {
            known.paths.extend(paths);
            Some(at)
        }
        None if begins => {
            moves.push(Move { turn, by, paths });
            Some(moves.len() - 1)
        }
        None => None,
    }
}

/// `Workspace.Map.Tree and 33 more moved by 10,0,5`: of what moved together
/// the instances above the others are named.
fn move_line(one: &Move) -> String {
    let every = one.paths.iter().map(String::as_str).collect::<HashSet<_>>();
    let above = |path: &str| (path.match_indices('.')).any(|(dot, _)| every.contains(&path[..dot]));
    let named = (one.paths.iter())
        .filter(|path| !above(path))
        .collect::<Vec<_>>();
    let count = named.len();
    let mut line = (named.iter().take(NAMED))
        .map(|path| path.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let rest = one.paths.len() - count.min(NAMED);
    if rest > 0 {
        let _ = write!(line, " and {rest} more");
    }
    let straight = (one.turn.iter().enumerate()).all(|(index, value)| {
        (value - f64::from(u8::from(index % 4 == 0))).abs() <= SAME_MOVE_TURN
    });
    let far = one.by.map(f64::abs).into_iter().fold(0.0, f64::max);
    if straight && far >= 1e-3 {
        let steps = if far < 0.1 { 1000.0 } else { 100.0 };
        let by = one.by.map(|studs| {
            let studs = (studs * steps).round() / steps;
            value_text(&json!(studs + 0.0), Place::Row)
        });
        let _ = write!(line, " moved by {}", by.join(","));
    } else if straight {
        line.push_str(" turned by less than a tenth of a degree");
    } else {
        line.push_str(" moved and turned");
    }
    line
}

fn counted(classes: &Map<String, Value>) -> String {
    let mut classes = (classes.iter())
        .map(|(class, count)| (count.as_u64().unwrap_or_default(), class))
        .collect::<Vec<_>>();
    classes.sort_by(|one, other| other.0.cmp(&one.0).then(one.1.cmp(other.1)));
    let total = classes.iter().map(|(count, _)| count).sum::<u64>();
    let mut shown = (classes.iter().take(5))
        .map(|(count, class)| format!("{count} {class}"))
        .collect::<Vec<_>>();
    if classes.len() > 5 {
        shown.push("…".to_string());
    }
    format!("{total} inside: {}", shown.join(", "))
}

/// What an instance line tells, in the order the answer prints them: what is
/// gone or has another name comes before the changes a limit may cut.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Told {
    Gone,
    Renamed,
    New,
    Changed,
}

/// The same thing told of one or more instances.
struct Line {
    told: Told,
    /// The instance's class, and what only one place has inside it.
    class: String,
    /// The lines of a script only one place has.
    lines: usize,
    change: String,
    paths: Vec<String>,
}

/// So many instances with one change share a line.
const FOLDED: usize = 3;
const NAMED: usize = 6;
/// Studio makes most services as it runs, so a place it saved has many that
/// one written from files does not.
const EMPTY_SERVICE: &str = "empty service";
pub(super) const THE_REST: &str = "Everything else is the same";
/// The conflicts of a merge one answer lists.
const CONFLICTS: usize = 50;

/// The first `named` of the names, and how many there are beside them.
fn some_of<T: AsRef<str>>(names: &[T], named: usize) -> String {
    let shown = names.iter().take(named).map(AsRef::as_ref);
    let mut text = shown.collect::<Vec<_>>().join(", ");
    if names.len() > named {
        let _ = write!(text, " and {} more", names.len() - named);
    }
    text
}

impl Line {
    fn text(&self, lead: &str, all: bool) -> String {
        let change = match self.change.is_empty() {
            true => String::new(),
            false => format!(": {}", self.change),
        };
        let class = match self.lines {
            0 => self.class.clone(),
            1 => format!("{}, 1 line", self.class),
            lines => format!("{}, {lines} lines", self.class),
        };
        if let [path] = &self.paths[..] {
            return match *path == class {
                true => format!("{lead}{path}{change}"),
                false => format!("{lead}{path} ({class}){change}"),
            };
        }
        let above = |path: &str| path.rfind('.').map_or(0, |dot| dot + 1);
        let mut shared = self.paths[0][..above(&self.paths[0])].to_string();
        while !self.paths.iter().all(|path| path.starts_with(&shared)) {
            shared.truncate(above(shared.trim_end_matches('.')));
        }
        let names = self.paths.iter().map(|path| &path[shared.len()..]);
        let named = if all { self.paths.len() } else { NAMED };
        let names = some_of(&names.collect::<Vec<_>>(), named);
        let under = match shared.trim_end_matches('.') {
            "" => " instances".to_string(),
            shared => format!(" under {shared}"),
        };
        let count = self.paths.len();
        if class == EMPTY_SERVICE {
            return format!("{lead}{count} {EMPTY_SERVICE}s: {names}");
        }
        format!("{lead}{count}{under} ({class}){change}: {names}")
    }
}

/// Gathers the instances of which the same is told, and tells it of few of
/// them one by one.
fn folded(lines: Vec<Line>) -> Vec<Line> {
    let mut groups = Vec::<Vec<Line>>::new();
    let mut known = HashMap::<_, usize>::new();
    for line in lines {
        let key = (line.told, line.class.clone(), line.change.clone());
        match known.entry(key) {
            Entry::Occupied(at) => groups[*at.get()].push(line),
            Entry::Vacant(at) => {
                at.insert(groups.len());
                groups.push(vec![line]);
            }
        }
    }
    let gathered = |group: Vec<Line>| {
        let mut group = group.into_iter();
        let mut first = group.next()?;
        for line in group {
            first.lines += line.lines;
            first.paths.extend(line.paths);
        }
        Some(first)
    };
    let mut lines = (groups.into_iter())
        .flat_map(|group| match group.len() >= FOLDED {
            true => gathered(group).into_iter().collect(),
            false => group,
        })
        .collect::<Vec<_>>();
    lines.sort_by_key(|line| line.told);
    lines
}

#[derive(Default)]
struct Parts {
    /// Whether a script only one place has is printed with its text.
    all: bool,
    scripts: Vec<Script>,
    instances: Vec<Line>,
    moves: Vec<Move>,
    /// Where each instance with another path was, and where it is.
    renamed: HashMap<String, String>,
}

impl Parts {
    /// Keeps the text of a script only one place has, to be printed.
    fn script_text(&mut self, entry: &Value, side: &str, only_in: &str) -> bool {
        let Some(lines) = entry.get("lines").and_then(Value::as_array) else {
            return false;
        };
        let (path, class) = at(entry, side).unwrap_or_default();
        let line = Line {
            told: one_sided(side),
            class: class.to_string(),
            lines: lines.len(),
            change: String::new(),
            paths: vec![path],
        };
        self.scripts.push(Script {
            title: line.text(&format!("only in {only_in}: "), true),
            lines: strings(lines),
            indent: "  ",
            has_news: true,
        });
        true
    }

    /// An instance only one place has, on one line with what is inside it.
    fn one_sided(&mut self, entry: &Value, side: &str, only_in: &str) {
        let (path, class) = at(entry, side).unwrap_or_default();
        let inside = entry["inside"].as_object();
        let scripts = entry["scripts"].as_array().map_or(&[][..], Vec::as_slice);
        let mut line = Line {
            told: one_sided(side),
            class: class.to_string(),
            lines: 0,
            change: String::new(),
            paths: vec![path],
        };
        if let Some(inside) = inside {
            line.class += &format!(", {}", counted(inside));
        } else if !line.paths[0].contains('.') && is_service_class(class) {
            line.class = EMPTY_SERVICE.into();
        }
        if self.all {
            let is_script = self.script_text(entry, side, only_in);
            for script in scripts {
                self.script_text(script, side, only_in);
            }
            if is_script && inside.is_none() {
                return;
            }
        } else {
            let texts = std::iter::once(entry).chain(scripts);
            let texts = texts.filter_map(|script| script["lines"].as_array());
            line.lines = texts.map(Vec::len).sum();
            if let [_, ..] = scripts {
                let above = line.paths[0].len() + 1;
                let names = scripts.iter().filter_map(|script| at(script, side));
                let names = names.map(|(path, _)| path[above..].to_string());
                line.change = format!("scripts {}", some_of(&names.collect::<Vec<_>>(), NAMED));
            }
        }
        self.instances.push(line);
    }

    /// Whether the line of an instance above says why this one has another path.
    fn is_told_above(&self, was: &str, path: &str) -> bool {
        let below = path.rmatch_indices('.').map(|(dot, _)| &path[dot..]);
        let mut below = below.take_while(|below| was.ends_with(below));
        below.any(|below| {
            let above = self.renamed.get(was.strip_suffix(below).unwrap_or(was));
            above.map(String::as_str) == path.strip_suffix(below)
        })
    }

    /// `moved` says that its new place is told with the others of its move.
    fn both(&mut self, entry: &Value, moved: bool) {
        let (path, class) = at(entry, "after").unwrap_or_default();
        let (was, was_class) = at(entry, "before").unwrap_or_default();
        let mut words = Vec::new();
        let mut told = Told::Changed;
        if is_renamed(entry, &was, &path) && !self.is_told_above(&was, &path) {
            words.push(format!("was {was}"));
            told = Told::Renamed;
        }
        if was_class != class {
            words.push(format!("was a {was_class}"));
        }
        let mut lines = None;
        for (key, attribute) in [("properties", false), ("attributes", true)] {
            let fields = entry[key].as_array().into_iter().flatten();
            for field in fields.filter(|field| !(moved && is_placement(field))) {
                match field.get("lines").and_then(Value::as_array) {
                    Some(changed) => lines = Some(strings(changed)),
                    None => words.push(field_text(class, field, attribute)),
                }
            }
        }
        if words.is_empty() && lines.is_none() {
            // Other lines say it all.
            return;
        }
        let line = Line {
            told,
            class: class.to_string(),
            lines: 0,
            change: words.join("; "),
            paths: vec![path],
        };
        match lines {
            Some(lines) => self.scripts.push(Script {
                title: line.text("", true),
                lines,
                indent: "",
                has_news: !line.change.is_empty(),
            }),
            None => self.instances.push(line),
        }
    }
}

fn one_sided(side: &str) -> Told {
    if side == "after" {
        Told::New
    } else {
        Told::Gone
    }
}

fn is_renamed(entry: &Value, was: &str, path: &str) -> bool {
    was != path && (entry["kind"] == "moved" || !same_names(entry))
}

/// Whether an instance has the names it had, whatever its numbers among
/// siblings of one name.
fn same_names(entry: &Value) -> bool {
    let names = |side: &str| {
        let names = strings(
            entry[side]["path"]
                .as_array()
                .map_or(&[][..], Vec::as_slice),
        );
        crate::bytecode::split_inline_ordinals(names).0
    };
    names("before") == names("after")
}

fn strings(values: &[Value]) -> Vec<String> {
    (values.iter())
        .filter_map(|value| value.as_str().map(str::to_string))
        .collect()
}

/// The names and signs a changed line has others of, each with those in their
/// place: `wait` and `task.wait`.
fn changed_words(before: &str, after: &str) -> Vec<(String, String)> {
    let words = |line: &str| {
        let starts = line.char_indices().scan(' ', |last, (at, letter)| {
            let is_word = |letter: char| letter.is_alphanumeric() || letter == '_';
            let goes_on = is_word(*last) && is_word(letter);
            *last = letter;
            Some((at, goes_on))
        });
        let starts = starts.filter(|(_, goes_on)| !goes_on).map(|(at, _)| at);
        let ends = starts
            .clone()
            .skip(1)
            .chain([line.len()])
            .collect::<Vec<_>>();
        let words = starts
            .zip(ends)
            .map(|(start, end)| line[start..end].to_string());
        words.collect::<Vec<_>>()
    };
    let (before, after) = (words(before), words(after));
    let changes = similar::capture_diff_slices(similar::Algorithm::Myers, &before, &after);
    let is_name = |at: usize| {
        let word = before.get(at);
        word.is_some_and(|word| word.contains(char::is_alphanumeric))
    };
    let mut found = Vec::<(std::ops::Range<usize>, std::ops::Range<usize>)>::new();
    for change in changes {
        let (mut old, mut new) = (change.old_range(), change.new_range());
        if change.tag() == similar::DiffTag::Equal {
            continue;
        }
        if old.is_empty() || new.is_empty() {
            // It is told with the name beside it.
            if !is_name(old.end) && old.start > 0 && is_name(old.start - 1) {
                (old.start, new.start) = (old.start - 1, new.start - 1);
            } else {
                (old.end, new.end) = (old.end + 1, new.end + 1);
            }
        }
        match found.last_mut() {
            // One word between two changes belongs to both.
            Some(last) if old.start <= last.0.end + 1 && new.start <= last.1.end + 1 => {
                (last.0.end, last.1.end) = (old.end, new.end);
            }
            _ => found.push((old, new)),
        }
    }
    let text = |words: &[String], range: std::ops::Range<usize>| {
        words[range.start..range.end.min(words.len())].concat()
    };
    let found = found.into_iter();
    let found = found.map(|(old, new)| (text(&before, old), text(&after, new)));
    found.collect()
}

/// The lines of a hunk and the words it changes, or the lines it only adds or
/// removes, beside an empty text; none where it does both.
type HunkWords = (std::ops::Range<usize>, Vec<(String, String)>);

fn hunks_words(lines: &[String]) -> Vec<HunkWords> {
    let starts = (0..lines.len()).filter(|&at| lines[at].starts_with("@@"));
    let starts = starts.collect::<Vec<_>>();
    let ends = starts.iter().skip(1).copied().chain([lines.len()]);
    let hunks = starts.iter().zip(ends).map(|(&start, end)| {
        let mut words = Vec::new();
        let changed = lines[start + 1..end]
            .iter()
            .filter(|line| !line.starts_with(' '));
        let changed = changed.map(String::as_str).collect::<Vec<_>>();
        for run in changed.chunk_by(|one, other| !(one.starts_with('+') && other.starts_with('-')))
        {
            let removed = run.iter().take_while(|line| line.starts_with('-')).count();
            let (before, after) = run.split_at(removed);
            if before.is_empty() || after.is_empty() {
                words.extend((before.iter()).map(|line| (line[1..].to_string(), String::new())));
                words.extend((after.iter()).map(|line| (String::new(), line[1..].to_string())));
                continue;
            }
            if before.len() != after.len() {
                return (start..end, Vec::new());
            }
            for (before, after) in before.iter().zip(after) {
                words.extend(changed_words(&before[1..], &after[1..]));
            }
        }
        (start..end, words)
    });
    hunks.collect()
}

/// Takes out of the scripts the hunks that only make a change of words made in
/// many places, and writes a line for each such change.
fn take_repeated(scripts: &mut Vec<Script>, text: &mut String) {
    let found = scripts.iter().map(|script| hunks_words(&script.lines));
    let found = found.collect::<Vec<_>>();
    let mut counts = HashMap::<_, usize>::new();
    for change in found.iter().flatten().flat_map(|(_, words)| words) {
        *counts.entry(change).or_insert(0) += 1;
    }
    let mut taken = BTreeMap::<_, (usize, usize)>::new();
    for (index, hunks) in found.iter().enumerate() {
        let repeated = |words: &[_]| {
            !words.is_empty() && words.iter().all(|change| counts[change] >= REPEATED)
        };
        for (lines, words) in hunks.iter().rev().filter(|(_, words)| repeated(words)) {
            scripts[index].lines.drain(lines.clone());
            for change in words {
                let (count, _) = taken.entry(change).or_insert((0, 0));
                *count += 1;
            }
        }
        let hunks = hunks.iter().filter(|(_, words)| repeated(words));
        for change in hunks.flat_map(|(_, words)| words).collect::<BTreeSet<_>>() {
            taken.entry(change).or_insert((0, 0)).1 += 1;
        }
    }
    let mut taken = Vec::from_iter(taken);
    taken.sort_by_key(|(_, (count, _))| std::cmp::Reverse(*count));
    for ((before, after), (count, scripts)) in taken {
        let change = match (before.is_empty(), after.is_empty()) {
            (true, _) => format!("+{after}"),
            (_, true) => format!("-{before}"),
            _ => format!("{before} -> {after}"),
        };
        let scripts = crate::automation::luau_types::scripts_of(scripts);
        let _ = writeln!(text, "{change}: {count} times in {scripts}");
    }
    scripts.retain(|script| !script.lines.is_empty() || script.has_news);
}

/// The scripts with their lines, the shortest first to get theirs where not
/// all of them fit.
fn script_lines(scripts: Vec<Script>, limit: usize, text: &mut String) {
    let mut by_length = (0..scripts.len()).collect::<Vec<_>>();
    by_length.sort_by_key(|index| scripts[*index].lines.len());
    let mut left = limit;
    let mut room = vec![0; scripts.len()];
    for (done, index) in by_length.iter().enumerate() {
        let share = left / (scripts.len() - done);
        room[*index] = scripts[*index].lines.len().min(share.max(1).min(left));
        left -= room[*index];
    }
    for (script, room) in scripts.into_iter().zip(room) {
        let _ = writeln!(text, "{}", script.title);
        for line in &script.lines[..room] {
            let _ = writeln!(text, "{}{line}", script.indent);
        }
        if room < script.lines.len() {
            let more = script.lines.len() - room;
            let _ = writeln!(text, "… {more} more lines, --all prints them");
        }
    }
}

/// The answer of a comparison in words. `result` holds every difference,
/// with the values both places have and the changed lines of scripts.
pub(super) fn text(result: &Value, sides: &Sides<'_>, limit: Option<usize>) -> String {
    let Sides { before, after } = sides;
    let unread = match left_out(result) {
        unread if unread.is_empty() => unread,
        unread => format!("; not compared: {unread}"),
    };
    if result["matches"] == true {
        return format!("{before} and {after} hold the same{unread}");
    }
    let heading = format!("- {before}  + {after}\n");
    let [before, after] = [before, after].map(|side| super::place_file::short_side(side));
    let mut parts = Parts {
        all: limit.is_none(),
        ..Parts::default()
    };
    let entries = result["differences"].as_array().into_iter().flatten();
    let (moved, others): (Vec<_>, Vec<_>) =
        entries.partition(|entry| move_of(entry).is_some_and(|(_, alone)| alone));
    for entry in &others {
        if let (Some((was, _)), Some((path, _))) = (at(entry, "before"), at(entry, "after"))
            && is_renamed(entry, &was, &path)
        {
            parts.renamed.insert(was, path);
        }
    }
    let step_of = |entry: &Value| Some((move_of(entry)?.0, at(entry, "after")?.0));
    for (step, path) in moved.into_iter().filter_map(step_of) {
        gather_move(&mut parts.moves, step, &path, true);
    }
    // Those that changed in more than their place join such a move, or make one
    // where they are several.
    let mut joint = Vec::new();
    let mut joined = Vec::with_capacity(others.len());
    for entry in &others {
        joined.push(step_of(entry).map(|(step, path)| {
            match gather_move(&mut parts.moves, step, &path, false) {
                Some(_) => None,
                None => gather_move(&mut joint, step, &path, true),
            }
        }));
    }
    let are_several = |one: &Move| one.paths.len() >= FOLDED;
    for (entry, joined) in others.into_iter().zip(joined) {
        let moved = joined.is_some_and(|new| new.is_none_or(|at| are_several(&joint[at])));
        match entry["kind"].as_str() {
            Some("added") => parts.one_sided(entry, "after", after),
            Some("removed") => parts.one_sided(entry, "before", before),
            _ => parts.both(entry, moved),
        }
    }
    parts.moves.extend(joint.into_iter().filter(are_several));
    let mut text = heading;
    if limit.is_some() {
        take_repeated(&mut parts.scripts, &mut text);
    }
    let changed = parts.scripts.len();
    parts.scripts.truncate(limit.unwrap_or(usize::MAX));
    let more = changed - parts.scripts.len();
    script_lines(
        parts.scripts,
        limit.map_or(usize::MAX, |_| SCRIPT_LINES),
        &mut text,
    );
    if more > 0 {
        let _ = writeln!(text, "… {more} more changed scripts, --all prints them");
    }
    let texts_left = parts.instances.iter().any(|line| line.lines > 0);
    let mut shown = limit.unwrap_or(usize::MAX);
    let mut hidden = BTreeMap::new();
    let mut tell = |told: Told, count: usize, line: &dyn Fn() -> String| {
        if shown > 0 {
            shown -= 1;
            let _ = writeln!(text, "{}", line());
        } else {
            *hidden.entry(told).or_insert(0) += count;
        }
    };
    let instances = folded(parts.instances);
    let changed = instances.partition_point(|line| line.told < Told::Changed);
    let (first, changes) = instances.split_at(changed);
    let print = |line: &Line| {
        let lead = match line.told {
            Told::Gone => format!("only in {before}: "),
            Told::New => format!("only in {after}: "),
            Told::Renamed | Told::Changed => String::new(),
        };
        line.text(&lead, limit.is_none())
    };
    for line in first {
        tell(line.told, line.paths.len(), &|| print(line));
    }
    for one in &parts.moves {
        tell(Told::Changed, one.paths.len(), &|| move_line(one));
    }
    for line in changes {
        tell(line.told, line.paths.len(), &|| print(line));
    }
    if !hidden.is_empty() {
        let kinds = (hidden.iter())
            .map(|(told, count)| match told {
                Told::Gone => format!("{count} only in {before}"),
                Told::Renamed => format!("{count} renamed or moved"),
                Told::New => format!("{count} only in {after}"),
                Told::Changed => format!("{count} changed"),
            })
            .collect::<Vec<_>>();
        let _ = writeln!(
            text,
            "… more instances: {}; --all prints them",
            kinds.join(", ")
        );
    }
    if texts_left && hidden.is_empty() {
        text.push_str("--all prints the text of the scripts only one side has\n");
    }
    text + THE_REST + &unread
}

/// The conflicts of a store merge, a line for each instance. Few enough to
/// decide one by one have their ids, more are a line for those that say the
/// same.
pub(crate) fn conflict_lines(
    conflicts: &[VcMergeConflict],
    sides: &[SettingsBytecode],
) -> Vec<String> {
    let named = sides.iter().map(Named::new).collect::<Vec<_>>();
    let mut lines = Vec::<(&str, Line)>::new();
    for conflict in conflicts {
        let id = conflict.settings_id.as_str();
        let change = if conflicts.len() > CONFLICTS {
            conflict.words()
        } else {
            format!("[{}] {}", vc_conflict_id(conflict), conflict.words())
        };
        match lines.last_mut().filter(|(last, _)| *last == id) {
            Some((_, line)) => line.change += &format!("; {change}"),
            None => {
                let held = named.iter().zip(sides).zip(conflict.rows);
                let held = held.filter_map(|(side, row)| Some((side, row?))).next();
                let told = held.map(|((named, side), row)| {
                    let class = side.instances[row].class_name.clone();
                    (named.path(row).join("."), class)
                });
                let (path, class) = told.unwrap_or_default();
                let line = Line {
                    told: Told::Changed,
                    class,
                    lines: 0,
                    change,
                    paths: vec![path],
                };
                lines.push((id, line));
            }
        }
    }
    let lines = folded(lines.into_iter().map(|(_, line)| line).collect());
    let mut told = (lines.iter().take(CONFLICTS))
        .map(|line| line.text("", false))
        .collect::<Vec<_>>();
    if lines.len() > CONFLICTS {
        told.push(format!("{} more like these", lines.len() - CONFLICTS));
    }
    told
}

fn left_out(result: &Value) -> String {
    let mut names = BTreeMap::new();
    for key in ["notCapturedProjectProperties", "oneSidedProperties"] {
        for (name, count) in result[key].as_object().into_iter().flatten() {
            *names.entry(name.as_str()).or_insert(0) += count.as_u64().unwrap_or_default();
        }
    }
    let absent = strings(result["notInGit"].as_array().map_or(&[][..], Vec::as_slice));
    let absent = absent.iter().map(|name| format!("{name} (not in Git)"));
    let names_shown = names.keys().take(8).map(|name| name.to_string());
    let mut shown = absent.chain(names_shown).collect::<Vec<_>>();
    if names.len() > 8 {
        shown.push("…".into());
    }
    shown.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_instance_is_told_as_moved_by_what_became_of_it() {
        let entry = |kind: &str, was: &str, is: &str| {
            let [before, after] = [was, is].map(|path| {
                let path = path.split('.').collect::<Vec<_>>();
                json!({ "path": path })
            });
            json!({"kind": kind, "before": before, "after": after})
        };
        for (kind, was, is, told) in [
            ("moved", "Workspace.A.Lamp", "Workspace.A[2].Lamp", true),
            ("changed", "Workspace.A.Lamp", "Workspace.A[2].Lamp", false),
            ("changed", "Workspace.A.Lamp", "Workspace.B.Lamp", true),
            ("moved", "Workspace.A.Lamp", "Workspace.A.Lamp", false),
        ] {
            let renamed = is_renamed(&entry(kind, was, is), was, is);
            assert_eq!(renamed, told, "{kind}: {was} {is}");
        }
    }
}
