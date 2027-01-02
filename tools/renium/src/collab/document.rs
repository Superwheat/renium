use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use similar::{DiffOp, TextDiff};
use yrs::sync::Awareness;
use yrs::{Any, ClientID, Doc, GetString, In, Map, MapRef, Out, ReadTxn, Transact, TransactionMut};

use super::versions::{Lineage, hash_of};
use crate::system::LockRecover;

pub(crate) const CONTENTS: &str = "contents";
const MOST_KEPT: usize = 256 << 10;
const FILES: &str = "files";
pub(crate) const META: &str = "meta";
pub(crate) const BASES: &str = "bases";
pub(crate) const LINES: &str = "lines";
pub(crate) const LOCAL_ORIGIN: &str = "local";

const TEXT_EXTENSIONS: &[&str] = &[
    "lua",
    "luau",
    "json",
    "jsonc",
    "md",
    "txt",
    "toml",
    "yml",
    "yaml",
    "csv",
    "xml",
    "rbxlx",
    "rbxmx",
    "gitignore",
    "gitattributes",
    "editorconfig",
    "lock",
    "project",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Content {
    Text(String),
    Binary(Vec<u8>),
}

impl Content {
    pub(crate) fn from_bytes(path: &Path, bytes: Vec<u8>) -> Content {
        let extension = path
            .extension()
            .and_then(|value| value.to_str())
            .map(|value| value.to_ascii_lowercase());
        let looks_text = extension
            .as_deref()
            .is_some_and(|value| TEXT_EXTENSIONS.contains(&value))
            || path
                .file_name()
                .and_then(|value| value.to_str())
                .is_some_and(|name| name.starts_with('.'));
        if looks_text && !bytes.contains(&0) {
            return match String::from_utf8(bytes) {
                Ok(text) => Content::Text(text),
                Err(error) => Content::Binary(error.into_bytes()),
            };
        }
        Content::Binary(bytes)
    }

    pub(crate) fn len(&self) -> usize {
        match self {
            Content::Text(text) => text.len(),
            Content::Binary(bytes) => bytes.len(),
        }
    }

    pub(crate) fn bytes(&self) -> Vec<u8> {
        match self {
            Content::Text(text) => text.as_bytes().to_vec(),
            Content::Binary(bytes) => bytes.clone(),
        }
    }
}

pub(crate) fn files_map(doc: &Doc) -> MapRef {
    doc.get_or_insert_map(FILES)
}

pub(crate) fn meta_map(doc: &Doc) -> MapRef {
    doc.get_or_insert_map(META)
}

/// Per participant and file, the versions its last change was made from
/// (`Lineage`), which tell a receiver whether that change knew of its own.
pub(crate) fn lines_map(doc: &Doc) -> MapRef {
    doc.get_or_insert_map(LINES)
}

/// What Renium before 0.8.0 has in place of `lines_map`: the hash of the
/// shared text a save was folded into.
pub(crate) fn bases_map(doc: &Doc) -> MapRef {
    doc.get_or_insert_map(BASES)
}

/// Contents somebody else went on from. Who was away at that time gets only the
/// newest, and needs the one before to merge their own work.
pub(crate) fn contents_map(doc: &Doc) -> MapRef {
    doc.get_or_insert_map(CONTENTS)
}

/// Each file has 16 to 1024 places for them, the more the smaller it is, so the
/// document does not grow with every change.
fn content_key(hash: u64, places: u64, key: &str) -> String {
    format!("{places}.{} {key}", hash % places)
}

pub(crate) fn keep_content(
    txn: &mut TransactionMut,
    contents: &MapRef,
    key: &str,
    content: &Content,
) {
    if content.len() <= MOST_KEPT {
        let size = content.len().max(1).next_power_of_two() as u64;
        let places = ((1 << 20) / size).clamp(16, 1024);
        let name = content_key(hash_of(Some(content)), places, key);
        contents.insert(txn, name, In::Any(content.into()));
    }
}

pub(crate) fn kept_content<T: ReadTxn>(
    txn: &T,
    contents: &MapRef,
    key: &str,
    hash: u64,
) -> Option<Content> {
    (4..=10).find_map(|power| {
        let content = read_entry(txn, contents, &content_key(hash, 1 << power, key));
        content.filter(|content| hash_of(Some(content)) == hash)
    })
}

impl From<&Content> for Any {
    fn from(content: &Content) -> Any {
        match content {
            Content::Binary(bytes) => Any::Buffer(Arc::from(bytes.as_slice())),
            Content::Text(text) => Any::String(Arc::from(text.as_str())),
        }
    }
}

fn base_key(client: ClientID, key: &str) -> String {
    format!("{:x} {key}", client.get())
}

pub(crate) fn record_base(
    txn: &mut TransactionMut,
    bases: &MapRef,
    client: ClientID,
    key: &str,
    hash: u64,
) {
    bases.insert(
        txn,
        base_key(client, key),
        In::Any(Any::String(Arc::from(format!("{hash:016x}")))),
    );
}

pub(crate) fn recorded_base<T: ReadTxn>(
    txn: &T,
    bases: &MapRef,
    client: ClientID,
    key: &str,
) -> Option<u64> {
    match bases.get(txn, &base_key(client, key))? {
        Out::Any(Any::String(hash)) => u64::from_str_radix(&hash, 16).ok(),
        _ => None,
    }
}

pub(crate) fn publish_line(
    txn: &mut TransactionMut,
    lines: &MapRef,
    client: ClientID,
    key: &str,
    line: &Lineage,
) {
    let line = Any::String(Arc::from(line.text()));
    lines.insert(txn, base_key(client, key), In::Any(line));
}

pub(crate) fn published_line<T: ReadTxn>(
    txn: &T,
    lines: &MapRef,
    client: ClientID,
    key: &str,
) -> Option<Lineage> {
    match lines.get(txn, &base_key(client, key))? {
        Out::Any(Any::String(line)) => Lineage::read(&line),
        _ => None,
    }
}

/// The published lines of every file.
pub(crate) fn published_lines<T: ReadTxn>(
    txn: &T,
    lines: &MapRef,
) -> HashMap<String, Vec<Lineage>> {
    let mut published = HashMap::<_, Vec<_>>::new();
    for (name, line) in lines.iter(txn) {
        if let (Some((_, key)), Out::Any(Any::String(line))) = (name.split_once(' '), line)
            && let Some(line) = Lineage::read(&line)
        {
            published.entry(key.to_string()).or_default().push(line);
        }
    }
    published
}

pub(crate) fn read_entry<T: ReadTxn>(txn: &T, files: &MapRef, key: &str) -> Option<Content> {
    match files.get(txn, key)? {
        Out::YText(text) => Some(Content::Text(text.get_string(txn))),
        Out::Any(Any::Buffer(bytes)) => Some(Content::Binary(bytes.to_vec())),
        Out::Any(Any::String(text)) => Some(Content::Text(text.to_string())),
        _ => None,
    }
}

pub(crate) fn snapshot<T: ReadTxn>(txn: &T, files: &MapRef) -> BTreeMap<String, Content> {
    files
        .keys(txn)
        .filter_map(|key| read_entry(txn, files, key).map(|content| (key.to_string(), content)))
        .collect()
}

pub(crate) fn entry_count<T: ReadTxn>(txn: &T, files: &MapRef) -> usize {
    files.len(txn) as usize
}

pub(crate) fn remove_entry(txn: &mut TransactionMut, files: &MapRef, key: &str) -> bool {
    files.remove(txn, key).is_some()
}

/// Puts the whole content in place. Of two written apart from each other one
/// stands, and whoever sees theirs gone merges it in (see `Mirror`).
pub(crate) fn write_entry(txn: &mut TransactionMut, files: &MapRef, key: &str, content: &Content) {
    files.insert(txn, key, In::Any(content.into()));
}

struct Hunk {
    old_index: usize,
    old_len: usize,
    lines: Vec<String>,
}

fn hunks(base: &str, side: &str) -> Vec<Hunk> {
    let diff = TextDiff::from_lines(base, side);
    let side_lines = split_lines(side);
    let replacement = |new_index: usize, new_len: usize| {
        side_lines[new_index..new_index + new_len]
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
    };
    let hunks = diff.ops().iter().filter_map(|op| match *op {
        DiffOp::Equal { .. } => None,
        DiffOp::Delete {
            old_index, old_len, ..
        } => Some(Hunk {
            old_index,
            old_len,
            lines: Vec::new(),
        }),
        DiffOp::Insert {
            old_index,
            new_index,
            new_len,
        } => Some(Hunk {
            old_index,
            old_len: 0,
            lines: replacement(new_index, new_len),
        }),
        DiffOp::Replace {
            old_index,
            old_len,
            new_index,
            new_len,
        } => Some(Hunk {
            old_index,
            old_len,
            lines: replacement(new_index, new_len),
        }),
    });
    // A changed line can come as one added and one taken away.
    let mut joined = Vec::<Hunk>::new();
    for hunk in hunks {
        match joined.last_mut() {
            Some(last) if last.old_index + last.old_len == hunk.old_index => {
                last.old_len += hunk.old_len;
                last.lines.extend(hunk.lines);
            }
            _ => joined.push(hunk),
        }
    }
    joined
}

impl Hunk {
    fn span(&self) -> Span {
        Span {
            start: self.old_index,
            len: self.old_len,
        }
    }

    // Insertions sort before changes at the same base line, so a line added
    // above a changed line stays above it.
    fn order(&self) -> (usize, bool) {
        (self.old_index, self.old_len > 0)
    }
}

#[derive(Clone, Copy)]
struct Span {
    start: usize,
    len: usize,
}

impl Span {
    fn end(self) -> usize {
        self.start + self.len
    }

    fn overlaps(self, other: Span) -> bool {
        match (self.len, other.len) {
            (0, 0) => self.start == other.start,
            (0, _) => other.start < self.start && self.start < other.end(),
            (_, 0) => self.start < other.start && other.start < self.end(),
            _ => self.start < other.end() && other.start < self.end(),
        }
    }

    fn union(self, other: Span) -> Span {
        let start = self.start.min(other.start);
        Span {
            start,
            len: self.end().max(other.end()) - start,
        }
    }
}

/// What two sides are merged from.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Base {
    /// The very version both come from.
    Common,
    /// Several versions both come from, merged.
    Merged,
    /// The merge of several versions into one that others are merged from. Where
    /// they differ it takes the lines before both.
    Within,
    /// An older version than that. Lines both have added at one place since can
    /// be versions of each other.
    Older,
}

/// Names the two versions a conflict keeps between markers.
pub(crate) struct MergeLabels<'a> {
    pub(crate) local: &'a str,
    pub(crate) remote: &'a str,
    pub(crate) base: Base,
}

/// Three-way merge by line: every local and remote change since `base` is
/// kept. Where both sides changed the same lines differently, both versions
/// stay in the file between Git-style conflict markers.
pub(crate) fn merge_lines(
    base: &str,
    local: &str,
    remote: &str,
    labels: &MergeLabels<'_>,
) -> String {
    let meets = |one: Span, other: Span| match labels.base {
        Base::Common | Base::Merged | Base::Within => one.overlaps(other),
        Base::Older => one.start <= other.end() && other.start <= one.end(),
    };
    let base_lines = split_lines(base);
    let local_hunks = hunks(base, local);
    let remote_hunks = hunks(base, remote);
    let (mut next_local, mut next_remote) = (0, 0);
    let mut merged = String::new();
    let mut cursor = 0;
    while next_local < local_hunks.len() || next_remote < remote_hunks.len() {
        let (local_start, remote_start) = (next_local, next_remote);
        let local_first = match (local_hunks.get(next_local), remote_hunks.get(next_remote)) {
            (Some(local), Some(remote)) => local.order() <= remote.order(),
            (local, _) => local.is_some(),
        };
        let mut span = if local_first {
            next_local += 1;
            local_hunks[local_start].span()
        } else {
            next_remote += 1;
            remote_hunks[remote_start].span()
        };
        loop {
            if let Some(hunk) = local_hunks
                .get(next_local)
                .filter(|hunk| meets(span, hunk.span()))
            {
                span = span.union(hunk.span());
                next_local += 1;
            } else if let Some(hunk) = remote_hunks
                .get(next_remote)
                .filter(|hunk| meets(span, hunk.span()))
            {
                span = span.union(hunk.span());
                next_remote += 1;
            } else {
                break;
            }
        }
        if span.start > cursor {
            merged.push_str(&base_lines[cursor..span.start].concat());
        }
        let mine = apply_hunks(&base_lines, span, &local_hunks[local_start..next_local]);
        let theirs = apply_hunks(&base_lines, span, &remote_hunks[remote_start..next_remote]);
        if local_start == next_local || mine == theirs {
            merged.push_str(&theirs);
        } else if remote_start == next_remote {
            merged.push_str(&mine);
        } else if span.len == 0 && labels.base != Base::Common && shares_lines(&mine, &theirs) {
            // The base lacks what both had before.
            merged.push_str(&merge_unrelated(&mine, &theirs, labels));
        } else if span.len == 0 && labels.base != Base::Older {
            // In the same order whoever merges, so that two merges of the same
            // versions do not differ.
            let mut both = [mine, theirs];
            both.sort_unstable();
            push_terminated(&mut merged, &both[0]);
            merged.push_str(&both[1]);
        } else if labels.base == Base::Within {
            merged.push_str(&base_lines[span.start..span.end()].concat());
        } else {
            push_conflict(&mut merged, labels, &mine, &theirs);
        }
        cursor = cursor.max(span.end());
    }
    if cursor < base_lines.len() {
        merged.push_str(&base_lines[cursor..].concat());
    }
    merged
}

fn shares_lines(one: &str, other: &str) -> bool {
    let lines = one.lines().collect::<HashSet<_>>();
    (other.lines()).any(|line| !line.trim().is_empty() && lines.contains(line))
}

/// Joins two texts that come from no common one: the lines both have stand
/// once, and where they differ both versions stay between markers.
pub(crate) fn merge_unrelated(local: &str, remote: &str, labels: &MergeLabels<'_>) -> String {
    let (local_lines, remote_lines) = (split_lines(local), split_lines(remote));
    let mut merged = String::new();
    for op in TextDiff::from_lines(local, remote).ops() {
        let mine = local_lines[op.old_range()].concat();
        let theirs = remote_lines[op.new_range()].concat();
        match op {
            DiffOp::Equal { .. } => merged.push_str(&mine),
            _ if labels.base == Base::Within => {}
            DiffOp::Delete { .. } => push_terminated(&mut merged, &mine),
            DiffOp::Insert { .. } => push_terminated(&mut merged, &theirs),
            DiffOp::Replace { .. } => push_conflict(&mut merged, labels, &mine, &theirs),
        }
    }
    merged
}

/// Whether two versions of some lines still stand between markers.
pub(crate) fn has_conflict_marks(text: &str, remote: &str) -> bool {
    let mut open = false;
    for line in text.lines() {
        if line.starts_with("<<<<<<< ") {
            open = true;
        } else if open && line.strip_prefix(">>>>>>> ") == Some(remote) {
            return true;
        }
    }
    false
}

fn apply_hunks(base_lines: &[&str], span: Span, hunks: &[Hunk]) -> String {
    let mut text = String::new();
    let mut at = span.start;
    for hunk in hunks {
        text.push_str(&base_lines[at..hunk.old_index].concat());
        text.push_str(&hunk.lines.concat());
        at = hunk.old_index + hunk.old_len;
    }
    text.push_str(&base_lines[at..span.end()].concat());
    text
}

fn push_terminated(merged: &mut String, text: &str) {
    merged.push_str(text);
    if !text.is_empty() && !text.ends_with('\n') {
        merged.push('\n');
    }
}

fn is_mark(line: &str) -> bool {
    line.starts_with("<<<<<<< ") || line.starts_with(">>>>>>> ") || line.trim_end() == "======="
}

/// Where a conflict is in the lines already, they are not put into another one:
/// what the room does not have yet comes after what it has.
fn push_conflict(merged: &mut String, labels: &MergeLabels<'_>, mine: &str, theirs: &str) {
    if [mine, theirs].iter().any(|side| side.contains("<<<<<<< ")) {
        push_terminated(merged, theirs);
        let known = theirs.lines().collect::<HashSet<_>>();
        let missing = mine
            .split_inclusive('\n')
            .filter(|line| !is_mark(line) && !known.contains(line.trim_end_matches(['\r', '\n'])));
        let missing = missing.collect::<String>();
        if !missing.trim().is_empty() {
            push_conflict(merged, labels, &missing, "");
        }
        return;
    }
    merged.push_str(&format!("<<<<<<< {}\n", labels.local));
    push_terminated(merged, mine);
    merged.push_str("=======\n");
    push_terminated(merged, theirs);
    merged.push_str(&format!(">>>>>>> {}\n", labels.remote));
}

/// Lines added plus lines removed between two texts.
pub(crate) fn changed_lines(from: &str, to: &str) -> usize {
    TextDiff::from_lines(from, to)
        .ops()
        .iter()
        .map(|op| match *op {
            DiffOp::Equal { .. } => 0,
            DiffOp::Delete { old_len, .. } => old_len,
            DiffOp::Insert { new_len, .. } => new_len,
            DiffOp::Replace {
                old_len, new_len, ..
            } => old_len + new_len,
        })
        .sum()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LineEndings {
    None,
    Lf,
    Crlf,
    Mixed,
}

fn line_endings(text: &str) -> LineEndings {
    let crlf = text.matches("\r\n").count();
    match (text.matches('\n').count() - crlf, crlf) {
        (0, 0) => LineEndings::None,
        (_, 0) => LineEndings::Lf,
        (0, _) => LineEndings::Crlf,
        _ => LineEndings::Mixed,
    }
}

/// A save that switched a whole file between LF and CRLF takes the line
/// endings of the shared copy again, so the switch does not count as a change
/// to every line and does not collide with concurrent edits.
pub(crate) fn with_line_endings_of(text: String, shared: &str) -> String {
    match (line_endings(&text), line_endings(shared)) {
        (LineEndings::Crlf, LineEndings::Lf) => text.replace("\r\n", "\n"),
        (LineEndings::Lf, LineEndings::Crlf) => text.replace('\n', "\r\n"),
        _ => text,
    }
}

fn split_lines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        match rest.find('\n') {
            Some(index) => {
                lines.push(&rest[..=index]);
                rest = &rest[index + 1..];
            }
            None => {
                lines.push(rest);
                break;
            }
        }
    }
    lines
}

pub(crate) fn set_meta(txn: &mut TransactionMut, meta: &MapRef, key: &str, value: &str) {
    meta.insert(txn, key, In::Any(Any::String(Arc::from(value))));
}

pub(crate) fn meta_value<T: ReadTxn>(txn: &T, meta: &MapRef, key: &str) -> Option<String> {
    match meta.get(txn, key)? {
        Out::Any(Any::String(value)) => Some(value.to_string()),
        _ => None,
    }
}

/// What names the shared project over all the rooms it is in.
pub(crate) const ROOM: &str = "room";
/// Stands in `meta` once every file of the project is in the room.
pub(crate) const COMPLETE: &str = "complete";

/// The name of the shared project; `None` for a room of a Renium before 0.8.0.
pub(crate) fn room_name(awareness: &Mutex<Awareness>) -> Option<String> {
    let awareness = awareness.lock_recover();
    let doc = awareness.doc();
    let meta = meta_map(doc);
    meta_value(&doc.transact(), &meta, ROOM)
}

/// Whether the room has the project, or only the part of it its host has sent
/// so far.
pub(crate) fn is_complete(awareness: &Mutex<Awareness>) -> bool {
    let awareness = awareness.lock_recover();
    let doc = awareness.doc();
    let meta = meta_map(doc);
    let txn = doc.transact();
    meta_value(&txn, &meta, ROOM).is_none() || meta_value(&txn, &meta, COMPLETE).is_some()
}

pub(crate) fn new_doc() -> Doc {
    Doc::new()
}

pub(crate) fn transact_local(doc: &Doc) -> TransactionMut<'_> {
    doc.transact_mut_with(LOCAL_ORIGIN)
}

#[cfg(test)]
pub(crate) fn new_doc_with_client(client: u64) -> Doc {
    Doc::with_client_id(client)
}

#[cfg(test)]
pub(crate) fn transact_remote(doc: &Doc) -> TransactionMut<'_> {
    doc.transact_mut_with("remote")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_like_files_that_are_not_utf8_keep_their_bytes() {
        let bytes = vec![0x63, 0x61, 0x66, 0xe9, 0x0a];
        assert_eq!(
            Content::from_bytes(Path::new("legacy.txt"), bytes.clone()),
            Content::Binary(bytes)
        );
        assert_eq!(
            Content::from_bytes(
                Path::new("a.luau"),
                b"return 1
"
                .to_vec()
            ),
            Content::Text(
                "return 1
"
                .into()
            )
        );
    }

    #[test]
    fn three_way_line_merge_keeps_both_sides_and_marks_conflicts() {
        let labels = MergeLabels {
            local: "host",
            remote: "room",
            base: Base::Common,
        };
        let base = "local=0\nremote=0\n";
        let cases = [
            (
                base,
                "local=1\nremote=0\n",
                "local=0\nremote=1\n",
                "local=1\nremote=1\n",
            ),
            (
                base,
                "local=1\nremote=0\n",
                "local=2\nremote=0\n",
                "<<<<<<< host\nlocal=1\n=======\nlocal=2\n>>>>>>> room\nremote=0\n",
            ),
            (
                base,
                "local=1\nremote=0\n",
                "local=1\nremote=0\n",
                "local=1\nremote=0\n",
            ),
            (base, base, "local=0\nremote=1\n", "local=0\nremote=1\n"),
            (
                base,
                "top\nlocal=0\nremote=0\n",
                "local=0\nremote=0\nbottom\n",
                "top\nlocal=0\nremote=0\nbottom\n",
            ),
            (
                base,
                "remote=0\n",
                "local=0\nremote=0\nend\n",
                "remote=0\nend\n",
            ),
            ("", "a\n", "b\n", "a\nb\n"),
            (
                "a\nb\n",
                "a\nb\nlocal",
                "a\nb\nremote",
                "a\nb\nlocal\nremote",
            ),
            ("a\nb\nc\n", "a\nB\nc\n", "a\nb\nnew\nc\n", "a\nB\nnew\nc\n"),
            ("a\nb\nc\n", "x\nb\nc\n", "a\nb\ny", "x\nb\ny"),
            (
                "a\nb\nc\nd\n",
                "a\nB\nc\nD\n",
                "a\nb2\nc2\nd\n",
                "a\n<<<<<<< host\nB\nc\n=======\nb2\nc2\n>>>>>>> room\nD\n",
            ),
            (
                "a\nb",
                "a\nlocal",
                "a\nremote",
                "a\n<<<<<<< host\nlocal\n=======\nremote\n>>>>>>> room\n",
            ),
        ];
        for (base, local, remote, merged) in cases {
            assert_eq!(
                merge_lines(base, local, remote, &labels),
                merged,
                "{local:?} + {remote:?}"
            );
        }
    }

    #[test]
    fn two_merges_of_the_same_new_lines_are_alike() {
        let labels = MergeLabels {
            local: "host",
            remote: "room",
            base: Base::Common,
        };
        let merge = |one, other| merge_lines("a\nb\n", one, other, &labels);
        let [one, other] = ["a\nx\nb\n", "a\ny\nb\n"];
        assert_eq!(merge(one, other), "a\nx\ny\nb\n");
        assert_eq!(merge(other, one), merge(one, other));
    }

    #[test]
    fn only_both_marks_of_this_merge_are_a_conflict() {
        let text = |marks: [&str; 2]| format!("{}a\n=======\nb\n{}", marks[0], marks[1]);
        for (marks, is_conflict) in [
            (["<<<<<<< host\n", ">>>>>>> room\n"], true),
            (["", ">>>>>>> room\n"], false),
            (["<<<<<<< host\n", ">>>>>>> branch\n"], false),
        ] {
            assert_eq!(has_conflict_marks(&text(marks), "room"), is_conflict);
        }
    }

    #[test]
    fn a_conflict_that_still_stands_is_not_put_into_another_one() {
        let labels = MergeLabels {
            local: "host",
            remote: "room",
            base: Base::Common,
        };
        let stands = "<<<<<<< host\nmine\n=======\nroom\n>>>>>>> room\n";
        assert_eq!(merge_lines("old\n", stands, "room\n", &labels), {
            "room\n<<<<<<< host\nmine\n=======\n>>>>>>> room\n"
        });
        assert_eq!(merge_lines("old\n", "mine\n", stands, &labels), stands);
    }

    #[test]
    fn a_line_ending_switch_does_not_collide_with_concurrent_edits() {
        let labels = MergeLabels {
            local: "guest",
            remote: "room",
            base: Base::Common,
        };
        let base = "line 1\nline 2\nline 3\nline 4\nline 5\n";
        let remote = "line 1 host\nline 2\nline 3\nline 4\nline 5\n";
        let saved = "line 1\r\nline 2\r\nline 3\r\nline 4\r\nline 5 guest\r\n";
        let local = with_line_endings_of(saved.to_string(), remote);
        assert_eq!(local, "line 1\nline 2\nline 3\nline 4\nline 5 guest\n");
        assert_eq!(
            merge_lines(base, &local, remote, &labels),
            "line 1 host\nline 2\nline 3\nline 4\nline 5 guest\n"
        );
        assert_eq!(
            with_line_endings_of("a\nb\n".to_string(), "x\r\n"),
            "a\r\nb\r\n"
        );
        assert_eq!(
            with_line_endings_of("a\r\nb\n".to_string(), "x\n"),
            "a\r\nb\n"
        );
        assert_eq!(with_line_endings_of("a\r\n".to_string(), "x"), "a\r\n");
    }
}
