use ahash::{AHashMap, AHashSet};

use crate::editor::types::EditorInstancePath;
use crate::settings::bytecode::SettingsBytecode;
use crate::system::files::unique_child_stem;

/// Both offline comparison and Live Sync bound quadratic duplicate searches.
pub(crate) const DUPLICATE_REPAIR_GROUP_LIMIT: usize = 512;

pub(crate) fn assign_editor_instance_paths(
    document: &SettingsBytecode,
    children_by_parent: &[Vec<usize>],
    index: usize,
    path_segments: &mut Vec<String>,
    path_ordinals: &mut Vec<usize>,
    out: &mut [Option<EditorInstancePath>],
) {
    if let Some(slot) = out.get_mut(index) {
        *slot = Some(EditorInstancePath {
            path_segments: path_segments.clone(),
            path_ordinals: path_ordinals.clone(),
            ..Default::default()
        });
    }
    let mut seen_names = AHashMap::<&str, usize>::new();
    for child_index in children_by_parent.get(index).map_or(&[][..], Vec::as_slice) {
        let child = &document.instances[*child_index];
        let child_ordinal = seen_names
            .entry(&child.name)
            .and_modify(|count| *count += 1)
            .or_insert(1);
        path_segments.push(child.name.clone());
        path_ordinals.push(*child_ordinal);
        assign_editor_instance_paths(
            document,
            children_by_parent,
            *child_index,
            path_segments,
            path_ordinals,
            out,
        );
        path_segments.pop();
        path_ordinals.pop();
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static WHOLE_STORE_PASSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Notes a pass over every instance of a store, or every child of a parent, so
/// a test can tell an edit of many items that reads them once from one that
/// reads them per item.
pub(crate) fn count_whole_store_pass() {
    #[cfg(test)]
    WHOLE_STORE_PASSES.with(|passes| passes.set(passes.get() + 1));
}

pub(crate) fn settings_children_by_parent(document: &SettingsBytecode) -> Vec<Vec<usize>> {
    count_whole_store_pass();
    let mut children = vec![Vec::new(); document.instances.len()];
    for (index, instance) in document.instances.iter().enumerate() {
        if let Some(parent_index) = instance.parent_index
            && let Some(bucket) = children.get_mut(parent_index)
        {
            bucket.push(index);
        }
    }
    children
}

pub(crate) fn editor_service_root_index(
    document: &SettingsBytecode,
    service: &str,
) -> Option<usize> {
    document
        .instances
        .iter()
        .enumerate()
        .find_map(|(index, instance)| {
            (instance.parent_index.is_none() && instance.name == service).then_some(index)
        })
        .or_else(|| {
            document
                .instances
                .iter()
                .position(|instance| instance.parent_index.is_none())
        })
}

pub(crate) fn editor_child_stems(
    document: &SettingsBytecode,
    child_indices: &[usize],
) -> Vec<(usize, String, usize)> {
    child_stems(document, child_indices).0
}

/// `editor_child_stems`, and whether one of them has a number.
pub(crate) fn child_stems(
    document: &SettingsBytecode,
    child_indices: &[usize],
) -> (Vec<(usize, String, usize)>, bool) {
    count_whole_store_pass();
    let mut name_counters = AHashMap::<&str, usize>::with_capacity(child_indices.len());
    let mut used_stem_keys = AHashSet::with_capacity(child_indices.len());
    let mut next_suffix_by_base = AHashMap::new();
    let mut named_children = Vec::with_capacity(child_indices.len());
    for child_index in child_indices {
        let child = &document.instances[*child_index];
        let count = name_counters.entry(&child.name).or_insert(0);
        *count += 1;
        let child_stem = unique_child_stem(
            &child.name,
            &child.class_name,
            &mut used_stem_keys,
            &mut next_suffix_by_base,
        );
        named_children.push((*child_index, child_stem, *count));
    }
    (named_children, !next_suffix_by_base.is_empty())
}
