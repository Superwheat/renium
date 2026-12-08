//! The text forms of `rbx tr`, `rbx f` and `rbx in`.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use crate::bytecode::explorer::{
    BytecodeNodeProjection, TextForm, compact_path_string, text_form_prints_fields,
};
use crate::bytecode::value_text::{Place, field_texts};
use crate::settings::bytecode::SettingsBytecode;

/// What instances print after their class: the properties, attributes and
/// tags a caller asked for, as one row of fields by instance index. An
/// instance without an entry prints nothing more.
pub(super) type RowFields = HashMap<usize, String>;

/// The row fields of the listed instances for a tree or a search printed as
/// text, or `None` when the JSON records are due: text is for an uncaptured
/// text-mode run with compact keys that asks for the form's own fields
/// (`default_fields`), or for those and properties, attributes or tags.
pub(super) fn row_fields(
    projection: &BytecodeNodeProjection<'_>,
    requested: &str,
    default_fields: &str,
    form: TextForm,
    indices: &[usize],
) -> Option<RowFields> {
    if !projection.mode.uses_short_keys() || !crate::app::output::prints_text() {
        return None;
    }
    if requested == default_fields {
        return Some(RowFields::new());
    }
    text_form_prints_fields(requested, form).then(|| projected_row_fields(projection, indices))
}

fn projected_row_fields(projection: &BytecodeNodeProjection<'_>, indices: &[usize]) -> RowFields {
    indices
        .iter()
        .filter_map(|index| {
            let fields = field_texts(
                projection.properties(*index).as_ref(),
                projection.attributes(*index).as_ref(),
                Place::Row,
            );
            (!fields.is_empty()).then(|| (*index, fields.join(" ")))
        })
        .collect()
}

/// Inspected instances as text: `path Class`, then one line per property
/// (`Name=value`) and attribute (`@Name=value`) and a line of `#tag` words;
/// an empty line parts two instances. `None` when the JSON records are due:
/// the run is not an uncaptured text-mode one with compact keys, the request
/// names no property, attribute or tag or a record field these lines do not
/// state, or a path does not fit the dotted form.
pub(super) fn inspect_text(
    projection: &BytecodeNodeProjection<'_>,
    requested: &str,
    indices: &[usize],
) -> Option<String> {
    if !projection.mode.uses_short_keys()
        || !crate::app::output::prints_text()
        || !text_form_prints_fields(requested, TextForm::Paths)
    {
        return None;
    }
    inspect_blocks(projection, indices)
}

fn inspect_blocks(projection: &BytecodeNodeProjection<'_>, indices: &[usize]) -> Option<String> {
    let mut blocks = Vec::new();
    for index in indices {
        let segments = projection.path_segments_by_index.get(*index)?.as_deref()?;
        if segments.iter().any(|segment| !plain_name(segment, true)) {
            return None;
        }
        let ordinals = projection
            .path_ordinals_by_index
            .get(*index)
            .and_then(|ordinals| ordinals.as_deref());
        let mut block = format!(
            "{} {}",
            compact_path_string(segments, ordinals)?,
            projection.document.instances.get(*index)?.class_name
        );
        for field in field_texts(
            projection.properties(*index).as_ref(),
            projection.attributes(*index).as_ref(),
            Place::Line,
        ) {
            block.push('\n');
            block.push_str(&field);
        }
        blocks.push(block);
    }
    Some(blocks.join("\n\n"))
}

struct MatchLine<'a> {
    parent: String,
    own: String,
    class_name: &'a str,
    fields: Option<&'a String>,
}

/// Search matches as text and a last line when the search stopped at `limit`
/// (0 is no limit). A match prints as `path Class` and then its row fields;
/// matches in a row under one parent print the parent's path once, as
/// `path:`, and then one indented `Name Class` line each. `None` when a
/// match has a path the dotted form cannot hold.
pub(super) fn match_lines(
    document: &SettingsBytecode,
    path_segments_by_index: &[Option<Vec<String>>],
    path_ordinals_by_index: &[Option<Vec<usize>>],
    matches: &[usize],
    limit: usize,
    fields: &RowFields,
) -> Option<String> {
    if matches.is_empty() {
        return Some("no matches".to_string());
    }
    let before_fields = !fields.is_empty();
    let mut lines = Vec::new();
    for index in matches {
        let segments = path_segments_by_index.get(*index)?.as_deref()?;
        let ordinals = path_ordinals_by_index
            .get(*index)
            .and_then(|ordinals| ordinals.as_deref());
        let (name, parents) = segments.split_last()?;
        let ordinal = ordinals
            .and_then(|ordinals| ordinals.get(parents.len()))
            .copied()
            .unwrap_or(1);
        let parent = match parents {
            [] => String::new(),
            parents => compact_path_string(parents, ordinals)?,
        };
        if segments
            .iter()
            .any(|segment| !plain_name(segment, before_fields))
        {
            return None;
        }
        lines.push(MatchLine {
            parent,
            own: compact_path_string(std::slice::from_ref(name), Some(&[ordinal]))?,
            class_name: &document.instances.get(*index)?.class_name,
            fields: fields.get(index),
        });
    }
    let mut text = String::new();
    let mut start = 0;
    while start < lines.len() {
        let parent = &lines[start].parent;
        let end = lines[start..]
            .iter()
            .position(|line| line.parent != *parent)
            .map_or(lines.len(), |offset| start + offset);
        if end - start > 1 && !parent.is_empty() {
            let _ = writeln!(text, "{parent}:");
            for line in &lines[start..end] {
                let _ = write!(text, " {} {}", line.own, line.class_name);
                end_line(&mut text, line.fields);
            }
        } else {
            let separator = if parent.is_empty() { "" } else { "." };
            for line in &lines[start..end] {
                let _ = write!(text, "{parent}{separator}{} {}", line.own, line.class_name);
                end_line(&mut text, line.fields);
            }
        }
        start = end;
    }
    if limit > 0 && matches.len() >= limit {
        let _ = writeln!(text, "{limit} shown, the limit; --all or -l N for more");
    }
    text.truncate(text.trim_end().len());
    Some(text)
}

/// A shown child of one parent with the lines of its shown subtree, or a run
/// of look-alike children folded into one.
struct Row {
    index: usize,
    first_ordinal: usize,
    last_ordinal: usize,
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
/// A later sibling of the same name carries its ordinal as `Name[2]`, the
/// form path arguments take; a run of siblings alike in name, class, hidden
/// child count, row fields and shown subtree folds into `Name[1-4]`, and
/// ` +N` counts the children the depth or the node limit left out.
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
    tree.write_line(&mut text, 0, root, None, tree.hidden_children(root));
    tree.write_children(&mut text, root, 1);
    text.truncate(text.trim_end().len());
    text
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
        for row in self.rows(parent, depth) {
            self.write_line(
                text,
                depth,
                row.index,
                Some((row.first_ordinal, row.last_ordinal)),
                row.hidden_children,
            );
            text.push_str(&row.subtree);
        }
    }

    fn rows(&self, parent: usize, depth: usize) -> Vec<Row> {
        let children = self.children_of(parent);
        let mut rows: Vec<Row> = Vec::new();
        for (position, child) in children.iter().copied().enumerate() {
            let Some(instance) = self.document.instances.get(child) else {
                continue;
            };
            if !self.shown.contains(&child) {
                continue;
            }
            let ordinal = children[..position]
                .iter()
                .filter(|other| {
                    self.document
                        .instances
                        .get(**other)
                        .is_some_and(|sibling| sibling.name == instance.name)
                })
                .count()
                + 1;
            let hidden_children = self.hidden_children(child);
            let mut subtree = String::new();
            self.write_children(&mut subtree, child, depth + 1);
            if let Some(previous) = rows.last_mut() {
                let before = &self.document.instances[previous.index];
                if previous.last_ordinal + 1 == ordinal
                    && previous.hidden_children == hidden_children
                    && before.name == instance.name
                    && before.class_name == instance.class_name
                    && self.fields.get(&previous.index) == self.fields.get(&child)
                    && previous.subtree == subtree
                {
                    previous.last_ordinal = ordinal;
                    continue;
                }
            }
            rows.push(Row {
                index: child,
                first_ordinal: ordinal,
                last_ordinal: ordinal,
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
        index: usize,
        ordinals: Option<(usize, usize)>,
        hidden_children: usize,
    ) {
        let instance = &self.document.instances[index];
        let fields = self.fields.get(&index);
        text.extend(std::iter::repeat_n(' ', depth));
        if plain_name(&instance.name, fields.is_some()) {
            text.push_str(&instance.name);
        } else {
            text.push_str(&serde_json::Value::String(instance.name.clone()).to_string());
        }
        match ordinals {
            Some((first, last)) if first != last => {
                let _ = write!(text, "[{first}-{last}]");
            }
            Some((first, _)) if first > 1 => {
                let _ = write!(text, "[{first}]");
            }
            _ => {}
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
