//! A store as lines of text, which Git keeps in a repository in place of the
//! binary file (`project::git_filter`): what changed in a place then shows,
//! merges and is blamed line by line wherever text does, also on GitHub.
//!
//! ```text
//! # Renium store
//! Workspace [Workspace] 1
//!   Gravity = 196.2
//! Workspace/Door [Part] 1f in 1 3a18acbf34fde4100b405f7c00000a1b
//!   CFrame = CFrame(4, 0.5, -12)
//!   Color = Color3.fromRGB(163, 162, 165)
//!   PhysicalConfigData = SharedString(data 9be01c7a52d4e8f0, 2.1 KB)
//!   @Owner = Ref(3a18acbf34fde4100b405f7c00000a2c, "Shop")
//! $data 9be01c7a52d4e8f0
//!   Q1NHUEhTCAAAAAIAKLUv...
//! ```
//!
//! - The first line of an instance names its path, class, id, the id of its
//!   parent and its UniqueId. It starts the line, so Git and GitHub name it
//!   above each change. The parent is the instance with that id wherever it
//!   stands, for a merge by lines may leave an instance below another one than
//!   the branch that wrote it had there.
//! - A reference names its target by its UniqueId, for two sessions of Studio
//!   can give the same id. Where the target has none of its own, it is the id.
//! - `\` stands before a character of a name that would read as something
//!   else.
//! - A number is what an f32 holds, an integer without a point, or a double
//!   with a `d` after it. Text of several lines stands below its `|`.
//! - A long binary payload stands once at the end, in lines cut where its
//!   content says, so that a change in the middle leaves the others alone. A
//!   line that is shorter compressed has a `~`.
//!
//! Reading the text gives the instances of the store in the order of their
//! tree, each value to the bit.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Write as _;

use ahash::{AHashMap, AHashSet};
use anyhow::{Context, Result, anyhow, bail, ensure};
use base64_fast::Engine as _;
use base64_fast::engine::general_purpose::STANDARD;
use rayon::prelude::*;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::EXTERNAL_SOURCE_MARKER;
use super::bytecode::{
    SETTINGS_BINARY_VERSION, SettingsBytecode, SettingsBytecodeInstance, blocks,
    decode_settings_bytecode_holding, encode_settings_bytecode_owned_over, for_each_reference_mut,
};
use super::equivalence::drop_settings_document;
use super::held;
use super::held::same_properties;
use super::tree::settings_children_by_parent;
use crate::app::profile;
use crate::project::package_links::COPY_IDENTITY_PROPERTIES;

const FIRST_LINE: &str = "# Renium store";
const DATA: &str = "$data ";
const UNIQUE_ID: &str = "UniqueId";
/// A longer base64 text stands at the end of the file.
const INLINE_BASE64: usize = 120;
const ROWS_TOGETHER: usize = 1_024;
/// The most bytes of a payload in one line.
const LONGEST_PIECE: usize = 6_144;
const PIECES_TOGETHER: usize = 256;

/// The types written as `Type(number, ...)`, with the fields of the numbers.
const NUMBERED: [(&str, &[&str]); 7] = [
    ("Vector2", &["x", "y"]),
    ("Vector3", &["x", "y", "z"]),
    ("UDim", &["scale", "offset"]),
    ("UDim2", &["xScale", "xOffset", "yScale", "yOffset"]),
    ("Color3", &["r", "g", "b"]),
    ("Rect", &["minX", "minY", "maxX", "maxY"]),
    ("NumberRange", &["min", "max"]),
];
const UNTURNED: [f64; 9] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];

/// Finds the payloads with these keys, each in its place, or `None` for it.
pub(crate) type FindData<'f> = &'f (dyn Fn(&[&str]) -> Vec<Option<String>> + Sync);

/// Whether a file is a store as text.
pub(crate) fn is_text_store(bytes: &[u8]) -> bool {
    bytes.starts_with(FIRST_LINE.as_bytes())
}

/// A store as its text gives it back: the instances in the order of their
/// tree.
fn document_of_store(bytes: &[u8]) -> Result<SettingsBytecode> {
    Ok(in_tree_order(decode_settings_bytecode_holding(bytes)?))
}

type Compared = fn(&SettingsBytecodeInstance, &SettingsBytecodeInstance) -> bool;

fn same_rows(one: SettingsBytecode, other: &SettingsBytecode, same: Compared) -> bool {
    let _span = profile::span("text compared");
    let all = one.instances.len() == other.instances.len()
        && (one.instances.par_iter())
            .zip(&other.instances)
            .all(|(one, other)| same(one, other));
    drop_settings_document(one);
    all
}

fn same_values_but_for_ids(one: &Map<String, Value>, other: &Map<String, Value>) -> bool {
    same_properties(one, other) || {
        let [one, other] = [one, other].map(|values| {
            let mut values = values.clone();
            values.retain(|name, _| !COPY_IDENTITY_PROPERTIES.contains(&&**name));
            values
        });
        same_properties(&one, &other)
    }
}

fn same_but_for_ids(one: &SettingsBytecodeInstance, other: &SettingsBytecodeInstance) -> bool {
    let [rest, others] = [one, other].map(|instance| {
        let about = (&instance.settings_id, &instance.name, &instance.class_name);
        (about, instance.parent_index, &instance.attributes)
    });
    rest == others && same_values_but_for_ids(&one.properties, &other.properties)
}

/// Whether two store files differ by nothing but the ids that Studio gives.
pub(crate) fn differ_by_ids_alone(one: &[u8], other: &[u8]) -> Result<bool> {
    let unlike = blocks::rows_unlike(one, other)?;
    Ok(unlike.is_some_and(|rows| {
        rows.iter().all(|(_, one, other)| {
            one.attributes == other.attributes
                && same_values_but_for_ids(&one.properties, &other.properties)
        })
    }))
}

/// Whether what Git holds, a text in whatever way a merge of lines left it or
/// a store file, says what a store file does but for the ids that Studio gives
/// what a push makes.
pub(crate) fn says_the_same(held: &[u8], store: &[u8], find_data: FindData) -> bool {
    let told = || -> Result<bool> {
        if !is_text_store(held) {
            return differ_by_ids_alone(held, store);
        }
        let read = document_of_text(std::str::from_utf8(held)?, find_data)?;
        let document = document_of_store(store)?;
        let same = same_rows(read.document, &document, same_but_for_ids);
        drop_settings_document(document);
        Ok(same)
    };
    told().unwrap_or(false)
}

/// The text of a store file, from which `store_of_text` surely gives the same
/// store.
pub(crate) fn text_of_store(bytes: &[u8]) -> Result<String> {
    let document = document_of_store(bytes)?;
    let text = written(&document);
    let read = document_of_text(&text, &|keys| vec![None; keys.len()]);
    let same = read.map(|read| same_rows(read.document, &document, PartialEq::eq));
    drop_settings_document(document);
    ensure!(same?, "The text of the store does not give the store back");
    Ok(text)
}

/// The text of a store file for a reader, without its payloads.
pub(crate) fn text_to_show(bytes: &[u8]) -> Result<String> {
    let document = document_of_store(bytes)?;
    let text = lines_and_data(&document).0.concat();
    drop_settings_document(document);
    Ok(text)
}

/// The store file of a text. `find_data` is asked for a payload the text
/// names and does not hold; what else a merge of lines left without a target
/// is told in `notes`.
pub(crate) fn store_of_text(
    bytes: &[u8],
    find_data: FindData,
    notes: &mut Vec<String>,
) -> Result<Vec<u8>> {
    let text = std::str::from_utf8(bytes).context("The text of the store is not UTF-8")?;
    let mut read = document_of_text(text, find_data)?;
    notes.append(&mut read.notes);
    encode_settings_bytecode_owned_over(read.document, false, None)
}

/// The text without the payloads at its end.
pub(crate) fn without_data(text: &str) -> &str {
    let data = memchr::memmem::find(text.as_bytes(), format!("\n{DATA}").as_bytes());
    data.map_or(text, |at| &text[..=at])
}

/// The payload `key` names in a text that holds it.
pub(crate) fn data_in_text(text: &str, key: &str) -> Option<String> {
    let head = format!("\n{DATA}{key}\n");
    let from = memchr::memmem::find(text.as_bytes(), head.as_bytes())? + head.len();
    let lines = text[from..]
        .lines()
        .take_while(|line| line.starts_with("  "));
    joined_data(lines).ok()
}

/// The instances each followed by those under it.
pub(super) fn in_tree_order(document: SettingsBytecode) -> SettingsBytecode {
    let children = settings_children_by_parent(&document);
    let count = document.instances.len();
    let roots = (0..count).filter(|row| document.instances[*row].parent_index.is_none());
    let mut pending = roots.collect::<Vec<_>>();
    pending.reverse();
    let mut order = Vec::with_capacity(count);
    while let Some(row) = pending.pop() {
        order.push(row);
        pending.extend(children[row].iter().rev());
    }
    if order.iter().enumerate().all(|(place, row)| place == *row) {
        return document;
    }
    let mut places = vec![0; count];
    for (place, row) in order.iter().enumerate() {
        places[*row] = place;
    }
    let mut rows = (document.instances.into_iter())
        .map(Some)
        .collect::<Vec<_>>();
    let mut instances = (order.into_iter())
        .filter_map(|row| rows[row].take())
        .collect::<Vec<_>>();
    instances.par_iter_mut().for_each(|instance| {
        instance.parent_index = instance.parent_index.map(|parent| places[parent]);
        let values = instance.properties.values_mut();
        for value in values.chain(instance.attributes.values_mut()) {
            for_each_reference_mut(value, &mut |reference| {
                let index = reference.get("instanceIndex").and_then(Value::as_u64);
                let place = index.and_then(|index| places.get(index as usize - 1));
                if let Some(place) = place {
                    reference.insert("instanceIndex".to_string(), json!(place + 1));
                }
            });
        }
    });
    SettingsBytecode {
        version: document.version,
        instances,
    }
}

/// Whether a type is written in front of its value: one spelled as a word of
/// its own meaning is not.
fn is_kind(text: &str) -> bool {
    is_word(text) && !matches!(text, "nil" | "true" | "false" | "file")
}

fn is_word(text: &str) -> bool {
    let mut bytes = text.bytes();
    bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// Whether a character of project data would act on a page, or not be seen,
/// instead of being read.
fn acts(character: char) -> bool {
    character.is_control()
        || matches!(character, '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{2069}' | '\u{feff}')
}

/// A name, class or id in the first line of an instance.
fn push_name(out: &mut String, name: &str, starts_line: bool) {
    let mut before = None;
    if starts_line && name.is_empty() {
        out.push_str("\\u{}");
    }
    for character in name.chars() {
        let escaped = matches!(character, '/' | '\\')
            || character == '[' && before.is_none_or(|before| before == ' ')
            || starts_line
                && before.is_none()
                && matches!(character, ' ' | '#' | '$' | '<' | '=' | '>' | '|');
        if acts(character) {
            let _ = write!(out, "\\u{{{:x}}}", u32::from(character));
        } else {
            if escaped {
                out.push('\\');
            }
            out.push(character);
        }
        before = Some(character);
    }
}

fn push_word(out: &mut String, word: &str) {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'_' | b'-');
    if !word.is_empty() && word.bytes().all(plain) {
        out.push_str(word);
    } else {
        push_quoted(out, word);
    }
}

fn push_quoted(out: &mut String, text: &str) {
    let quoted = serde_json::to_string(text).expect("text is JSON");
    if !quoted.chars().any(acts) {
        out.push_str(&quoted);
        return;
    }
    for character in quoted.chars() {
        if acts(character) {
            let _ = write!(out, "\\u{:04x}", u32::from(character));
        } else {
            out.push(character);
        }
    }
}

/// A number of a composite value, whose numbers are all floats.
fn push_component(out: &mut String, number: f64) {
    let _ = match number as f32 {
        single if f64::from(single) == number => {
            // A tiny or huge one has an exponent.
            let text = format!("{single:?}");
            write!(out, "{}", text.strip_suffix(".0").unwrap_or(&text))
        }
        _ => write!(out, "{number:?}d"),
    };
}

fn push_number(out: &mut String, number: &serde_json::Number) {
    let _ = match number.as_f64().filter(|_| number.is_f64()) {
        None => write!(out, "{number}"),
        Some(number) => match number as f32 {
            single if f64::from(single) == number => write!(out, "{single:?}"),
            _ => write!(out, "{number:?}d"),
        },
    };
}

fn float(value: &Value) -> Option<f64> {
    value.as_f64().filter(|_| value.is_f64())
}

/// What the lines of a run of instances name beside themselves.
struct Writer<'a, 'u> {
    document: &'a SettingsBytecode,
    /// The UniqueId of each instance, where no other one has the same.
    uniques: &'u [Option<&'a str>],
    out: String,
    /// The payloads by their keys, as base64.
    data: BTreeMap<String, held::Resolved<'a>>,
    /// The keys of the payloads met, by where their text stands: many
    /// instances share one.
    keys: AHashMap<usize, String>,
}

fn data_key(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest[..8].iter().fold(String::new(), |mut key, byte| {
        let _ = write!(key, "{byte:02x}");
        key
    })
}

fn base64_text(value: &Value) -> Option<&str> {
    let object = value.as_object().filter(|object| object.len() == 2)?;
    object.get("base64")?.as_str()
}

impl<'a> Writer<'a, '_> {
    fn instance(&mut self, path: &str, instance: &'a SettingsBytecodeInstance) {
        self.out.push_str(path);
        self.out.push_str(" [");
        push_word(&mut self.out, &instance.class_name);
        self.out.push_str("] ");
        push_word(&mut self.out, &instance.settings_id);
        if let Some(parent) = instance.parent_index {
            self.out.push_str(" in ");
            push_word(&mut self.out, &self.document.instances[parent].settings_id);
        }
        let unique = instance.properties.get(UNIQUE_ID).and_then(unique_id);
        if let Some(unique) = unique {
            self.out.push(' ');
            self.out.push_str(unique);
        }
        self.out.push('\n');
        for (mark, record) in [("", &instance.properties), ("@", &instance.attributes)] {
            let mut fields = record.iter().collect::<Vec<_>>();
            fields.sort_unstable_by_key(|(name, _)| *name);
            for (name, value) in fields {
                if mark.is_empty() && name == UNIQUE_ID && unique.is_some() {
                    continue;
                }
                self.out.push_str("  ");
                self.out.push_str(mark);
                match is_word(name) {
                    true => self.out.push_str(name),
                    false => push_quoted(&mut self.out, name),
                }
                self.out.push_str(" = ");
                self.field(value);
                self.out.push('\n');
            }
        }
    }

    fn field(&mut self, value: &'a Value) {
        if let Some((mark, lines)) = value.as_str().and_then(lines_of) {
            self.out.push_str(mark);
            for line in lines {
                self.out.push('\n');
                if !line.is_empty() {
                    self.out.push_str("    ");
                    self.out.push_str(line);
                }
            }
            return;
        }
        let resolved = held::resolve(value);
        if let Some(text) = base64_text(&resolved).filter(|text| text.len() > INLINE_BASE64) {
            let place = text.as_ptr() as usize;
            let size = text.len() / 4 * 3;
            let kind = resolved["_type"].as_str().filter(|kind| is_kind(kind));
            let key = match self.keys.get(&place) {
                Some(key) => Some(key.clone()),
                None => (STANDARD.decode(text).ok())
                    .filter(|bytes| STANDARD.encode(bytes) == text)
                    .map(|bytes| data_key(&bytes)),
            };
            if let (Some(kind), Some(key)) = (kind, key) {
                let size = match size {
                    ..1_000_000 => format!("{:.1} KB", size as f64 / 1e3),
                    _ => format!("{:.1} MB", size as f64 / 1e6),
                };
                let _ = write!(self.out, "{kind}(data {key}, {size})");
                self.keys.insert(place, key.clone());
                self.data.entry(key).or_insert(resolved);
                return;
            }
        }
        self.value(&resolved);
    }

    fn value(&mut self, value: &Value) {
        match value {
            Value::Null => self.out.push_str("nil"),
            Value::Bool(flag) => self.out.push_str(if *flag { "true" } else { "false" }),
            Value::Number(number) => push_number(&mut self.out, number),
            Value::String(text) if text == EXTERNAL_SOURCE_MARKER => self.out.push_str("file"),
            Value::String(text) => push_quoted(&mut self.out, text),
            Value::Array(items) => {
                self.out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        self.out.push_str(", ");
                    }
                    self.value(item);
                }
                self.out.push(']');
            }
            Value::Object(object) => {
                let kind = object.get("_type").and_then(Value::as_str);
                let kind = kind.filter(|kind| is_kind(kind));
                if !kind.is_some_and(|kind| self.typed(kind, object)) {
                    self.fields(kind, object);
                }
            }
        }
    }

    fn fields(&mut self, kind: Option<&str>, object: &Map<String, Value>) {
        self.out.push_str(kind.unwrap_or_default());
        self.out.push('{');
        let mut fields = object.iter().collect::<Vec<_>>();
        fields.sort_unstable_by_key(|(name, _)| *name);
        let mut first = true;
        for (name, value) in fields {
            if kind.is_some() && name == "_type" {
                continue;
            }
            if !std::mem::take(&mut first) {
                self.out.push_str(", ");
            }
            match is_word(name) {
                true => self.out.push_str(name),
                false => push_quoted(&mut self.out, name),
            }
            self.out.push_str(": ");
            self.value(value);
        }
        self.out.push('}');
    }

    /// Writes a typed object in the short form of its type, where that says
    /// all it holds.
    fn typed(&mut self, kind: &str, object: &Map<String, Value>) -> bool {
        let held = object.len() - 1;
        if let Some((_, names)) = NUMBERED.iter().find(|(name, _)| *name == kind) {
            let numbers = names.iter().map(|name| object.get(*name).and_then(float));
            let Some(numbers) = numbers.collect::<Option<Vec<_>>>() else {
                return false;
            };
            if held != names.len() {
                return false;
            }
            let whole = |part: &f64| {
                let byte = (part * 255.0).round();
                (0.0..=255.0).contains(&byte)
                    && f64::from(byte as f32 / 255.0) == *part
                    && !(byte == 0.0 && part.is_sign_negative())
            };
            if kind == "Color3" && numbers.iter().all(whole) {
                let [r, g, b] = [0, 1, 2].map(|part| (numbers[part] * 255.0).round() as u8);
                let _ = write!(self.out, "Color3.fromRGB({r}, {g}, {b})");
                return true;
            }
            self.numbers(kind, &numbers);
            return true;
        }
        match kind {
            "CFrame" => {
                let numbers = object.get("components").and_then(Value::as_array);
                let numbers = numbers.map(|parts| parts.iter().map(float).collect());
                let Some(Some(numbers)) = numbers.map(|parts: Option<Vec<_>>| parts) else {
                    return false;
                };
                if held != 1 || numbers.len() != 12 {
                    return false;
                }
                let turned = (numbers[3..].iter())
                    .zip(&UNTURNED)
                    .any(|(part, unturned)| part.to_bits() != unturned.to_bits());
                self.numbers(kind, if turned { &numbers } else { &numbers[..3] });
                true
            }
            "EnumItem" => {
                let text = |key: &str| object.get(key).and_then(Value::as_str);
                let plain = |name: &&str| {
                    !name.is_empty()
                        && name
                            .bytes()
                            .all(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
                };
                let Some(name) = text("name").filter(plain) else {
                    return false;
                };
                let _ = match (held, text("enumType").filter(plain)) {
                    (1, _) => write!(self.out, "Enum.{name}"),
                    (2, Some(kind)) => write!(self.out, "Enum.{kind}.{name}"),
                    _ => return false,
                };
                true
            }
            "Ref" => {
                let index = object.get("instanceIndex").and_then(Value::as_u64);
                let row = index.and_then(|index| usize::try_from(index).ok()?.checked_sub(1));
                let target = row.and_then(|row| self.document.instances.get(row));
                let Some(target) = target.filter(|_| held == 1) else {
                    return false;
                };
                let unique = row.and_then(|row| self.uniques[row]);
                self.out.push_str("Ref(");
                push_word(&mut self.out, unique.unwrap_or(&target.settings_id));
                self.out.push_str(", ");
                push_quoted(&mut self.out, &target.name);
                self.out.push(')');
                true
            }
            _ => match (held, object.get("value"), object.get("base64")) {
                (1, Some(value), _) => {
                    let _ = write!(self.out, "{kind}(");
                    self.value(value);
                    self.out.push(')');
                    true
                }
                (1, _, Some(Value::String(text))) => {
                    let _ = write!(self.out, "{kind}(base64 ");
                    push_quoted(&mut self.out, text);
                    self.out.push(')');
                    true
                }
                _ => false,
            },
        }
    }

    fn numbers(&mut self, kind: &str, numbers: &[f64]) {
        self.out.push_str(kind);
        self.out.push('(');
        for (index, number) in numbers.iter().enumerate() {
            if index > 0 {
                self.out.push_str(", ");
            }
            push_component(&mut self.out, *number);
        }
        self.out.push(')');
    }
}

fn unique_id(value: &Value) -> Option<&str> {
    let object = value.as_object().filter(|object| object.len() == 2)?;
    let text = object.get("value")?.as_str()?;
    let hex = |byte: u8| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte);
    let plain = object.get("_type")? == UNIQUE_ID && text.len() == 32 && text.bytes().all(hex);
    plain.then_some(text)
}

/// Text of several lines, with the mark that says how they end, where every
/// line reads as it is.
fn lines_of(text: &str) -> Option<(&'static str, Vec<&str>)> {
    if !text.contains('\n') {
        return None;
    }
    let (mark, lines) = match text.contains('\r') {
        true => ("|crlf", text.split("\r\n").collect::<Vec<_>>()),
        false => ("|", text.split('\n').collect()),
    };
    let reads = |line: &&str| {
        !line
            .chars()
            .any(|character| character != '\t' && acts(character))
    };
    lines.iter().all(reads).then_some((mark, lines))
}

/// The text in parts, up to the payloads, and those by their keys.
fn lines_and_data(
    document: &SettingsBytecode,
) -> (Vec<String>, BTreeMap<String, held::Resolved<'_>>) {
    let _span = profile::span("text lines written");
    let instances = &document.instances;
    let mut paths = Vec::<String>::with_capacity(instances.len());
    for instance in instances {
        let mut path = String::new();
        if let Some(parent) = instance.parent_index {
            path.push_str(&paths[parent]);
            path.push('/');
        }
        push_name(&mut path, &instance.name, instance.parent_index.is_none());
        paths.push(path);
    }
    let mut uniques = (instances.par_iter())
        .map(|instance| instance.properties.get(UNIQUE_ID).and_then(unique_id))
        .collect::<Vec<_>>();
    let mut seen = AHashSet::with_capacity(instances.len());
    let repeated = (uniques.iter().flatten().copied())
        .filter(|unique| !seen.insert(*unique))
        .collect::<AHashSet<_>>();
    for unique in &mut uniques {
        *unique = unique.filter(|unique| !repeated.contains(unique));
    }
    let parts = (instances.par_chunks(ROWS_TOGETHER))
        .zip(paths.par_chunks(ROWS_TOGETHER))
        .map(|(instances, paths)| {
            let mut writer = Writer {
                document,
                uniques: &uniques,
                out: String::new(),
                data: BTreeMap::new(),
                keys: AHashMap::new(),
            };
            for (instance, path) in instances.iter().zip(paths) {
                writer.instance(path, instance);
            }
            (writer.out, writer.data)
        })
        .collect::<Vec<_>>();
    let mut data = BTreeMap::new();
    let mut texts = vec![format!("{FIRST_LINE}\n")];
    for (text, payloads) in parts {
        texts.push(text);
        data.extend(payloads);
    }
    (texts, data)
}

fn written(document: &SettingsBytecode) -> String {
    let (mut texts, data) = lines_and_data(document);
    let _span = profile::span("text payloads written");
    let payloads = (data.par_iter())
        .map(|(key, payload)| {
            let text = base64_text(payload).unwrap_or_default();
            let bytes = STANDARD.decode(text).unwrap_or_default();
            let lines = (pieces(&bytes).par_chunks(PIECES_TOGETHER))
                .map(lines_of_pieces)
                .collect::<Vec<_>>();
            format!("{DATA}{key}\n{}", lines.concat())
        })
        .collect::<Vec<_>>();
    texts.extend(payloads);
    texts.concat()
}

fn lines_of_pieces(pieces: &[&[u8]]) -> String {
    let mut out = String::new();
    let mut compressor = zstd::bulk::Compressor::new(9).ok();
    for piece in pieces {
        let shorter = compressor.as_mut().and_then(|it| it.compress(piece).ok());
        match shorter.filter(|shorter| shorter.len() < piece.len()) {
            Some(shorter) => {
                out.push_str("  ~");
                STANDARD.encode_string(shorter, &mut out);
            }
            None => {
                out.push_str("  ");
                STANDARD.encode_string(piece, &mut out);
            }
        }
        out.push('\n');
    }
    out
}

/// A payload cut where the bytes before a place say so, so that the pieces
/// before and after a change stay as they were.
fn pieces(bytes: &[u8]) -> Vec<&[u8]> {
    const SHORTEST: usize = 384;
    const CUT: u32 = 1023 << 22;
    let mut pieces = Vec::with_capacity(bytes.len() / 1_024 + 1);
    let mut from = 0;
    while from < bytes.len() {
        let rest = &bytes[from..bytes.len().min(from + LONGEST_PIECE)];
        let mut rolling = 0u32;
        let cut = rest.iter().enumerate().position(|(place, byte)| {
            rolling = (rolling << 1).wrapping_add(u32::from(*byte).wrapping_mul(0x9e37_79b1));
            place >= SHORTEST && rolling & CUT == 0
        });
        let length = cut.map_or(rest.len(), |place| place + 1);
        pieces.push(&rest[..length]);
        from += length;
    }
    pieces
}

struct Read {
    document: SettingsBytecode,
    notes: Vec<String>,
}

/// The first line of an instance and the lines below it.
struct Entry<'t> {
    head: &'t str,
    /// Where it starts in the text.
    at: usize,
    body: &'t str,
}

fn joined_data<'t>(lines: impl Iterator<Item = &'t str>) -> Result<String> {
    let read = |lines: &[&str]| -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        let mut decompressor = zstd::bulk::Decompressor::new()?;
        for line in lines {
            let line = line.trim();
            match line.strip_prefix('~') {
                Some(line) => {
                    bytes.extend(decompressor.decompress(&STANDARD.decode(line)?, LONGEST_PIECE)?);
                }
                None => STANDARD.decode_vec(line, &mut bytes)?,
            }
        }
        Ok(bytes)
    };
    let lines = lines.collect::<Vec<_>>();
    let parts = (lines.par_chunks(PIECES_TOGETHER))
        .map(read)
        .collect::<Result<Vec<_>>>()?;
    Ok(STANDARD.encode(parts.concat()))
}

fn line_number(text: &str, at: usize) -> usize {
    memchr::memchr_iter(b'\n', &text.as_bytes()[..at.min(text.len())]).count() + 1
}

/// The text in entries: each line that starts with no space begins one.
fn entries(text: &str) -> Result<Vec<Entry<'_>>> {
    let bytes = text.as_bytes();
    let first = memchr::memchr(b'\n', bytes).map_or(bytes.len(), |end| end + 1);
    let mut starts = Vec::new();
    let mut at = first;
    while at < bytes.len() {
        let end = memchr::memchr(b'\n', &bytes[at..]).map_or(bytes.len(), |end| at + end + 1);
        match bytes[at] {
            b' ' | b'\n' => {}
            b'<' | b'=' | b'>' | b'|' => bail!(
                "Line {} is the mark of a Git conflict: `rbx vcm --staged FILE --prefer ours|theirs` settles it",
                line_number(text, at)
            ),
            _ => starts.push((at, end)),
        }
        at = end;
    }
    let ends = starts.iter().skip(1).map(|(at, _)| *at);
    let ends = ends.chain([bytes.len()]).collect::<Vec<_>>();
    let entry = |((at, end), until): (&(usize, usize), usize)| Entry {
        head: text[*at..*end].trim_end_matches(['\n', '\r']),
        at: *at,
        body: &text[*end..until],
    };
    Ok(starts.iter().zip(ends).map(entry).collect())
}

struct Head {
    name: String,
    class_name: String,
    id: String,
    parent: Option<String>,
    unique: Option<String>,
    depth: usize,
}

fn read_head(head: &str) -> Result<Head> {
    let mut name = String::new();
    let mut depth = 0;
    let mut characters = head.char_indices();
    let rest = loop {
        let (at, character) = characters.next().context("no [Class] follows the name")?;
        match character {
            '/' => {
                depth += 1;
                name.clear();
            }
            '\\' => match characters.next().context("a \\ ends the line")? {
                (_, 'u') => {
                    let code = head[at + 2..]
                        .strip_prefix('{')
                        .and_then(|code| code.split_once('}'));
                    let code = code.context("\\u is not \\u{HEX}")?.0;
                    if !code.is_empty() {
                        let character = u32::from_str_radix(code, 16).ok().and_then(char::from_u32);
                        name.push(character.context("\\u{HEX} names no character")?);
                    }
                    characters = head.char_indices();
                    characters.nth(head[..at + 4 + code.len()].chars().count() - 1);
                }
                (_, character) => name.push(character),
            },
            ' ' if head[at..].starts_with(" [") => break &head[at + 2..],
            _ => name.push(character),
        }
    };
    let mut reader = Reader::of(rest);
    let class_name = reader.name()?;
    reader.expect(']')?;
    reader.expect(' ')?;
    let id = reader.name()?;
    let parent = reader.takes(" in ").then(|| reader.name()).transpose()?;
    let unique = reader.rest().strip_prefix(' ').map(str::to_string);
    ensure!(
        unique.is_some() || reader.rest().is_empty(),
        "what follows the id is no UniqueId"
    );
    Ok(Head {
        name,
        class_name,
        id,
        parent,
        unique,
        depth,
    })
}

/// The parent of each instance, which the text names by its id.
struct Parents<'t> {
    heads: &'t [Head],
    ids: &'t AHashMap<&'t str, Vec<usize>>,
    /// The parent by the place in the text, which comes before its children.
    by_place: Vec<Option<usize>>,
    of: Vec<Option<usize>>,
    /// The instances above the last one, by their places.
    above: Vec<usize>,
}

impl<'t> Parents<'t> {
    fn new(heads: &'t [Head], ids: &'t AHashMap<&'t str, Vec<usize>>) -> Self {
        Self {
            heads,
            ids,
            by_place: Vec::with_capacity(heads.len()),
            of: Vec::with_capacity(heads.len()),
            above: Vec::new(),
        }
    }

    /// Finds the parent of the next instance, and tells where that is gone.
    fn add(&mut self, line: &str, notes: &mut Vec<String>) -> Result<Option<usize>> {
        let row = self.of.len();
        let head = &self.heads[row];
        ensure!(
            head.depth <= self.above.len() || head.parent.is_some() && row > 0,
            "{} stands under no instance of the lines before it",
            head.name
        );
        let above = &mut self.above;
        above.truncate(head.depth);
        let by_place = above.last().copied();
        let named = head.parent.as_deref().filter(|_| head.depth > 0);
        let rows = named.and_then(|parent| self.ids.get(parent));
        let parent = match (named, rows) {
            (None, _) => by_place,
            // Two branches may each have made one with the same id.
            (_, Some(rows)) => by_place
                .filter(|by_place| rows.contains(by_place))
                .or_else(|| rows.iter().rfind(|parent| **parent < row).copied())
                .or_else(|| rows.first().copied()),
            (Some(_), None) => {
                let names = names_above(line);
                let same = above.iter().zip(&names);
                let same = same.take_while(|(row, name)| self.heads[**row].name == **name);
                let parent = above[same.count().max(1) - 1];
                notes.push(format!(
                    "{} was added to {}, which is gone: it is in {} now",
                    head.name,
                    names.join("."),
                    self.heads[parent].name
                ));
                Some(parent)
            }
        };
        above.push(row);
        self.by_place.push(by_place);
        self.of.push(parent);
        Ok(parent)
    }

    /// Takes instances out of each other that two branches moved into one
    /// another.
    fn without_circles(mut self, notes: &mut Vec<String>) -> Self {
        let mut ends = vec![false; self.of.len()];
        for start in 0..self.of.len() {
            let mut way = AHashSet::new();
            let mut at = Some(start);
            while let Some(row) = at.filter(|row| !ends[*row]) {
                if !way.insert(row) {
                    let circle = std::iter::successors(self.of[row], |next| self.of[*next]);
                    let circle = circle.take_while(|next| *next != row).chain([row]);
                    let first = circle.min().unwrap_or(row);
                    self.of[first] = self.by_place[first];
                    notes.push(format!(
                        "two branches moved {} and what is around it into one another: see where it is now",
                        self.heads[first].name
                    ));
                    way.clear();
                    at = Some(start);
                    continue;
                }
                at = self.of[row];
            }
            way.into_iter().for_each(|row| ends[row] = true);
        }
        self
    }
}

/// The names of the instances above one, from its first line.
fn names_above(line: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut from = 0;
    let mut escaped = false;
    for (at, byte) in line.bytes().enumerate() {
        match byte {
            _ if escaped => escaped = false,
            b'\\' => escaped = true,
            b'/' => {
                let name = read_head(&format!("{} [N] 0", &line[from..at]));
                names.extend(name.map(|head| head.name));
                from = at + 1;
            }
            b' ' if line[at..].starts_with(" [") => break,
            _ => {}
        }
    }
    names
}

/// What the values of a text name.
struct Named<'t> {
    ids: AHashMap<&'t str, Vec<usize>>,
    uniques: AHashMap<&'t str, usize>,
    names: Vec<&'t str>,
    data: AHashMap<&'t str, String>,
}

impl Named<'_> {
    /// The instance a reference names, and whether it surely is that one. Two
    /// branches may each have made one with the same id: the name beside it
    /// tells them apart where that differs.
    fn target(&self, key: &str, name: &str) -> Option<(usize, bool)> {
        if let Some(row) = self.uniques.get(key) {
            return Some((*row, true));
        }
        let rows = self.ids.get(key)?;
        let mut named = rows.iter().filter(|row| self.names[**row] == name);
        let first = named.next().or_else(|| rows.first())?;
        Some((*first, rows.len() == 1 || named.next().is_none()))
    }
}

fn document_of_text(text: &str, find_data: FindData) -> Result<Read> {
    ensure!(
        is_text_store(text.as_bytes()),
        "This is no store of Renium as text"
    );
    let _span = profile::span("text read");
    let entries = entries(text)?;
    let at = |entry: &Entry| format!("Line {}", line_number(text, entry.at));
    let first_data = entries.partition_point(|entry| !entry.head.starts_with(DATA));
    let (rows, payloads) = entries.split_at(first_data);
    let heads = (rows.par_iter())
        .map(|entry| read_head(entry.head).with_context(|| at(entry)))
        .collect::<Result<Vec<_>>>()?;
    let data = (payloads.par_iter())
        .map(|entry| {
            let key = entry.head.strip_prefix(DATA);
            let key = key.with_context(|| format!("{} stands below the data", at(entry)))?;
            Ok((
                key,
                joined_data(entry.body.lines()).with_context(|| at(entry))?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut data = data.into_iter().collect::<AHashMap<_, _>>();
    let mut notes = Vec::new();
    let mut instances = Vec::with_capacity(heads.len());
    let mut ids = AHashMap::<&str, Vec<usize>>::with_capacity(heads.len());
    for (row, head) in heads.iter().enumerate() {
        ids.entry(&head.id).or_default().push(row);
    }
    let mut parents = Parents::new(&heads, &ids);
    let mut uniques = AHashMap::<&str, usize>::with_capacity(heads.len());
    let mut given = AHashSet::new();
    let mut moved = vec![false; heads.len()];
    for (row, head) in heads.iter().enumerate() {
        let parent = parents.add(rows[row].head, &mut notes);
        let parent = parent.with_context(|| at(&rows[row]))?;
        let copy = ids[head.id.as_str()].partition_point(|same| *same <= row);
        let first = (head.unique.as_deref()).map(|unique| *uniques.entry(unique).or_insert(row));
        // Two branches moved one instance to different places.
        let moved_twice = first.is_some_and(|first| first != row && heads[first].id == head.id);
        let id = match copy {
            1 => head.id.clone(),
            copy => {
                let id = (copy..).map(|copy| format!("{}-{copy}", head.id));
                let mut free = id.filter(|id| !given.contains(id));
                let id = free.next().unwrap_or_default();
                moved[row] = moved_twice;
                // What stands below it went with it.
                if !moved_twice {
                    notes.push(format!(
                        "two instances had the id {}: {} got the id {id}",
                        head.id, head.name
                    ));
                } else if !parent.is_some_and(|parent| moved[parent]) {
                    notes.push(format!(
                        "{} stands at two places, for two branches moved it: delete one of them, the second is `{}`",
                        head.name, rows[row].head
                    ));
                }
                id
            }
        };
        given.insert(id.clone());
        let mut instance =
            SettingsBytecodeInstance::new(id, head.name.clone(), head.class_name.clone(), parent);
        if let Some(unique) = head.unique.as_ref().filter(|_| !moved_twice) {
            instance.properties.insert(
                UNIQUE_ID.to_string(),
                json!({ "_type": UNIQUE_ID, "value": unique }),
            );
        }
        instances.push(instance);
    }
    let is_moved = parents.of != parents.by_place;
    if is_moved {
        parents = parents.without_circles(&mut notes);
        for (instance, parent) in instances.iter_mut().zip(&parents.of) {
            instance.parent_index = *parent;
        }
    }
    find_missing(&mut data, rows, find_data);
    let named = Named {
        ids,
        uniques,
        names: heads.iter().map(|head| head.name.as_str()).collect(),
        data,
    };
    let lost = (instances.par_iter_mut().zip(rows))
        .map(|(instance, entry)| {
            read_fields(instance, entry.body, &named).map_err(|(offset, error)| {
                let start = entry.at + entry.head.len() + 1 + offset;
                error.context(format!("Line {}", line_number(text, start)))
            })
        })
        .collect::<Result<Vec<_>>>()?;
    notes.extend(lost.into_iter().flatten());
    let document = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances,
    };
    let document = match is_moved {
        true => in_tree_order(document),
        false => document,
    };
    Ok(Read { document, notes })
}

/// Asks for each payload the instances name and the text does not hold: one
/// branch removed the last instance that had it while another gave it to a
/// new one.
fn find_missing<'t>(data: &mut AHashMap<&'t str, String>, rows: &[Entry<'t>], find_data: FindData) {
    let missing = (rows.par_iter())
        .flat_map_iter(|entry| {
            let lines = entry.body.lines().filter(|line| line.ends_with(')'));
            lines.filter_map(|line| {
                let (_, named) = line.split_once("(data ")?;
                named.get(..16)
            })
        })
        .filter(|key| !data.contains_key(key))
        .collect::<Vec<_>>();
    let missing = missing.into_iter().collect::<AHashSet<_>>();
    if !missing.is_empty() {
        let missing = missing.into_iter().collect::<Vec<_>>();
        let found = find_data(&missing).into_iter();
        data.extend(
            missing
                .into_iter()
                .zip(found)
                .filter_map(|(key, found)| Some((key, found?))),
        );
    }
}

type FieldError = (usize, anyhow::Error);

/// Reads the lines below the first one of an instance into it, and names the
/// references whose target is gone.
fn read_fields(
    instance: &mut SettingsBytecodeInstance,
    body: &str,
    named: &Named,
) -> std::result::Result<Vec<String>, FieldError> {
    let mut lost = Vec::new();
    let mut at = 0;
    while at < body.len() {
        let line_at = at;
        let failed = |error: anyhow::Error| (line_at, error);
        let end = memchr::memchr(b'\n', &body.as_bytes()[at..]).map_or(body.len(), |end| at + end);
        let line = body[at..end].trim_end_matches('\r');
        at = end + 1;
        if line.is_empty() {
            continue;
        }
        let mut reader = Reader::of(line.trim_start());
        reader.named = Some(named);
        let attribute = reader.takes("@");
        reader.holds = !attribute;
        let name = reader.field_name().map_err(failed)?;
        if !reader.takes(" = ") {
            return Err(failed(anyhow!("{name} is not followed by ` = VALUE`")));
        }
        let value = match reader.rest() {
            mark @ ("|" | "|crlf") => {
                let mut lines = Vec::new();
                while at < body.len() {
                    let end = memchr::memchr(b'\n', &body.as_bytes()[at..])
                        .map_or(body.len(), |end| at + end);
                    let line = body[at..end].trim_end_matches('\r');
                    let Some(line) = line
                        .strip_prefix("    ")
                        .or(line.trim_start().is_empty().then_some(""))
                    else {
                        break;
                    };
                    lines.push(line);
                    at = end + 1;
                }
                Value::String(lines.join(if mark == "|" { "\n" } else { "\r\n" }))
            }
            _ => {
                let value = reader.value(0).map_err(failed)?;
                if !reader.rest().is_empty() {
                    return Err(failed(anyhow!(
                        "{:?} follows the value of {name}",
                        reader.rest()
                    )));
                }
                value
            }
        };
        let told = reader.lost.drain(..);
        lost.extend(told.map(|told| format!("{name} of {} names {told}", instance.name)));
        let record = match attribute {
            true => &mut instance.attributes,
            false => &mut instance.properties,
        };
        record.insert(name, value);
    }
    Ok(lost)
}

/// Reads one line.
struct Reader<'t, 'n> {
    text: &'t str,
    at: usize,
    named: Option<&'n Named<'n>>,
    /// Whether the value may be the handle of a payload (`settings::held`).
    holds: bool,
    lost: Vec<String>,
}

impl<'t> Reader<'t, '_> {
    fn of(text: &'t str) -> Self {
        Self {
            text,
            at: 0,
            named: None,
            holds: false,
            lost: Vec::new(),
        }
    }

    fn rest(&self) -> &'t str {
        &self.text[self.at..]
    }

    fn takes(&mut self, wanted: &str) -> bool {
        let found = self.rest().starts_with(wanted);
        if found {
            self.at += wanted.len();
        }
        found
    }

    fn expect(&mut self, wanted: char) -> Result<()> {
        let mut bytes = [0; 4];
        ensure!(
            self.takes(wanted.encode_utf8(&mut bytes)),
            "{wanted:?} is missing before {:?}",
            self.rest().chars().take(40).collect::<String>()
        );
        Ok(())
    }

    fn spaces(&mut self) {
        while self.takes(" ") {}
    }

    fn run(&mut self, of: impl Fn(u8) -> bool) -> &'t str {
        let rest = self.rest();
        let length = rest.bytes().take_while(|byte| of(*byte)).count();
        self.at += length;
        &rest[..length]
    }

    fn word(&mut self) -> &'t str {
        self.run(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
    }

    /// A word or an id, in quotes where it is more than that.
    fn name(&mut self) -> Result<String> {
        if self.rest().starts_with('"') {
            return self.quoted();
        }
        let name =
            self.run(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'_' | b'-'));
        ensure!(!name.is_empty(), "a name is missing");
        Ok(name.to_string())
    }

    fn field_name(&mut self) -> Result<String> {
        if self.rest().starts_with('"') {
            return self.quoted();
        }
        let name = self.word();
        ensure!(!name.is_empty(), "a name is missing");
        Ok(name.to_string())
    }

    fn quoted(&mut self) -> Result<String> {
        let rest = self.rest();
        let bytes = rest.as_bytes();
        let mut end = 1;
        let mut plain = true;
        loop {
            let found = memchr::memchr2(b'"', b'\\', bytes.get(end..).unwrap_or_default());
            end += found.context("a \" is missing at the end")?;
            if bytes[end] == b'"' {
                break;
            }
            plain = false;
            end += 2;
        }
        self.at += end + 1;
        match plain {
            true => Ok(rest[1..end].to_string()),
            false => Ok(serde_json::from_str(&rest[..=end])?),
        }
    }

    fn number(&mut self) -> Result<Value> {
        let text =
            self.run(|byte| byte.is_ascii_digit() || matches!(byte, b'-' | b'+' | b'.' | b'e'));
        if self.takes("d") {
            return Ok(json!(text.parse::<f64>()?));
        }
        if text.contains(['.', 'e']) {
            return Ok(json!(f64::from(text.parse::<f32>()?)));
        }
        let number = text.parse::<i64>().map(|number| json!(number));
        let number = number.or_else(|_| text.parse::<u64>().map(|number| json!(number)));
        number.with_context(|| format!("{text:?} is no number"))
    }

    fn components(&mut self) -> Result<Vec<Value>> {
        let mut numbers = Vec::new();
        loop {
            self.spaces();
            let text =
                self.run(|byte| byte.is_ascii_digit() || matches!(byte, b'-' | b'+' | b'.' | b'e'));
            let number = match self.takes("d") {
                true => text.parse::<f64>().ok(),
                false => text.parse::<f32>().ok().map(f64::from),
            };
            let number = number.filter(|number| number.is_finite());
            numbers.push(json!(
                number.with_context(|| format!("{text:?} is no number"))?
            ));
            if !self.takes(",") {
                self.expect(')')?;
                return Ok(numbers);
            }
        }
    }

    fn value(&mut self, depth: usize) -> Result<Value> {
        ensure!(depth < 200, "values stand too deep in one another");
        match self.rest().as_bytes().first() {
            Some(b'"') => Ok(Value::String(self.quoted()?)),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(b'[') => {
                self.at += 1;
                let mut items = Vec::new();
                while !self.takes("]") {
                    if !items.is_empty() {
                        self.expect(',')?;
                        self.spaces();
                    }
                    items.push(self.value(depth + 1)?);
                }
                Ok(Value::Array(items))
            }
            Some(b'{') => self.object(Map::new(), depth),
            Some(_) => {
                let word = self.word();
                match word {
                    "nil" => Ok(Value::Null),
                    "true" => Ok(Value::Bool(true)),
                    "false" => Ok(Value::Bool(false)),
                    "file" => Ok(Value::String(EXTERNAL_SOURCE_MARKER.to_string())),
                    "Enum" if self.takes(".") => Ok(self.enum_item()),
                    "Color3" if self.takes(".fromRGB(") => {
                        let parts = self.components()?;
                        let parts = parts.iter().map(|part| part.as_f64().unwrap_or_default());
                        let parts = parts.map(|part| json!(f64::from(part as f32 / 255.0)));
                        numbered(word, parts.collect())
                    }
                    _ if self.rest().starts_with('{') => {
                        self.object(Map::from_iter([("_type".to_string(), json!(word))]), depth)
                    }
                    _ if self.takes("(") => self.typed(word, depth),
                    _ => bail!(
                        "{:?} is no value",
                        self.text[self.at - word.len()..]
                            .chars()
                            .take(40)
                            .collect::<String>()
                    ),
                }
            }
            None => bail!("the value is missing"),
        }
    }

    fn object(&mut self, mut object: Map<String, Value>, depth: usize) -> Result<Value> {
        self.expect('{')?;
        let mut first = true;
        while !self.takes("}") {
            if !std::mem::take(&mut first) {
                self.expect(',')?;
                self.spaces();
            }
            let name = self.field_name()?;
            self.expect(':')?;
            self.spaces();
            let value = self.value(depth + 1)?;
            object.insert(name, value);
        }
        Ok(Value::Object(object))
    }

    fn enum_item(&mut self) -> Value {
        let first = self.word();
        match self.takes(".") {
            true => json!({ "_type": "EnumItem", "enumType": first, "name": self.word() }),
            false => json!({ "_type": "EnumItem", "name": first }),
        }
    }

    fn typed(&mut self, kind: &str, depth: usize) -> Result<Value> {
        if kind == "CFrame" {
            let mut parts = self.components()?;
            if parts.len() == 3 {
                parts.extend(UNTURNED.map(|part| json!(part)));
            }
            ensure!(parts.len() == 12, "a CFrame has 3 or 12 numbers");
            return Ok(json!({ "_type": kind, "components": parts }));
        }
        if NUMBERED.iter().any(|(name, _)| *name == kind) {
            return numbered(kind, self.components()?);
        }
        if kind == "Ref" {
            let id = self.name()?;
            self.expect(',')?;
            self.spaces();
            let name = self.quoted()?;
            self.expect(')')?;
            let target = self.named.and_then(|named| named.target(&id, &name));
            return Ok(match target {
                Some((row, sure)) => {
                    if !sure {
                        let told = "one of two instances with one id: it leads to the first";
                        self.lost.push(format!("{name}, {told}"));
                    }
                    json!({ "_type": "Ref", "instanceIndex": row + 1 })
                }
                None => {
                    self.lost
                        .push(format!("{name}, which is gone: it is empty now"));
                    json!({ "_type": "Ref" })
                }
            });
        }
        let object = if self.takes("data ") {
            let key = self.word();
            let end = self.rest().find(')').context("a ) is missing")?;
            self.at += end + 1;
            let text = self.named.and_then(|named| named.data.get(key));
            let text = text.with_context(|| {
                format!("the data {key} is gone, for a merge by lines removed it; `git fetch --unshallow` and then `rbx vci` take it from an older commit")
            })?;
            if self.holds
                && depth == 0
                && kind == "SharedString"
                && let Some(id) = held::held_shared_string_id(text)
            {
                return Ok(held::handle_value(id));
            }
            json!({ "_type": kind, "base64": text })
        } else if self.takes("base64 ") {
            let text = self.quoted()?;
            self.expect(')')?;
            json!({ "_type": kind, "base64": text })
        } else {
            let value = self.value(depth + 1)?;
            self.expect(')')?;
            json!({ "_type": kind, "value": value })
        };
        Ok(object)
    }
}

fn numbered(kind: &str, parts: Vec<Value>) -> Result<Value> {
    let names = NUMBERED.iter().find(|(name, _)| *name == kind);
    let names = names.map_or(&[][..], |(_, names)| names);
    ensure!(
        names.len() == parts.len(),
        "{kind} has {} numbers",
        names.len()
    );
    let fields = names.iter().map(|name| name.to_string()).zip(parts);
    let kind = [("_type".to_string(), json!(kind))];
    Ok(Value::Object(kind.into_iter().chain(fields).collect()))
}

/// A store file as its readers take it: one that is text, as a clone without
/// the filter holds it, in its binary form.
pub(crate) fn as_store(bytes: &[u8]) -> Result<Cow<'_, [u8]>> {
    match is_text_store(bytes) {
        true => {
            store_of_text(bytes, &|keys| vec![None; keys.len()], &mut Vec::new()).map(Cow::Owned)
        }
        false => Ok(Cow::Borrowed(bytes)),
    }
}
