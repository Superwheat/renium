//! What two places differ in, in words: the changed lines of each script,
//! and one line for each other instance.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde_json::{Map, Value, json};

use crate::bytecode::value_text::{Place, value_text};
use crate::editor::sync::is_lua_source_class;
use crate::settings::bytecode::SettingsBytecodeInstance;
use crate::settings::equivalence::reflection_default_settings_value;

/// The lines of scripts one answer prints before it only counts them.
const SCRIPT_LINES: usize = 500;
const VALUE_CHARACTERS: usize = 120;
/// How far apart two placements may lie and still be the same move.
const SAME_MOVE_STUDS: f64 = 0.05;
const SAME_MOVE_TURN: f64 = 1e-3;

pub(super) struct Sides<'a> {
    pub(super) before: &'a str,
    pub(super) after: &'a str,
}

fn source(instance: &SettingsBytecodeInstance) -> String {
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
    let path = crate::bytecode::explorer::compact_path_string(&names, None)
        .unwrap_or_else(|| names.join("."));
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
        let value = &field[key];
        if field[format!("{key}Present")] != json!(false) {
            return cut(value_text(value, Place::Row));
        }
        let default = (!attribute)
            .then(|| rbx_reflection_database::get().ok())
            .flatten()
            .and_then(|database| reflection_default_settings_value(database, class, name));
        match default {
            Some(default) => format!("{} (default)", cut(value_text(&default, Place::Row))),
            None => "none".to_string(),
        }
    };
    let at = if attribute { "@" } else { "" };
    if name == "Tags" && !attribute {
        return tag_change(field);
    }
    if let Some(change) = field.get("diff") {
        return format!("{at}{name} changed: {}", cut(change.to_string()));
    }
    format!("{at}{name} {} -> {}", side("before"), side("after"))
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
fn moved(before: &[f64; 12], after: &[f64; 12]) -> ([f64; 9], [f64; 3]) {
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

/// The move of an entry whose place in the world is all that changed.
fn only_moved(entry: &Value) -> Option<([f64; 9], [f64; 3])> {
    let fields = entry["properties"].as_array()?;
    let placement = |field: &&Value| {
        matches!(
            field["name"].as_str(),
            Some("CFrame" | "WorldPivot" | "WorldPivotData")
        )
    };
    if entry["kind"] != "changed"
        || fields.is_empty()
        || !entry["attributes"].as_array()?.is_empty()
        || !fields.iter().all(|field| placement(&field))
    {
        return None;
    }
    let field = &fields[0];
    Some(moved(&frame(&field["before"])?, &frame(&field["after"])?))
}

/// Puts an entry that only moved with the others the same move took.
fn gather_move(moves: &mut Vec<Move>, (turn, by): ([f64; 9], [f64; 3]), path: String) {
    let near = |one: &[f64], other: &[f64], tolerance: f64| {
        (one.iter().zip(other)).all(|(one, other)| (one - other).abs() <= tolerance)
    };
    let known = moves.iter_mut().rev().take(64).find(|known| {
        near(&known.turn, &turn, SAME_MOVE_TURN) && near(&known.by, &by, SAME_MOVE_STUDS)
    });
    match known {
        Some(known) => known.paths.push(path),
        None => moves.push(Move {
            turn,
            by,
            paths: vec![path],
        }),
    }
}

/// `Workspace.Map.Tree and 33 more moved by 10,0,5`: of what moved together
/// the instances above the others are named.
fn move_line(one: Move) -> String {
    let mut named: Vec<&String> = Vec::new();
    for path in &one.paths {
        if !(named.iter()).any(|above| {
            path.strip_prefix(above.as_str())
                .is_some_and(|rest| rest.starts_with('.'))
        }) {
            named.push(path);
        }
    }
    let count = named.len();
    let mut line = (named.iter().take(6))
        .map(|path| path.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let rest = one.paths.len() - count.min(6);
    if rest > 0 {
        let _ = write!(line, " and {rest} more");
    }
    let straight = (one.turn.iter().enumerate()).all(|(index, value)| {
        (value - f64::from(u8::from(index % 4 == 0))).abs() <= SAME_MOVE_TURN
    });
    if straight {
        let by = one.by.map(|studs| {
            let studs = (studs * 100.0).round() / 100.0;
            value_text(&json!(studs + 0.0), Place::Row)
        });
        let _ = write!(line, " moved by {}", by.join(","));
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

#[derive(Default)]
struct Parts {
    scripts: Vec<Script>,
    instances: Vec<String>,
    moves: Vec<Move>,
}

impl Parts {
    fn script_of(&mut self, entry: &Value, side: &str, only_in: &str) -> bool {
        let Some(lines) = entry.get("lines").and_then(Value::as_array) else {
            return false;
        };
        let (path, class) = at(entry, side).unwrap_or_default();
        let count = match lines.len() {
            1 => "1 line".to_string(),
            count => format!("{count} lines"),
        };
        self.scripts.push(Script {
            title: format!("only in {only_in}: {path} ({class}, {count})"),
            lines: strings(lines),
            indent: "  ",
        });
        true
    }

    fn one_sided(&mut self, entry: &Value, side: &str, only_in: &str) {
        let is_script = self.script_of(entry, side, only_in);
        let inside = entry["inside"].as_object();
        if !is_script || inside.is_some() {
            let (path, class) = at(entry, side).unwrap_or_default();
            let inside = inside.map_or_else(String::new, |inside| format!(", {}", counted(inside)));
            self.instances
                .push(format!("only in {only_in}: {path} ({class}{inside})"));
        }
        for script in entry["scripts"].as_array().into_iter().flatten() {
            self.script_of(script, side, only_in);
        }
    }

    fn both(&mut self, entry: &Value) {
        let (path, class) = at(entry, "after").unwrap_or_default();
        if let Some(one) = only_moved(entry) {
            return gather_move(&mut self.moves, one, path);
        }
        let (was, was_class) = at(entry, "before").unwrap_or_default();
        let mut words = Vec::new();
        if was != path {
            words.push(format!("was {was}"));
        }
        if was_class != class {
            words.push(format!("was a {was_class}"));
        }
        let mut lines = None;
        for (key, attribute) in [("properties", false), ("attributes", true)] {
            for field in entry[key].as_array().into_iter().flatten() {
                match field.get("lines").and_then(Value::as_array) {
                    Some(changed) => lines = Some(strings(changed)),
                    None => words.push(field_text(class, field, attribute)),
                }
            }
        }
        let mut title = match path == class {
            true => path,
            false => format!("{path} ({class})"),
        };
        if !words.is_empty() {
            let _ = write!(title, ": {}", words.join("; "));
        }
        match lines {
            Some(lines) => self.scripts.push(Script {
                title,
                lines,
                indent: "",
            }),
            None => self.instances.push(title),
        }
    }
}

fn strings(values: &[Value]) -> Vec<String> {
    (values.iter())
        .filter_map(|value| value.as_str().map(str::to_string))
        .collect()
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
    if result["matches"] == true {
        return format!("{before} and {after} hold the same");
    }
    let mut parts = Parts::default();
    for entry in result["differences"].as_array().into_iter().flatten() {
        match entry["kind"].as_str() {
            Some("added") => parts.one_sided(entry, "after", after),
            Some("removed") => parts.one_sided(entry, "before", before),
            _ => parts.both(entry),
        }
    }
    let mut text = format!("- {before}  + {after}\n");
    let instances = (parts.moves.into_iter().map(move_line))
        .chain(parts.instances)
        .collect::<Vec<_>>();
    script_lines(
        parts.scripts,
        limit.map_or(usize::MAX, |_| SCRIPT_LINES),
        &mut text,
    );
    let shown = limit.unwrap_or(usize::MAX);
    for line in instances.iter().take(shown) {
        let _ = writeln!(text, "{line}");
    }
    if instances.len() > shown {
        let more = instances.len() - shown;
        let _ = writeln!(text, "… {more} more instances, --all prints them");
    }
    let unread = left_out(result);
    text.push_str("Everything else is the same");
    if !unread.is_empty() {
        let _ = write!(text, "; not compared: {unread}");
    }
    text
}

fn left_out(result: &Value) -> String {
    let mut names = BTreeMap::new();
    for key in ["notCapturedProjectProperties", "oneSidedProperties"] {
        for (name, count) in result[key].as_object().into_iter().flatten() {
            *names.entry(name.as_str()).or_insert(0) += count.as_u64().unwrap_or_default();
        }
    }
    let mut shown = names.keys().take(8).copied().collect::<Vec<_>>();
    if names.len() > 8 {
        shown.push("…");
    }
    shown.join(", ")
}
