//! The text forms of `rbx tr`, `rbx f` and `rbx in`.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use ahash::AHashMap;
use anyhow::{Context, Result};
use serde_json::Value;

use crate::app::output::OutputMode;
use crate::bytecode::explorer::{
    BytecodeNodeProjection, TextForm, drop_unseen_colors, numbered_name, path_of_names,
    text_form_prints_fields,
};
use crate::bytecode::target::{follows_in_run, run_name};
use crate::bytecode::value_text::{Place, field_texts, value_text};
use crate::rbx::decode::rbx_reflection_class_is_a;
use crate::settings::bytecode::{
    SETTINGS_BINARY_VERSION, SettingsBytecode, SettingsBytecodeInstance,
};

/// What instances print after their class: the properties, attributes and
/// tags a caller asked for, as one row of fields by instance index. An
/// instance without an entry prints nothing more.
pub(super) type RowFields = HashMap<usize, String>;

/// Whether a tree or a search prints as text: in an uncaptured text-mode run
/// with compact keys that asks for the form's own fields (`default_fields`),
/// or for those and properties, attributes or tags. Else the JSON records are
/// due.
pub(super) fn prints_rows(
    mode: OutputMode,
    requested: &str,
    default_fields: &str,
    form: TextForm,
) -> bool {
    mode.uses_short_keys()
        && crate::app::output::prints_text()
        && (requested == default_fields || text_form_prints_fields(requested, form))
}

/// The row fields of the instances a tree or a search lists.
pub(super) fn row_fields(
    projection: &BytecodeNodeProjection<'_>,
    requested: &str,
    default_fields: &str,
    indices: &[usize],
) -> RowFields {
    match requested == default_fields {
        true => RowFields::new(),
        false => projected_row_fields(projection, indices),
    }
}

fn projected_row_fields(projection: &BytecodeNodeProjection<'_>, indices: &[usize]) -> RowFields {
    indices
        .iter()
        .filter_map(|index| {
            let fields = field_texts(
                projection.row_properties(*index).as_ref(),
                projection.attributes(*index).as_ref(),
                Place::Row,
            );
            (!fields.is_empty()).then(|| (*index, fields.join(" ")))
        })
        .collect()
}

/// Whether `rbx in` prints text (`inspect_text`): in an uncaptured text-mode
/// run with compact keys that asks for properties, attributes or tags and no
/// record field these lines do not state.
pub(super) fn prints_inspected(mode: OutputMode, requested: &str) -> bool {
    mode.uses_short_keys()
        && crate::app::output::prints_text()
        && text_form_prints_fields(requested, TextForm::Paths)
}

/// An inspected instance as text: `path Class`, then one line per property
/// (`Name=value`) and attribute (`@Name=value`) and a line of `#tag` words.
/// Where every property is asked for, a last line says how to read the
/// instances below.
pub(super) fn inspect_text(projection: &BytecodeNodeProjection<'_>, index: usize) -> String {
    let path = projection.path(index);
    let class_name = &projection.document.instances[index].class_name;
    let mut block = format!("{path} {class_name}");
    for field in field_texts(
        projection.properties(index).as_ref(),
        projection.attributes(index).as_ref(),
        Place::Line,
    ) {
        block.push('\n');
        block.push_str(&field);
    }
    let below = projection.children_by_parent[index].len();
    if below > 0 && projection.shows_all_properties() {
        let is_ui = path.starts_with("StarterGui.")
            || rbx_reflection_database::get()
                .is_ok_and(|database| rbx_reflection_class_is_a(database, class_name, "GuiBase2d"));
        let plain = |ch: char| ch.is_alphanumeric() || matches!(ch, '.' | '_' | '-');
        let path = match path.as_str() {
            path if path.chars().all(plain) => path.to_string(),
            path if path.contains('"') => format!("'{path}'"),
            path => format!("\"{path}\""),
        };
        block.push_str(&if is_ui {
            format!("\n+{below} below: rbx ui {path}")
        } else {
            format!("\n+{below} below: rbx tr {path} -F tree,props")
        });
    }
    block
}

/// One match of a search as it prints: `path Class` and then its row fields.
pub(crate) struct MatchLine<'a> {
    parent: String,
    own: String,
    class_name: &'a str,
    fields: Option<&'a String>,
}

impl<'a> MatchLine<'a> {
    /// `names` lead to the instance; `before_fields` is whether some match has
    /// row fields.
    pub(crate) fn new(
        mut names: Vec<(&str, Option<usize>)>,
        class_name: &'a str,
        fields: Option<&'a String>,
        before_fields: bool,
    ) -> Self {
        let plain = (names.iter()).all(|(name, _)| plain_name(name, before_fields));
        let (parent, own) = match names.pop() {
            Some(own) if plain && !names.is_empty() => (path_of_names(&names), numbered_name(own)),
            own => {
                names.extend(own);
                (String::new(), path_of_names(&names))
            }
        };
        Self {
            parent,
            own,
            class_name,
            fields,
        }
    }
}

/// Search matches as text; those in a row under one parent print the parent's
/// path once, as `path:`, and then one indented `Name Class` line each.
pub(crate) fn match_lines(lines: &[MatchLine<'_>]) -> String {
    let mut text = String::new();
    for group in lines.chunk_by(|left, right| left.parent == right.parent) {
        let parent = &group[0].parent;
        let lead = match (parent.as_str(), group.len()) {
            ("", _) => String::new(),
            (_, 1) => format!("{parent}."),
            _ => {
                let _ = writeln!(text, "{parent}:");
                " ".to_string()
            }
        };
        for line in group {
            let _ = write!(text, "{lead}{} {}", line.own, line.class_name);
            end_line(&mut text, line.fields);
        }
    }
    text.truncate(text.trim_end().len());
    text
}

/// A shown child of one parent with the lines of its shown subtree, or a run
/// of look-alike children folded into one.
struct Row {
    index: usize,
    /// The children named with the next numbers.
    numbered: Vec<usize>,
    first_ordinal: usize,
    last_ordinal: usize,
    /// No sibling has its name.
    alone: bool,
    hidden_children: usize,
    subtree: String,
}

/// What a tree prints: a store, the instances the depth and the node limit
/// left in, and the row fields of each.
struct Tree<'a> {
    document: &'a SettingsBytecode,
    children_by_parent: &'a [Vec<usize>],
    shown: &'a HashSet<usize>,
    fields: &'a RowFields,
}

/// The shown part of the subtree under `root`, one instance per line as
/// `Name Class` and then its row fields, with one space of indent per level.
/// Siblings that share a name carry their ordinal as `Name[2]`, the form path
/// arguments take; siblings alike in name, class, hidden child count, row
/// fields and shown subtree fold into `Name[1-4]`, a run of three or more
/// numbered names into `Name1-4`, and ` +N` counts the children the depth or
/// the node limit left out.
pub(super) fn text_tree(
    document: &SettingsBytecode,
    children_by_parent: &[Vec<usize>],
    root: usize,
    shown: &HashSet<usize>,
    fields: &RowFields,
) -> String {
    let tree = Tree {
        document,
        children_by_parent,
        shown,
        fields,
    };
    let mut text = String::new();
    if root >= document.instances.len() {
        return text;
    }
    let name = &document.instances[root].name;
    tree.write_line(&mut text, 0, (root, name), None, tree.hidden_children(root));
    tree.write_children(&mut text, root, 1);
    text.truncate(text.trim_end().len());
    text
}

pub(crate) fn live_ui_text(inventory: &Value, include: &[String]) -> Result<String> {
    let items = inventory["items"]
        .as_array()
        .filter(|items| !items.is_empty() && items.iter().all(|item| item["n"].is_string()))
        .context("The connected Studio runs an older Renium plugin than `rbx ui TARGET` needs; restart Studio to load the installed one")?;
    let mut document = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: Vec::new(),
    };
    let mut children_by_parent = vec![Vec::new(); items.len()];
    let mut fields = RowFields::new();
    let mut runs = Vec::new();
    let count = |value: &Value| value.as_f64().map(|count| count as usize);
    let every_reason = include.iter().any(|group| group == "visibility");
    for (index, item) in items.iter().enumerate() {
        let text = |key: &str| item[key].as_str().unwrap_or_default().to_string();
        let value = |key: &str| Some(value_text(item.get(key)?, Place::Row));
        let parent = count(&item["parent"]).filter(|parent| *parent < index);
        let alike = count(&item["alike"]).unwrap_or(1);
        if let Some(parent) = parent {
            children_by_parent[parent].extend(std::iter::repeat_n(index, alike));
        }
        if alike > 1 {
            runs.push(format!("{}[1-{alike}]", text("n")));
        }
        document.instances.push(SettingsBytecodeInstance::new(
            text("id"),
            text("n"),
            text("c"),
            parent,
        ));
        let mut props = item.get("props").cloned();
        if let Some(props) = props.as_mut().and_then(Value::as_object_mut) {
            drop_unseen_colors(props);
        }
        let mut row = field_texts(props.as_ref(), None, Place::Row);
        if let (Some(width), Some(height)) = (value("w"), value("h")) {
            row.push(match (value("x"), value("y")) {
                (Some(x), Some(y)) => format!("px={width}x{height}@{x},{y}"),
                _ => format!("px={width}x{height}"),
            });
        }
        if let Some(reason) = item.get("reason").filter(|_| index == 0 || every_reason) {
            row.push(format!("unseen={}", value_text(reason, Place::Row)));
        } else if item["visible"] == true && item["onScreen"] == false {
            row.push("offscreen".to_string());
        }
        row.extend(
            ["content", "cell", "grid", "canvas", "window", "overlaps"]
                .into_iter()
                .filter_map(|key| Some(format!("{key}={}", value(key)?))),
        );
        if !row.is_empty() {
            fields.insert(index, row.join(" "));
        }
    }
    for (item, children) in items.iter().zip(&mut children_by_parent) {
        let unlisted = count(&item["more"]).unwrap_or(0);
        children.extend(std::iter::repeat_n(usize::MAX, unlisted));
    }
    let shown = (0..items.len()).collect();
    let mut text = text_tree(&document, &children_by_parent, 0, &shown, &fields);
    if !runs.is_empty() {
        let _ = write!(
            text,
            "\nwithout text or buttons, shown by their first: {}",
            runs.join(", ")
        );
    }
    if inventory["truncated"] == true {
        let _ = write!(
            text,
            "\n{} shown, the limit; --limit N for more",
            items.len()
        );
    }
    if let Some(wrong) = inventory["looksWrong"].as_array() {
        text.push_str("\nlooks wrong:");
        for line in wrong.iter().filter_map(Value::as_str) {
            let _ = write!(text, "\n  {line}");
        }
    }
    Ok(text)
}

impl Tree<'_> {
    fn children_of(&self, index: usize) -> &[usize] {
        self.children_by_parent
            .get(index)
            .map_or(&[][..], Vec::as_slice)
    }

    fn hidden_children(&self, index: usize) -> usize {
        self.children_of(index)
            .iter()
            .filter(|child| !self.shown.contains(child))
            .count()
    }

    fn write_children(&self, text: &mut String, parent: usize, depth: usize) {
        let name = |index: usize| self.document.instances[index].name.as_str();
        for row in self.rows(parent, depth) {
            let ordinals = (!row.alone).then_some((row.first_ordinal, row.last_ordinal));
            let mut write = |index: usize, name: &str| {
                self.write_line(text, depth, (index, name), ordinals, row.hidden_children);
                text.push_str(&row.subtree);
            };
            if let [_, .., last] = row.numbered[..] {
                write(row.index, &run_name(name(row.index), name(last)));
                continue;
            }
            for index in std::iter::once(row.index).chain(row.numbered) {
                write(index, name(index));
            }
        }
    }

    fn rows(&self, parent: usize, depth: usize) -> Vec<Row> {
        /// The children with one name.
        #[derive(Default)]
        struct Namesakes {
            count: usize,
            passed: usize,
            /// The row that the last one passed is in.
            row: Option<usize>,
        }
        let children = self.children_of(parent);
        let mut named = AHashMap::<&str, Namesakes>::new();
        for instance in (children.iter()).filter_map(|child| self.document.instances.get(*child)) {
            named.entry(&instance.name).or_default().count += 1;
        }
        let mut rows: Vec<Row> = Vec::new();
        for child in children.iter().copied() {
            let Some(instance) = self.document.instances.get(child) else {
                continue;
            };
            let namesakes = named.entry(&instance.name).or_default();
            namesakes.passed += 1;
            if !self.shown.contains(&child) {
                namesakes.row = None;
                continue;
            }
            if let Some(run) = rows.last_mut().filter(|run| run.index == child) {
                run.last_ordinal += 1;
                continue;
            }
            let ordinal = namesakes.passed;
            let alone = namesakes.count == 1;
            let hidden_children = self.hidden_children(child);
            let mut subtree = String::new();
            self.write_children(&mut subtree, child, depth + 1);
            let alike = |row: &&mut Row| {
                let first = &self.document.instances[row.index];
                first.class_name == instance.class_name
                    && row.hidden_children == hidden_children
                    && self.fields.get(&row.index) == self.fields.get(&child)
                    && row.subtree == subtree
            };
            let before = namesakes.row.map(|row| &mut rows[row]);
            if let Some(run) = before.filter(alike) {
                run.last_ordinal = ordinal;
                continue;
            }
            if let Some(previous) = rows.last_mut() {
                let last = *previous.numbered.last().unwrap_or(&previous.index);
                let before = &self.document.instances[last];
                if before.class_name == instance.class_name
                    && previous.hidden_children == hidden_children
                    && self.fields.get(&previous.index) == self.fields.get(&child)
                    && previous.subtree == subtree
                    && previous.alone
                    && alone
                    && follows_in_run(&instance.name, &before.name)
                {
                    previous.numbered.push(child);
                    continue;
                }
            }
            namesakes.row = Some(rows.len());
            rows.push(Row {
                index: child,
                numbered: Vec::new(),
                first_ordinal: ordinal,
                last_ordinal: ordinal,
                alone,
                hidden_children,
                subtree,
            });
        }
        rows
    }

    fn write_line(
        &self,
        text: &mut String,
        depth: usize,
        (index, name): (usize, &str),
        ordinals: Option<(usize, usize)>,
        hidden_children: usize,
    ) {
        let instance = &self.document.instances[index];
        let fields = self.fields.get(&index);
        text.extend(std::iter::repeat_n(' ', depth));
        if plain_name(name, fields.is_some()) {
            text.push_str(name);
        } else {
            text.push_str(&serde_json::Value::from(name).to_string());
        }
        match ordinals {
            Some((first, last)) if first != last => {
                let _ = write!(text, "[{first}-{last}]");
            }
            Some((first, _)) => {
                let _ = write!(text, "[{first}]");
            }
            None => {}
        }
        text.push(' ');
        text.push_str(&instance.class_name);
        if hidden_children > 0 {
            let _ = write!(text, " +{hidden_children}");
        }
        end_line(text, fields);
    }
}

fn end_line(text: &mut String, fields: Option<&String>) {
    if let Some(fields) = fields {
        text.push(' ');
        text.push_str(fields);
    }
    text.push('\n');
}

/// A name that reads unambiguously without quotes at the start of a line: a
/// bracket in a name would read as the ordinal a line adds and, on a line
/// that goes on with fields, an equals sign as the first of them.
fn plain_name(name: &str, before_fields: bool) -> bool {
    let reads_as_a_field = before_fields && name.contains('=');
    !name.is_empty()
        && name.trim() == name
        && !name.contains(['\n', '\r', '"', ':', '[', ']'])
        && !reads_as_a_field
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::paths::StorePaths;
    use serde_json::json;

    fn shop() -> Value {
        let card = |x: i64| json!({"n": "Card", "c": "Frame", "parent": 1, "more": 3, "visible": true, "onScreen": true, "w": 200, "h": 80, "x": x, "y": 300, "props": []});
        json!({"ok": true, "truncated": false, "items": [
            {"n": "Shop", "c": "ScreenGui", "props": {"DisplayOrder": 2}},
            {
                "n": "Window", "c": "ScrollingFrame", "parent": 0, "visible": true, "onScreen": true,
                "w": 900, "h": 600, "x": 640, "y": 360, "canvas": [900, 1200],
                "props": {"Size": {"_type": "UDim2", "xScale": 0, "xOffset": 900, "yScale": 0, "yOffset": 600}},
            },
            {
                "n": "Title", "c": "TextLabel", "parent": 1, "visible": true, "onScreen": false,
                "w": 300, "h": 40, "x": 1400, "y": 60, "reason": "its center 1400,60 is outside the 1280x720 screen",
                "props": {"Text": "Item Shop"},
            },
            card(640),
            card(640),
            card(860),
        ]})
    }

    #[test]
    fn an_instance_shown_with_every_property_says_how_to_read_what_is_below_it() {
        let instance = |name: &str, class_name: &str, parent: Option<usize>| {
            SettingsBytecodeInstance::new(
                name.to_string(),
                name.to_string(),
                class_name.to_string(),
                parent,
            )
        };
        let document = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![
                instance("ServerStorage", "ServerStorage", None),
                instance("Item Card", "Frame", Some(0)),
                instance("Buy", "TextButton", Some(1)),
                instance("Pets", "Folder", Some(0)),
                instance("Cat", "Model", Some(3)),
            ],
        };
        let paths = StorePaths::default();
        let shown = |field: &str| {
            let fields = HashSet::from([field.to_string()]);
            let projection = BytecodeNodeProjection {
                document: &document,
                children_by_parent: &[vec![1, 3], vec![2], vec![], vec![4], vec![]],
                paths: Some(&paths),
                canonical_settings_ids_by_index: &[],
                source_paths_by_index: &[],
                mode: crate::app::output::OutputMode::Compact,
                fields: Some(&fields),
            };
            [1, 2, 3]
                .map(|index| inspect_text(&projection, index))
                .join("\n\n")
        };
        assert_eq!(
            shown("props"),
            "ServerStorage.Item Card Frame\n+1 below: rbx ui \"ServerStorage.Item Card\"\n\nServerStorage.Item Card.Buy TextButton\n\nServerStorage.Pets Folder\n+1 below: rbx tr ServerStorage.Pets -F tree,props"
        );
        assert!(!shown("size").contains("below"));
    }

    #[test]
    fn a_row_leaves_out_what_a_new_instance_has() {
        let mut part = SettingsBytecodeInstance::new(
            "door".to_string(),
            "Door".to_string(),
            "Part".to_string(),
            None,
        );
        part.properties = json!({
            "Anchored": true, "Archivable": true, "CanCollide": true, "ExplorerIconContent": "",
            "BottomSurface": "Smooth", "TopSurface": "Studs", "Transparency": 0,
        })
        .as_object()
        .cloned()
        .unwrap();
        let document = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![part],
        };
        let shown = |fields: &[&str], mode: OutputMode| {
            let fields = fields.iter().map(|field| field.to_string()).collect();
            let projection = BytecodeNodeProjection {
                document: &document,
                children_by_parent: &[vec![]],
                paths: None,
                canonical_settings_ids_by_index: &[],
                source_paths_by_index: &[],
                mode,
                fields: Some(&fields),
            };
            projected_row_fields(&projection, &[0]).remove(&0).unwrap()
        };
        assert_eq!(
            shown(&["props"], OutputMode::Compact),
            "Anchored=true TopSurface=Studs"
        );
        assert_eq!(
            shown(&["props", "CanCollide"], OutputMode::Compact),
            "Anchored=true CanCollide=true TopSurface=Studs"
        );
        assert_eq!(
            shown(&["Transparency"], OutputMode::Compact),
            "Transparency=0"
        );
        assert!(shown(&["props"], OutputMode::Full).contains("Archivable=true"));
    }

    #[test]
    fn a_running_clients_ui_prints_as_a_tree_with_its_values_and_pixels() {
        assert_eq!(
            live_ui_text(&shop(), &[]).unwrap(),
            "Shop ScreenGui DisplayOrder=2\n Window ScrollingFrame Size={0,900},{0,600} px=900x600@640,360 canvas=[900,1200]\n  Title TextLabel Text=\"Item Shop\" px=300x40@1400,60 offscreen\n  Card[1-2] Frame +3 px=200x80@640,300\n  Card[3] Frame +3 px=200x80@860,300"
        );
        let mut cut = shop();
        cut["truncated"] = json!(true);
        let text = live_ui_text(&cut, &["visibility".to_string()]).unwrap();
        assert!(
            text.contains("@1400,60 unseen=\"its center 1400,60 is outside the 1280x720 screen\""),
            "{text}"
        );
        assert!(
            text.ends_with("\n6 shown, the limit; --limit N for more"),
            "{text}"
        );
        let row = |name: &str| json!({"n": name, "c": "Frame", "parent": 0, "props": []});
        let rows = ["Row09", "Row10", "Row11", "Tab1", "Tab2"].map(row);
        let list = [&[json!({"n": "List", "c": "Folder"})], &rows[..]].concat();
        assert_eq!(
            live_ui_text(&json!({ "items": list }), &[]).unwrap(),
            "List Folder\n Row09-11 Frame\n Tab1 Frame\n Tab2 Frame"
        );
        let rows = ["Wedge A", "Wedge B", "Wedge A", "Top", "Wedge B"].map(row);
        let list = [&[json!({"n": "Tower", "c": "Folder"})], &rows[..]].concat();
        assert_eq!(
            live_ui_text(&json!({ "items": list }), &[]).unwrap(),
            "Tower Folder\n Wedge A[1-2] Frame\n Wedge B[1-2] Frame\n Top Frame"
        );
        let row = |name: &str, alike: Value| json!({"n": name, "c": "Frame", "parent": 0, "alike": alike, "props": []});
        let list = [
            json!({"n": "Shop", "c": "Folder"}),
            row("Ray", json!(142)),
            row("Card", Value::Null),
            json!({"n": "Corner", "c": "UICorner", "parent": 1}),
        ];
        assert_eq!(
            live_ui_text(&json!({ "items": list }), &[]).unwrap(),
            "Shop Folder\n Ray[1-142] Frame\n  Corner UICorner\n Card Frame\nwithout text or buttons, shown by their first: Ray[1-142]"
        );
        let mut bent = shop();
        bent["looksWrong"] = json!(["Shop.Window.Title: text is 9 px wider than its box"]);
        let text = live_ui_text(&bent, &[]).unwrap();
        assert!(
            text.ends_with("\nlooks wrong:\n  Shop.Window.Title: text is 9 px wider than its box"),
            "{text}"
        );
    }

    #[test]
    fn a_target_outside_the_screen_guis_prints_its_size_alone_and_a_hidden_one_says_why() {
        let one = |item: Value| live_ui_text(&json!({"items": [item]}), &[]).unwrap();
        assert_eq!(
            one(json!({"n": "Card", "c": "Frame", "w": 90, "h": 40, "props": []})),
            "Card Frame px=90x40"
        );
        assert_eq!(
            one(
                json!({"n": "Buy", "c": "TextButton", "visible": false, "onScreen": true, "reason": "Shop has Enabled=false", "w": 9, "h": 9, "x": 5, "y": 5})
            ),
            "Buy TextButton px=9x9@5,5 unseen=\"Shop has Enabled=false\""
        );
    }

    #[test]
    fn a_listing_from_an_older_plugin_says_to_restart_studio() {
        for items in [json!([]), json!([{"p": "Shop.Buy", "c": "TextButton"}])] {
            let error = live_ui_text(&json!({"items": items}), &[]).unwrap_err();
            assert!(error.to_string().contains("restart Studio"), "{error}");
        }
    }
}
