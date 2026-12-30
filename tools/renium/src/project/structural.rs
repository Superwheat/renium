use std::cell::LazyCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use ahash::{AHashMap, AHashSet};
use anyhow::{Context, Result};
use serde_json::{Map, Value, json};

use crate::bytecode::edit::{
    instance_path_parts_key, path_ordinals_from_value, path_segments_from_value,
};
use crate::bytecode::references::{PlacedStores, set_reference_target};
use crate::editor::sync::is_lua_source_class;
use crate::editor::types::EditorInstancePath;
use crate::settings::bytecode::{
    SETTINGS_REFERENCE_SELECTOR_KEYS, SettingsBytecode, SettingsBytecodeInstance,
    for_each_reference, visit_reference_objects_mut,
};
use crate::settings::tree::editor_service_root_index;

pub(crate) struct MovedReference {
    pub(crate) settings_id: String,
    pub(crate) path_segments: Vec<String>,
    pub(crate) path_ordinals: Vec<usize>,
}

impl MovedReference {
    /// Has `reference` lead to it, by its place.
    pub(crate) fn name_in(&self, reference: &mut Map<String, Value>) {
        for selector in SETTINGS_REFERENCE_SELECTOR_KEYS {
            reference.remove(selector);
        }
        reference.insert("settingsId".to_string(), json!(self.settings_id));
        reference.insert("pathSegments".to_string(), json!(self.path_segments));
        reference.insert("pathOrdinals".to_string(), json!(self.path_ordinals));
    }
}

/// Every store of the project with this source root by its `store_key`.
pub(crate) fn store_paths(src_root: &Path) -> Result<BTreeMap<String, PathBuf>> {
    let source = super::storage::source_for_instances(src_root);
    let stores = super::storage::stores_beside(source.as_deref().unwrap_or(src_root))?;
    let keyed = |file: PathBuf| {
        let key = super::storage::store_key(&file);
        Ok((key.context("Settings path has no service name")?, file))
    };
    stores.into_iter().map(keyed).collect()
}

/// Whether a reference to the place that an instance left is one to it: it does
/// not have the id of another one of the `stores`, which can stand there now.
pub(crate) fn is_to_moved(
    stores: &BTreeMap<String, SettingsBytecode>,
) -> impl Fn(&Map<String, Value>, &MovedReference) -> bool {
    let ids = LazyCell::new(|| {
        let rows = stores.values().flat_map(|store| &store.instances);
        rows.map(|row| row.settings_id.as_str())
            .collect::<AHashSet<_>>()
    });
    move |reference, moved| {
        let id = reference.get("settingsId").and_then(Value::as_str);
        id.is_none_or(|id| id == moved.settings_id || !ids.contains(id))
    }
}

/// Has the references of `record` to a place that an instance left name where
/// it `moved`.
pub(crate) fn rewrite_moved_references(
    record: &mut Map<String, Value>,
    moved: &HashMap<String, MovedReference>,
    is_it: impl Fn(&Map<String, Value>, &MovedReference) -> bool,
) -> bool {
    let mut changed = false;
    visit_reference_objects_mut(record, |object| {
        let Some(path_segments) = object
            .get("pathSegments")
            .and_then(path_segments_from_value)
        else {
            return;
        };
        let Some(path_ordinals) = object
            .get("pathOrdinals")
            .and_then(path_ordinals_from_value)
        else {
            return;
        };
        let target = moved.get(&instance_path_parts_key(&path_segments, &path_ordinals));
        let Some(target) = target.filter(|target| is_it(object, target)) else {
            return;
        };
        changed = true;
        target.name_in(object);
    });
    changed
}

/// The places of instances by the `store_key` of their store and their id.
pub(crate) struct NamedById<'a> {
    placed: &'a PlacedStores,
    places: HashMap<String, HashMap<String, EditorInstancePath>>,
}

/// The store a reference by an id leads into, and that id.
fn named_by_id<'a>(
    reference: &'a Map<String, Value>,
    placed: &'a PlacedStores,
) -> Option<(&'a str, &'a str)> {
    let segments = reference.get("pathSegments")?.as_array()?;
    Some((
        placed.store_of(segments)?,
        reference.get("settingsId")?.as_str()?,
    ))
}

/// The stores that the references of `holder` by an id lead into, by their
/// `store_key`.
pub(crate) fn stores_named_by_id(
    holder: &SettingsBytecode,
    placed: &PlacedStores,
) -> BTreeSet<String> {
    let mut stores = BTreeSet::new();
    for row in &holder.instances {
        for value in row.properties.values().chain(row.attributes.values()) {
            for_each_reference(value, &mut |reference| {
                if let Some((store, _)) = named_by_id(reference, placed)
                    && !stores.contains(store)
                {
                    stores.insert(store.to_string());
                }
            });
        }
    }
    stores
}

impl<'a> NamedById<'a> {
    /// Those of the `stores` that the references of the `holders` name so.
    pub(crate) fn of<'d>(
        holders: impl IntoIterator<Item = &'d SettingsBytecode>,
        stores: &BTreeMap<String, SettingsBytecode>,
        placed: &'a PlacedStores,
    ) -> Self {
        let mut named = BTreeMap::<String, HashSet<String>>::new();
        for row in holders.into_iter().flat_map(|holder| &holder.instances) {
            for value in row.properties.values().chain(row.attributes.values()) {
                for_each_reference(value, &mut |reference| {
                    let named_by_id = named_by_id(reference, placed);
                    if let Some((store, id)) =
                        named_by_id.filter(|(at, _)| stores.contains_key(*at))
                    {
                        let ids = named.entry(store.to_string()).or_default();
                        ids.insert(id.to_string());
                    }
                });
            }
        }
        let places = named.into_iter().map(|(store, ids)| {
            let instances = &stores[&store].instances;
            let rows = (instances.iter().enumerate())
                .filter(|(_, instance)| ids.contains(&instance.settings_id))
                .map(|(row, _)| row)
                .collect::<Vec<_>>();
            let places = placed.paths(&stores[&store], &store, &rows).into_iter();
            let places = places.map(|(row, place)| (instances[row].settings_id.clone(), place));
            (store, places.collect())
        });
        let places = places.collect();
        Self { placed, places }
    }

    /// Has the references of `record` to them name their places, and answers
    /// whether one did not.
    pub(crate) fn refer(&self, record: &mut Map<String, Value>) -> bool {
        let mut changed = false;
        if self.places.is_empty() {
            return changed;
        }
        visit_reference_objects_mut(record, |reference| {
            let target = named_by_id(reference, self.placed)
                .and_then(|(store, id)| self.places.get(store)?.get_key_value(id));
            let Some((id, place)) = target else {
                return;
            };
            if reference.get("pathSegments") != Some(&json!(place.path_segments))
                || reference.get("pathOrdinals") != Some(&json!(place.path_ordinals))
            {
                set_reference_target(reference, id, place);
                changed = true;
            }
        });
        changed
    }
}

enum IndexedLocations {
    One(usize, usize, u32),
    Many(Vec<(usize, usize, u32)>),
}

impl IndexedLocations {
    fn push(&mut self, item: (usize, usize, u32)) {
        match self {
            Self::One(s, i, p) => {
                *self = Self::Many(vec![(*s, *i, *p), item]);
            }
            Self::Many(list) => list.push(item),
        }
    }

    fn as_slice<'a>(
        &'a self,
        single: &'a mut [(usize, usize, u32); 1],
    ) -> &'a [(usize, usize, u32)] {
        match self {
            Self::One(s, i, p) => {
                single[0] = (*s, *i, *p);
                &single[..]
            }
            Self::Many(list) => list.as_slice(),
        }
    }
}

fn index_document_locations<'a>(
    docs: &[(&'a str, &'a SettingsBytecode)],
    intern: &mut AHashMap<(u32, &'a str, usize), u32>,
    next_id: &mut u32,
) -> AHashMap<&'a str, IndexedLocations> {
    let total: usize = docs.iter().map(|(_, doc)| doc.instances.len()).sum();
    let mut locations = AHashMap::<&'a str, IndexedLocations>::with_capacity(total);
    let mut name_counts = AHashMap::<&'a str, usize>::new();
    let mut stack = Vec::<(usize, u32)>::new();
    for (doc_index, &(service, document)) in docs.iter().enumerate() {
        let count = document.instances.len();
        let Some(root_index) = editor_service_root_index(document, service) else {
            continue;
        };
        let mut head = vec![usize::MAX; count];
        let mut next = vec![usize::MAX; count];
        for index in (0..count).rev() {
            if let Some(parent) = document.instances[index].parent_index
                && parent < count
            {
                next[index] = head[parent];
                head[parent] = index;
            }
        }
        let mut visited = vec![false; count];
        let root_path_id = *intern.entry((0, service, 1)).or_insert_with(|| {
            let id = *next_id;
            *next_id += 1;
            id
        });
        visited[root_index] = true;
        stack.clear();
        stack.push((root_index, root_path_id));
        while let Some((index, path_id)) = stack.pop() {
            let id = document.instances[index].settings_id.as_str();
            let entry = (doc_index, index, path_id);
            locations
                .entry(id)
                .and_modify(|existing| existing.push(entry))
                .or_insert(IndexedLocations::One(doc_index, index, path_id));
            let first_child = head[index];
            if first_child == usize::MAX {
                continue;
            }
            let single_child = next[first_child] == usize::MAX;
            if !single_child {
                name_counts.clear();
            }
            let mut child = first_child;
            while child != usize::MAX {
                if !visited[child] {
                    visited[child] = true;
                    let name = document.instances[child].name.as_str();
                    let ordinal = if single_child {
                        1
                    } else {
                        let count = name_counts.entry(name).or_insert(0);
                        *count += 1;
                        *count
                    };
                    let child_path_id =
                        *intern.entry((path_id, name, ordinal)).or_insert_with(|| {
                            let id = *next_id;
                            *next_id += 1;
                            id
                        });
                    stack.push((child, child_path_id));
                }
                child = next[child];
            }
        }
    }
    locations
}

/// Whether an instance can be the other later: a folder turns into a script,
/// and a script into another kind of one, by the files in it.
fn of_one_kind(was: &SettingsBytecodeInstance, is: &SettingsBytecodeInstance) -> bool {
    let by_files = |class: &str| class == "Folder" || is_lua_source_class(class);
    was.class_name == is.class_name || by_files(&was.class_name) && by_files(&is.class_name)
}

pub(crate) fn moved_references_between_documents(
    before: &BTreeMap<String, SettingsBytecode>,
    after: &BTreeMap<String, SettingsBytecode>,
    placed: &PlacedStores,
) -> HashMap<String, MovedReference> {
    let _span = crate::app::profile::span("moved references between documents");
    let before_docs: Vec<(&str, &SettingsBytecode)> = before
        .iter()
        .map(|(service, doc)| (service.as_str(), doc))
        .collect();
    let after_docs: Vec<(&str, &SettingsBytecode)> = after
        .iter()
        .map(|(service, doc)| (service.as_str(), doc))
        .collect();
    let prefix_preserved = before_docs.iter().all(|&(service, bdoc)| {
        let Some(adoc) = after.get(service) else {
            return false;
        };
        bdoc.instances.len() <= adoc.instances.len()
            && editor_service_root_index(bdoc, service) == editor_service_root_index(adoc, service)
            && bdoc.instances.iter().zip(&adoc.instances).all(|(b, a)| {
                b.settings_id == a.settings_id
                    && b.name == a.name
                    && b.parent_index == a.parent_index
            })
    });
    if prefix_preserved {
        return HashMap::new();
    }
    let total_nodes: usize = before_docs
        .iter()
        .map(|(_, doc)| doc.instances.len())
        .sum::<usize>()
        .max(after_docs.iter().map(|(_, doc)| doc.instances.len()).sum());
    let mut intern = AHashMap::<(u32, &str, usize), u32>::with_capacity(total_nodes);
    let mut next_id = 1_u32;
    let before_locs = index_document_locations(&before_docs, &mut intern, &mut next_id);
    let after_locs = index_document_locations(&after_docs, &mut intern, &mut next_id);
    drop(intern);

    let mut moved_pairs = Vec::<(usize, usize, usize, usize)>::new();
    let mut old_single = [(0, 0, 0)];
    let mut new_single = [(0, 0, 0)];
    for (settings_id, old_entry) in &before_locs {
        let Some(new_entry) = after_locs.get(settings_id) else {
            continue;
        };
        if let (IndexedLocations::One(bs, bi, bp), IndexedLocations::One(as_, ai, ap)) =
            (old_entry, new_entry)
        {
            if bp != ap
                && of_one_kind(
                    &before_docs[*bs].1.instances[*bi],
                    &after_docs[*as_].1.instances[*ai],
                )
            {
                moved_pairs.push((*bs, *bi, *as_, *ai));
            }
            continue;
        }
        let old_slice = old_entry.as_slice(&mut old_single);
        let new_slice = new_entry.as_slice(&mut new_single);
        let removed: Vec<_> = old_slice
            .iter()
            .copied()
            .filter(|(_, _, bp)| !new_slice.iter().any(|(_, _, ap)| ap == bp))
            .collect();
        let added: Vec<_> = new_slice
            .iter()
            .copied()
            .filter(|(_, _, ap)| !old_slice.iter().any(|(_, _, bp)| bp == ap))
            .collect();
        if let ([(bs, bi, _)], [(as_, ai, _)]) = (removed.as_slice(), added.as_slice())
            && of_one_kind(
                &before_docs[*bs].1.instances[*bi],
                &after_docs[*as_].1.instances[*ai],
            )
        {
            moved_pairs.push((*bs, *bi, *as_, *ai));
        }
    }
    if moved_pairs.is_empty() {
        return HashMap::new();
    }

    let mut before_indices: Vec<Vec<usize>> = vec![Vec::new(); before_docs.len()];
    let mut after_indices: Vec<Vec<usize>> = vec![Vec::new(); after_docs.len()];
    for &(bs, bi, as_, ai) in &moved_pairs {
        before_indices[bs].push(bi);
        after_indices[as_].push(ai);
    }
    let before_paths: Vec<HashMap<usize, crate::editor::types::EditorInstancePath>> = before_docs
        .iter()
        .zip(before_indices)
        .map(|((service, doc), indices)| {
            if indices.is_empty() {
                HashMap::new()
            } else {
                placed.paths(doc, service, &indices)
            }
        })
        .collect();
    let after_paths: Vec<HashMap<usize, crate::editor::types::EditorInstancePath>> = after_docs
        .iter()
        .zip(after_indices)
        .map(|((service, doc), indices)| {
            if indices.is_empty() {
                HashMap::new()
            } else {
                placed.paths(doc, service, &indices)
            }
        })
        .collect();

    let mut moved = HashMap::with_capacity(moved_pairs.len());
    for (bs, bi, as_, ai) in moved_pairs {
        let (Some(old_path), Some(new_path)) =
            (before_paths[bs].get(&bi), after_paths[as_].get(&ai))
        else {
            continue;
        };
        let old_key = instance_path_parts_key(&old_path.path_segments, &old_path.path_ordinals);
        moved.insert(
            old_key,
            MovedReference {
                settings_id: after_docs[as_].1.instances[ai].settings_id.clone(),
                path_segments: new_path.path_segments.clone(),
                path_ordinals: new_path.path_ordinals.clone(),
            },
        );
    }
    moved
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::bytecode::{SETTINGS_BINARY_VERSION, SettingsBytecodeInstance};

    fn make_doc(instances: Vec<SettingsBytecodeInstance>) -> SettingsBytecode {
        SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances,
        }
    }

    fn inst(id: &str, name: &str, class: &str, parent: Option<usize>) -> SettingsBytecodeInstance {
        SettingsBytecodeInstance::new(id.into(), name.into(), class.into(), parent)
    }

    #[test]
    fn moved_references_detects_rename_reparent_ordinal_shift_and_cross_service_move() {
        let mut before = BTreeMap::new();
        before.insert(
            "Workspace".to_string(),
            make_doc(vec![
                inst("ws", "Workspace", "Workspace", None),
                inst("a", "FolderA", "Folder", Some(0)),
                inst("b", "FolderB", "Folder", Some(0)),
                inst("same1", "Dup", "Part", Some(1)),
                inst("same2", "Dup", "Part", Some(1)),
                inst("xmove", "Cross", "Part", Some(1)),
                inst("cls", "Morph", "Part", Some(1)),
                inst("dup_id", "Clone", "Part", Some(1)),
                inst("dup_id", "Clone", "Part", Some(2)),
            ]),
        );
        before.insert(
            "ServerStorage".to_string(),
            make_doc(vec![inst("ss", "ServerStorage", "ServerStorage", None)]),
        );

        let mut after = BTreeMap::new();
        after.insert(
            "Workspace".to_string(),
            make_doc(vec![
                inst("ws", "Workspace", "Workspace", None),
                inst("a", "FolderA", "Folder", Some(0)),
                inst("b", "FolderB", "Folder", Some(0)),
                // same1 removed so same2 shifts from ordinal 2 to ordinal 1
                inst("same2", "Dup", "Part", Some(1)),
                // cls changed class, must not be reported as moved
                inst("cls", "MorphRenamed", "Model", Some(1)),
                // one of two duplicate settings_ids moved
                inst("dup_id", "Clone", "Part", Some(1)),
                inst("dup_id", "CloneMoved", "Part", Some(2)),
            ]),
        );
        after.insert(
            "ServerStorage".to_string(),
            make_doc(vec![
                inst("ss", "ServerStorage", "ServerStorage", None),
                inst("xmove", "Cross", "Part", Some(0)),
            ]),
        );

        let moved = moved_references_between_documents(&before, &after, &PlacedStores::default());
        assert_eq!(moved.len(), 3);

        let ord_key = instance_path_parts_key(
            &["Workspace".into(), "FolderA".into(), "Dup".into()],
            &[1, 1, 2],
        );
        assert_eq!(moved[&ord_key].settings_id, "same2");
        assert_eq!(moved[&ord_key].path_ordinals, vec![1, 1, 1]);

        let cross_key = instance_path_parts_key(
            &["Workspace".into(), "FolderA".into(), "Cross".into()],
            &[1, 1, 1],
        );
        assert_eq!(moved[&cross_key].settings_id, "xmove");
        assert_eq!(
            moved[&cross_key].path_segments,
            vec!["ServerStorage", "Cross"]
        );

        let dup_key = instance_path_parts_key(
            &["Workspace".into(), "FolderB".into(), "Clone".into()],
            &[1, 1, 1],
        );
        assert_eq!(moved[&dup_key].settings_id, "dup_id");
        assert_eq!(
            moved[&dup_key].path_segments,
            vec!["Workspace", "FolderB", "CloneMoved"]
        );
    }
}
