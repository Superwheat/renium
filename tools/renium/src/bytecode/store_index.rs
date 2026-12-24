//! The instances of one store by id, by name and by path, kept while a
//! command edits the store in memory.

use std::collections::{HashMap, HashSet};

use anyhow::{Result, bail};
use rayon::prelude::*;

use crate::bytecode::edit::collect_settings_subtree_preorder;
use crate::bytecode::explorer::path_of_names;
use crate::bytecode::query::{document_root_service_name, prefer_shallowest};
use crate::bytecode::target::{LISTED, Route, SEPARATORS, split_number};
use crate::editor::types::EditorInstancePath;
use crate::settings::bytecode::SettingsBytecode;
use crate::settings::tree::settings_children_by_parent;

/// The rows of one name: the first `read` had it when the store was read, in
/// the store's order, and the others got it from an edit.
#[derive(Default)]
struct Named {
    read: usize,
    rows: Vec<usize>,
}

/// The rows of a store by the hash of a text each has.
struct ByText {
    hasher: ahash::RandomState,
    rows: Vec<(u64, usize)>,
}

impl ByText {
    fn of<'a>(count: usize, text: impl Fn(usize) -> &'a str + Sync) -> Self {
        let hasher = ahash::RandomState::new();
        let rows = (0..count).into_par_iter();
        let mut rows = rows
            .map(|row| (hasher.hash_one(text(row)), row))
            .collect::<Vec<_>>();
        rows.par_sort_unstable();
        Self { hasher, rows }
    }

    /// The rows that may have `text`, in the store's order: another text can
    /// have its hash.
    fn candidates(&self, text: &str) -> impl Iterator<Item = usize> {
        let hash = self.hasher.hash_one(text);
        let from = self.rows.partition_point(|(other, _)| *other < hash);
        let alike = self.rows[from..].iter();
        alike
            .take_while(move |(other, _)| *other == hash)
            .map(|(_, row)| *row)
    }
}

/// A path or a name leads to what it led to when the store was read, whatever
/// the edits changed since, and where that is nothing, to what the edits put
/// there. Every instance keeps its row while the index stands: a new one is
/// added behind the others, and a removed one is only noted as removed.
pub(crate) struct StoreIndex {
    read: usize,
    ids: Option<ByText>,
    added_ids: HashMap<String, usize>,
    next_id: usize,
    children: Vec<Vec<usize>>,
    /// The rows by name below each parent looked into.
    names: HashMap<usize, HashMap<String, Named>>,
    /// The rows by the name each was read with.
    read_names: Option<ByText>,
    /// The name each instance was read with that an edit relocated.
    renamed: HashMap<usize, String>,
    /// The rows that got each name from an edit.
    given: HashMap<String, Vec<usize>>,
    removed: HashSet<usize>,
}

pub(crate) enum Located {
    At(usize),
    Missing,
    /// An edit removed what was there.
    Removed,
}

impl StoreIndex {
    pub(crate) fn new(document: &SettingsBytecode) -> Self {
        Self {
            read: document.instances.len(),
            ids: None,
            added_ids: HashMap::new(),
            next_id: 0,
            children: settings_children_by_parent(document),
            names: HashMap::new(),
            read_names: None,
            renamed: HashMap::new(),
            given: HashMap::new(),
            removed: HashSet::new(),
        }
    }

    /// The row of the instance with this id, also of a removed one.
    pub(crate) fn id(&mut self, document: &SettingsBytecode, id: &str) -> Option<usize> {
        if let Some(row) = self.added_ids.get(id) {
            return Some(*row);
        }
        let id_of = |row: usize| document.instances[row].settings_id.as_str();
        let ids = (self.ids).get_or_insert_with(|| ByText::of(self.read, id_of));
        ids.candidates(id).find(|row| id_of(*row) == id)
    }

    /// An id no instance has or had.
    pub(crate) fn fresh_id(&mut self, document: &SettingsBytecode) -> String {
        if self.next_id == 0 {
            self.next_id = super::edit::fresh_id_start(document.instances.len());
        }
        let mut next = self.next_id;
        let id = loop {
            let id = format!("editor:{next:x}");
            next += 1;
            if self.id(document, &id).is_none() {
                break id;
            }
        };
        self.next_id = next;
        id
    }

    pub(crate) fn is_removed(&self, row: usize) -> bool {
        self.removed.contains(&row)
    }

    pub(crate) fn removed(&self) -> Vec<usize> {
        self.removed.iter().copied().collect()
    }

    pub(crate) fn children(&self, row: usize) -> &[usize] {
        &self.children[row]
    }

    /// The instance at `row` and those below it, as the edits left them.
    pub(crate) fn subtree(&self, row: usize) -> Vec<usize> {
        let mut rows = Vec::new();
        collect_settings_subtree_preorder(&self.children, row, &mut rows);
        rows.retain(|row| !self.removed.contains(row));
        rows
    }

    /// The rows named `name` in the whole store.
    fn anywhere(&mut self, document: &SettingsBytecode, name: &str) -> Named {
        let renamed = &self.renamed;
        let read_with = |row: usize| match renamed.get(&row) {
            Some(name) => name.as_str(),
            None => document.instances[row].name.as_str(),
        };
        let names = (self.read_names).get_or_insert_with(|| ByText::of(self.read, read_with));
        let rows = names.candidates(name);
        let mut rows = rows
            .filter(|row| read_with(*row) == name)
            .collect::<Vec<_>>();
        let read = rows.len();
        let given = self.given.get(name).into_iter().flatten();
        let given = given.filter(|row| rows[..read].binary_search(row).is_err());
        let given = given.copied().collect::<Vec<_>>();
        rows.extend(given);
        Named { read, rows }
    }

    fn names(&mut self, document: &SettingsBytecode, parent: usize) -> &HashMap<String, Named> {
        let (read, children) = (self.read, &self.children);
        self.names.entry(parent).or_insert_with(|| {
            let mut names = HashMap::<String, Named>::new();
            let hold = |row: usize| {
                let name = document.instances[row].name.clone();
                let named = names.entry(name).or_default();
                named.read += usize::from(row < read);
                named.rows.push(row);
            };
            children[parent].iter().copied().for_each(hold);
            names
        })
    }

    /// The rows named `name` below `parent`, or in the whole store without
    /// one: of the store as it was read, or as the edits left it.
    pub(crate) fn named(
        &mut self,
        document: &SettingsBytecode,
        (parent, name): (Option<usize>, &str),
        ordinal: Option<usize>,
        as_read: bool,
    ) -> Vec<usize> {
        let whole;
        let named = match parent {
            Some(parent) => self.names(document, parent).get(name),
            None => {
                whole = self.anywhere(document, name);
                Some(&whole)
            }
        };
        let Some(named) = named else {
            return Vec::new();
        };
        let stands = |row: usize| {
            let instance = &document.instances[row];
            instance.name == name && (parent.is_none() || instance.parent_index == parent)
        };
        (named.rows.iter().copied().enumerate())
            .skip(ordinal.map_or(0, |ordinal| ordinal.saturating_sub(1)))
            .take(ordinal.map_or(usize::MAX, |_| 1))
            .filter(|&(at, row)| at < named.read || !as_read && stands(row))
            .map(|(_, row)| row)
            .collect()
    }

    /// What `segments` names from the instance at `from` down.
    pub(crate) fn locate(
        &mut self,
        document: &SettingsBytecode,
        from: usize,
        path: (&[String], &[usize]),
        label: &str,
    ) -> Result<Located> {
        self.settle(document, (label, None), |index, as_read| {
            index.led_by(document, from, path, as_read)
        })
    }

    fn led_by(
        &mut self,
        document: &SettingsBytecode,
        from: usize,
        (segments, ordinals): (&[String], &[usize]),
        as_read: bool,
    ) -> Vec<usize> {
        let mut level = vec![from];
        for (depth, name) in segments.iter().enumerate() {
            let ordinal = ordinals.get(depth).copied();
            level = (level.into_iter())
                .flat_map(|row| self.named(document, (Some(row), name), ordinal, as_read))
                .collect();
        }
        level
    }

    /// What a path written in the instance at `from` means: what it names
    /// there, else in the nearest of those above that has it, unless it is to
    /// be `within` the instance. A single name is also that of the nearest
    /// instance below each of them, or a settings id.
    pub(crate) fn around(
        &mut self,
        document: &SettingsBytecode,
        from: usize,
        path: (&[String], &[usize]),
        label: &str,
        within: bool,
    ) -> Result<Located> {
        let parent = |row: &usize| document.instances[*row].parent_index;
        for place in std::iter::successors(Some(from), parent) {
            let own = (place == from).then_some(from);
            let found = self.settle(document, (label, own), |index, as_read| match path {
                ([name], []) => index.nearest_below(document, place, name, as_read),
                _ => index.led_by(document, place, path, as_read),
            })?;
            if within || !matches!(found, Located::Missing) {
                return Ok(found);
            }
        }
        let row = self.id(document, label);
        Ok(match row {
            Some(row) if self.is_removed(row) => Located::Removed,
            Some(row) => Located::At(row),
            None => Located::Missing,
        })
    }

    fn nearest_below(
        &mut self,
        document: &SettingsBytecode,
        place: usize,
        name: &str,
        as_read: bool,
    ) -> Vec<usize> {
        let children = self.named(document, (Some(place), name), None, as_read);
        if !children.is_empty() || self.children[place].is_empty() {
            return children;
        }
        let parent = |row: &usize| document.instances[*row].parent_index;
        let mut found = self.named(document, (None, name), None, as_read);
        let depth = |row: usize| {
            std::iter::successors(parent(&row), parent).position(|above| above == place)
        };
        let nearest = found.iter().filter_map(|row| depth(*row)).min();
        found.retain(|row| nearest.is_some() && depth(*row) == nearest);
        found
    }

    /// What a path as it was typed names from the instance at `from` down.
    pub(crate) fn below(
        &mut self,
        document: &SettingsBytecode,
        from: usize,
        path: &Route<'_>,
        label: &str,
    ) -> Result<Located> {
        self.settle(document, (label, None), |index, as_read| {
            index.led_to(document, from, path, as_read)
        })
    }

    fn led_to(
        &mut self,
        document: &SettingsBytecode,
        from: usize,
        path: &Route<'_>,
        as_read: bool,
    ) -> Vec<usize> {
        let text = match path {
            Route::Text(text) => *text,
            Route::Names(names) => {
                return names.iter().fold(vec![from], |level, name| {
                    let level = level.into_iter();
                    let below = |row| self.named(document, (Some(row), name), None, as_read);
                    level.flat_map(below).collect()
                });
            }
        };
        let mut found = self.along(document, (from, text), None, as_read);
        if found.iter().any(|(_, numbered)| *numbered) {
            // Beside a number, a name without one is the first of its siblings.
            found = self.along(document, (from, text), Some(1), as_read);
        }
        found.into_iter().map(|(row, _)| row).collect()
    }

    /// The instances `text` leads to below the one at `from`, each with
    /// whether a number led there. A name of the store ends at any separator
    /// of the text, as it may hold some itself; one without a number is the
    /// sibling `plain`, or each of them.
    fn along(
        &mut self,
        document: &SettingsBytecode,
        (from, text): (usize, &str),
        plain: Option<usize>,
        as_read: bool,
    ) -> Vec<(usize, bool)> {
        let mut found = Vec::new();
        let ends = text.match_indices(SEPARATORS).map(|(at, _)| at);
        for end in ends.chain([text.len()]) {
            let name = &text[..end];
            let below = |index: &mut Self, name: &str, ordinal| {
                index.named(document, (Some(from), name), ordinal, as_read)
            };
            let mut rows = below(self, name, plain);
            let mut numbered = false;
            if rows.is_empty()
                && let Some((name, number)) = split_number(name)
            {
                rows = below(self, name, Some(number));
                numbered = true;
            }
            for row in rows {
                match text.get(end + 1..) {
                    None => found.push((row, numbered)),
                    Some(rest) => {
                        let rest = self.along(document, (row, rest), plain, as_read);
                        found.extend(
                            rest.into_iter()
                                .map(|(row, below)| (row, numbered || below)),
                        );
                    }
                }
            }
        }
        found
    }

    /// What `raw` names as every store command takes a target: a path with
    /// or without the service, a settings id, or a name.
    pub(crate) fn target(&mut self, document: &SettingsBytecode, raw: &str) -> Result<Located> {
        let Some(root) = document.instances.iter().position(is_root) else {
            return Ok(Located::Missing);
        };
        let path = Route::of(raw);
        let from_service = path.below(document_root_service_name(document));
        let found = self.settle(document, (raw, None), |index, as_read| {
            let found = match &from_service {
                None => Vec::new(),
                Some(None) => vec![root],
                Some(Some(path)) => index.led_to(document, root, path, as_read),
            };
            match found.is_empty() {
                true => index.led_to(document, root, &path, as_read),
                false => found,
            }
        })?;
        if !matches!(found, Located::Missing) {
            return Ok(found);
        }
        if let Some(row) = self.id(document, raw) {
            return Ok(match self.is_removed(row) {
                true => Located::Removed,
                false => Located::At(row),
            });
        }
        self.settle(document, (raw, None), |index, as_read| {
            let rows = index.named(document, (None, raw), None, as_read);
            prefer_shallowest(document, &rows)
        })
    }

    /// The one instance of `rows`. Several are told by their paths, below the
    /// instance `own` where that one is asked for a `label` of its own.
    fn settle(
        &mut self,
        document: &SettingsBytecode,
        (label, own): (&str, Option<usize>),
        mut rows: impl FnMut(&mut Self, bool) -> Vec<usize>,
    ) -> Result<Located> {
        let was = rows(self, true);
        let gone = was.iter().all(|row| self.is_removed(*row));
        let found = if was.len() < 2 && gone {
            let mut now = rows(self, false);
            now.retain(|row| !was.contains(row) && !self.is_removed(*row));
            now
        } else {
            was.clone()
        };
        match found[..] {
            [row] => Ok(Located::At(row)),
            [] if was.is_empty() => Ok(Located::Missing),
            [] => Ok(Located::Removed),
            _ => {
                let shown = found.iter().take(LISTED);
                let paths = shown.map(|row| self.path_text(document, *row, own));
                let paths = paths.collect::<Vec<_>>().join(", ");
                let more = match found.len().saturating_sub(LISTED) {
                    0 => String::new(),
                    more => format!(" and {more} more"),
                };
                bail!(
                    "{label} names {} instances: {paths}{more}. Give one of these paths",
                    found.len()
                )
            }
        }
    }

    /// The path of the instance at `row` as every command takes it, from below
    /// the one at `from` where that is given.
    pub(crate) fn path_text(
        &mut self,
        document: &SettingsBytecode,
        row: usize,
        from: Option<usize>,
    ) -> String {
        let parent = |row: &usize| document.instances[*row].parent_index;
        let line = std::iter::successors(Some(row), parent);
        let mut names = line
            .take_while(|row| Some(*row) != from)
            .map(|row| {
                let name = document.instances[row].name.as_str();
                let siblings = parent(&row)
                    .and_then(|parent| self.names(document, parent).get(name))
                    .filter(|named| named.rows.len() > 1);
                let before =
                    siblings.and_then(|named| named.rows.iter().position(|held| *held == row));
                (name, before.map(|before| before + 1))
            })
            .collect::<Vec<_>>();
        names.reverse();
        path_of_names(&names)
    }

    /// Where the instance at `row` stands. Its number and those above it
    /// count the siblings an edit took away too.
    pub(crate) fn path(&mut self, document: &SettingsBytecode, row: usize) -> EditorInstancePath {
        let mut path = EditorInstancePath {
            path_segments: Vec::new(),
            path_ordinals: Vec::new(),
            ..Default::default()
        };
        let mut next = Some(row);
        while let Some(row) = next {
            let instance = &document.instances[row];
            next = instance.parent_index;
            let before = next.and_then(|parent| {
                let named = self.names(document, parent).get(&instance.name)?;
                named.rows.iter().position(|held| *held == row)
            });
            path.path_segments.push(instance.name.clone());
            path.path_ordinals.push(before.unwrap_or(0) + 1);
        }
        path.path_segments.reverse();
        path.path_ordinals.reverse();
        path
    }

    /// Takes in the instance an edit put behind the others.
    pub(crate) fn added(&mut self, document: &SettingsBytecode) {
        let row = self.children.len();
        let instance = &document.instances[row];
        self.children.push(Vec::new());
        self.added_ids.insert(instance.settings_id.clone(), row);
        if let Some(parent) = instance.parent_index {
            self.children[parent].push(row);
        }
        self.name_given(document, row, false);
    }

    /// Runs `edit`, which gives the instance at `row` another name or the
    /// parent `parent`.
    pub(crate) fn relocate(
        &mut self,
        document: &mut SettingsBytecode,
        (row, parent): (usize, Option<usize>),
        edit: impl FnOnce(&mut SettingsBytecode) -> Result<()>,
    ) -> Result<()> {
        let from = document.instances[row].parent_index;
        for place in [from, parent].into_iter().flatten() {
            self.names(document, place);
        }
        if row < self.read {
            let name = &document.instances[row].name;
            (self.renamed).entry(row).or_insert_with(|| name.clone());
        }
        edit(document)?;
        if let (Some(from), Some(to)) = (from, parent)
            && from != to
        {
            self.children[from].retain(|child| *child != row);
            let siblings = &mut self.children[to];
            let new = siblings.iter().position(|child| *child >= self.read);
            siblings.insert(new.unwrap_or(siblings.len()), row);
        }
        self.name_given(document, row, true);
        Ok(())
    }

    fn name_given(&mut self, document: &SettingsBytecode, row: usize, had_one: bool) {
        let instance = &document.instances[row];
        let names = instance
            .parent_index
            .and_then(|parent| self.names.get_mut(&parent));
        let named = names.map(|names| &mut names.entry(instance.name.clone()).or_default().rows);
        let given = self.given.entry(instance.name.clone()).or_default();
        for rows in named.into_iter().chain([given]) {
            if !had_one || !rows.contains(&row) {
                rows.push(row);
            }
        }
    }

    /// Notes that an edit removes the instances at `rows`.
    pub(crate) fn remove(&mut self, rows: &[usize]) {
        self.removed.extend(rows);
    }
}

fn is_root(instance: &crate::settings::bytecode::SettingsBytecodeInstance) -> bool {
    instance.parent_index.is_none()
}
