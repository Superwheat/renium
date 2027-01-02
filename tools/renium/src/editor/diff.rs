use std::collections::{HashMap, HashSet};

use ahash::AHashSet;
use rayon::prelude::*;
use rbx_reflection::ReflectionDatabase;
use serde_json::{Map, Value};

use crate::editor::paths::{build_editor_instance_paths, build_editor_instance_paths_for_indices};
use crate::editor::review::{
    EditorReferenceIds, OutsideReferencePaths, is_engine_managed_editor_property,
    is_externally_managed_editor_property, normalize_editor_bridge_value,
};
use crate::editor::sync::is_lua_source_class;
use crate::editor::types::{
    EditorBinaryImport, EditorChangeSet, EditorInstanceChange, EditorInstanceDescriptor,
    EditorInstancePath, EditorPropertyChange, EditorPropertyFilter, EditorSourceChange,
};
use crate::rbx::encode::rbx_logical_property_name;
use crate::settings::EXTERNAL_SOURCE_MARKER;
use crate::settings::bytecode::{SettingsBytecode, SettingsBytecodeInstance};
use crate::settings::equivalence::is_reconciliation_protected_workspace_camera;
use crate::settings::tree::editor_service_root_index;

const MAX_EDITOR_MATCH_FIELDS: usize = 64;
const MAX_EDITOR_MATCH_TOTAL_BYTES: usize = 512;
const MAX_EDITOR_MATCH_CANDIDATES_TO_SCORE: usize = 32;

pub(crate) type EditorSiblingGroupCounts<'a> = HashMap<(usize, &'a str), Vec<usize>>;

pub(crate) fn editor_sibling_group_counts(
    document: &SettingsBytecode,
) -> EditorSiblingGroupCounts<'_> {
    crate::settings::tree::count_whole_store_pass();
    let mut counts = HashMap::<_, Vec<usize>>::new();
    for (index, instance) in document.instances.iter().enumerate() {
        let Some(parent_index) = instance.parent_index else {
            continue;
        };
        counts
            .entry((parent_index, instance.name.as_str()))
            .or_default()
            .push(index);
    }
    counts
}

fn editor_match_field_priority(attribute: bool, name: &str) -> usize {
    if attribute {
        return 0;
    }
    if matches!(
        name,
        "Value"
            | "Text"
            | "CFrame"
            | "WorldPivot"
            | "Position"
            | "Orientation"
            | "Size"
            | "Color"
            | "Transparency"
            | "Enabled"
    ) {
        return 1;
    }
    2
}

fn settings_value_contains_reference(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(settings_value_contains_reference),
        Value::Object(object) => {
            object.get("_type").and_then(Value::as_str) == Some("Ref")
                || object.contains_key("Ref")
                || object.values().any(settings_value_contains_reference)
        }
        _ => false,
    }
}

fn collect_editor_reference_indices(
    value: &Value,
    ids: &EditorReferenceIds<'_>,
    indices: &mut HashSet<usize>,
) {
    match value {
        Value::Array(items) => {
            for item in items {
                collect_editor_reference_indices(item, ids, indices);
            }
        }
        Value::Object(object) => {
            let reference = if object.get("_type").and_then(Value::as_str) == Some("Ref") {
                Some(object)
            } else {
                object.get("Ref").and_then(Value::as_object)
            };
            if let Some(index) = reference.and_then(|reference| ids.resolve(reference)) {
                indices.insert(index);
            }
            for nested in object.values() {
                collect_editor_reference_indices(nested, ids, indices);
            }
        }
        _ => {}
    }
}

/// The properties that the `siblings` of a class hold.
fn held_names<'a>(
    document: &'a SettingsBytecode,
    siblings: &[usize],
    class: &str,
) -> HashSet<&'a String> {
    siblings
        .iter()
        .map(|index| &document.instances[*index])
        .filter(|sibling| sibling.class_name == class)
        .flat_map(|sibling| sibling.properties.keys())
        .collect()
}

type MatchValues = (Map<String, Value>, Map<String, Value>);

/// The properties and attributes that tell each of the instances `ids` from
/// its namesakes, however many those are.
pub(crate) fn editor_match_values<'a>(
    document: &'a SettingsBytecode,
    ids: &HashSet<&str>,
) -> HashMap<&'a str, MatchValues> {
    let siblings = editor_sibling_group_counts(document);
    let mut names = HashMap::new();
    let chosen = (document.instances.iter()).filter(|row| ids.contains(row.settings_id.as_str()));
    chosen
        .filter_map(|row| {
            let group = (row.parent_index?, row.name.as_str());
            let names = names
                .entry((group, row.class_name.as_str()))
                .or_insert_with(|| held_names(document, &siblings[&group], &row.class_name));
            Some((row.settings_id.as_str(), editor_match_records(row, names)))
        })
        .collect()
}

fn editor_match_records(
    instance: &SettingsBytecodeInstance,
    sibling_names: &HashSet<&String>,
) -> MatchValues {
    // A missing saved override still has a value. Include defaults for fields
    // used by these siblings so e.g. Front competes fairly with explicit faces.
    let mut defaults = Map::new();
    if let Ok(database) = rbx_reflection_database::get() {
        let names = (sibling_names.iter()).filter(|name| !instance.properties.contains_key(**name));
        for name in names {
            if let Some(value) = crate::settings::equivalence::reflection_default_settings_value(
                database,
                &instance.class_name,
                name,
            ) {
                defaults.insert((*name).clone(), value);
            }
        }
    }
    let mut candidates = Vec::new();
    for (attribute, records) in [
        (false, &instance.properties),
        (false, &defaults),
        (true, &instance.attributes),
    ] {
        for (name, value) in records {
            if !attribute
                && [
                    "source",
                    "classname",
                    "name",
                    "parent",
                    "tags",
                    "meshsize",
                    "uniqueid",
                    "historyid",
                ]
                .iter()
                .any(|candidate| name.eq_ignore_ascii_case(candidate))
            {
                continue;
            }
            if settings_value_contains_reference(value) {
                continue;
            }
            let normalized =
                normalize_editor_bridge_value(value, &[], &EditorReferenceIds::default());
            let Ok(value_bytes) = serde_json::to_vec(&normalized) else {
                continue;
            };
            let encoded_bytes = name.len().saturating_add(value_bytes.len());
            candidates.push((
                editor_match_field_priority(attribute, name),
                encoded_bytes,
                attribute,
                name.clone(),
                normalized,
            ));
        }
    }
    candidates.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.cmp(&right.1))
            .then_with(|| left.3.cmp(&right.3))
    });

    let mut properties = Map::new();
    let mut attributes = Map::new();
    let mut total_bytes = 0usize;
    for (_, encoded_bytes, attribute, name, value) in candidates {
        if properties.len() + attributes.len() >= MAX_EDITOR_MATCH_FIELDS
            || total_bytes.saturating_add(encoded_bytes) > MAX_EDITOR_MATCH_TOTAL_BYTES
        {
            continue;
        }
        total_bytes += encoded_bytes;
        if attribute {
            attributes.insert(name, value);
        } else {
            properties.insert(name, value);
        }
    }
    (properties, attributes)
}

pub(crate) fn editor_instance_descriptor_from_path(
    document: &SettingsBytecode,
    index: usize,
    path_segments: Vec<String>,
    path_ordinals: Vec<usize>,
    sibling_counts: &EditorSiblingGroupCounts<'_>,
) -> Option<EditorInstanceDescriptor> {
    let instance = document.instances.get(index)?;
    let siblings = instance
        .parent_index
        .and_then(|parent_index| sibling_counts.get(&(parent_index, instance.name.as_str())))
        .map(Vec::as_slice)
        .unwrap_or_default();
    let name_sibling_count = siblings.len();
    let ambiguous_siblings = name_sibling_count > 1;
    let (match_properties, match_attributes) =
        if ambiguous_siblings && name_sibling_count <= MAX_EDITOR_MATCH_CANDIDATES_TO_SCORE {
            let names = held_names(document, siblings, &instance.class_name);
            editor_match_records(instance, &names)
        } else {
            (Map::new(), Map::new())
        };
    let parent_settings_id = (instance.parent_index)
        .filter(|_| path_segments.len() > 2)
        .map(|parent| document.instances[parent].settings_id.clone());
    Some(EditorInstanceDescriptor {
        settings_id: instance.settings_id.clone(),
        parent_settings_id,
        path_segments,
        path_ordinals,
        previous_path_segments: Vec::new(),
        previous_path_ordinals: Vec::new(),
        class_name: instance.class_name.clone(),
        previous_class_name: None,
        previous_settings_id: None,
        ambiguous_siblings,
        anchor_only: false,
        recreate: false,
        match_properties,
        match_attributes,
        loaded: loaded_row(instance),
    })
}

/// The row Studio loads a new instance from when no plugin can set all it
/// holds. One with a saved field that no setter completes (`loaded_fields`) or
/// an attribute of Roblox's own comes whole, without its identity and what the
/// push sets by itself: references and the other attributes.
fn loaded_row(instance: &SettingsBytecodeInstance) -> Option<Box<SettingsBytecodeInstance>> {
    let class = instance.class_name.as_str();
    let set_by_roblox = |name: &str| {
        name.starts_with("RBX") && !crate::settings::equivalence::is_engine_managed_attribute(name)
    };
    let attributes = (instance.attributes.iter())
        .filter(|(name, _)| set_by_roblox(name))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect::<Map<_, _>>();
    let whole = !attributes.is_empty()
        || (crate::rbx::decode::loaded_fields(class).iter())
            .any(|name| instance.properties.contains_key(*name));
    let loaded = |name: &str, value: &Value| match whole {
        true => {
            !matches!(name, "UniqueId" | "HistoryId") && !settings_value_contains_reference(value)
        }
        false => {
            super::native_roots::is_property(class, name)
                || super::native_geometry::is_mesh_geometry_property(class, name)
        }
    };
    let properties = (instance.properties.iter())
        .filter(|(name, value)| loaded(name, value))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect::<Map<_, _>>();
    (whole || !properties.is_empty() && super::native_roots::is_creatable(class)).then(|| {
        Box::new(SettingsBytecodeInstance {
            settings_id: instance.settings_id.clone(),
            name: instance.name.clone(),
            class_name: instance.class_name.clone(),
            parent_index: None,
            properties,
            attributes,
        })
    })
}

pub(crate) fn editor_instance_descriptor_for_known_path(
    document: &SettingsBytecode,
    index: usize,
    path_segments: Vec<String>,
    path_ordinals: Vec<usize>,
) -> Option<EditorInstanceDescriptor> {
    let sibling_counts = editor_sibling_group_counts(document);
    editor_instance_descriptor_from_path(
        document,
        index,
        path_segments,
        path_ordinals,
        &sibling_counts,
    )
}

fn editor_instance_descriptor(
    document: &SettingsBytecode,
    paths_by_index: &[Option<EditorInstancePath>],
    service: &str,
    index: usize,
    sibling_counts: &EditorSiblingGroupCounts<'_>,
) -> Option<EditorInstanceDescriptor> {
    let path_info = paths_by_index.get(index)?.clone()?;
    if !path_info.is_descendant_of(service) {
        return None;
    }
    let instance = document.instances.get(index)?;
    let anchor_only = path_info.path_segments.len() == 2
        && crate::roblox::services::is_engine_managed_container(service, &instance.class_name)
        && path_info.path_segments[1] == instance.class_name;
    let mut descriptor = editor_instance_descriptor_from_path(
        document,
        index,
        path_info.path_segments,
        path_info.path_ordinals,
        sibling_counts,
    )?;
    descriptor.anchor_only = anchor_only;
    Some(descriptor)
}

pub(crate) fn push_editor_instance_change(
    changes: &mut EditorChangeSet,
    mode: &str,
    service: &str,
    allow_deletes: bool,
    mut instances: Vec<EditorInstanceDescriptor>,
) {
    if mode == "upsertInstances" {
        // Source-file discovery may already have emitted batches whose parents
        // are anchors. Merge the service's planned upserts so newly created
        // parents precede every dependent script, including across wire batches.
        let mut index = 0;
        while index < changes.instance_changes.len() {
            let change = &changes.instance_changes[index];
            if change.mode == mode && change.service == service {
                let mut change = changes.instance_changes.remove(index);
                instances.append(&mut change.instances);
            } else {
                index += 1;
            }
        }
    }
    instances.par_sort_by(|a, b| {
        a.path_segments
            .len()
            .cmp(&b.path_segments.len())
            .then_with(|| a.path_segments.cmp(&b.path_segments))
            .then_with(|| a.path_ordinals.cmp(&b.path_ordinals))
            .then_with(|| a.settings_id.cmp(&b.settings_id))
            .then_with(|| a.anchor_only.cmp(&b.anchor_only))
    });
    if mode == "upsertInstances" {
        instances.dedup_by(|right, left| {
            right.settings_id == left.settings_id
                && right.path_segments == left.path_segments
                && right.path_ordinals == left.path_ordinals
                && right.class_name == left.class_name
        });
    }

    if instances.is_empty() && !(mode == "reconcileService" && allow_deletes) {
        return;
    }

    changes.instance_changes.push(EditorInstanceChange {
        mode: mode.to_string(),
        service: service.to_string(),
        allow_deletes,
        instances,
        preserve_instances: Vec::new(),
    });
}

pub(crate) fn append_editor_instance_reconcile(
    changes: &mut EditorChangeSet,
    document: &SettingsBytecode,
    service: &str,
) {
    let paths_by_index = build_editor_instance_paths(document, service);
    let sibling_counts = editor_sibling_group_counts(document);
    let instances = document
        .instances
        .iter()
        .enumerate()
        .filter_map(|(index, instance)| {
            instance.parent_index?;
            editor_instance_descriptor(document, &paths_by_index, service, index, &sibling_counts)
        })
        .collect::<Vec<_>>();
    push_editor_instance_change(changes, "reconcileService", service, true, instances);
}

fn append_editor_target_instance_upserts_with_paths(
    changes: &mut EditorChangeSet,
    document: &SettingsBytecode,
    service: &str,
    filter: &EditorPropertyFilter,
    paths_by_index: &[Option<EditorInstancePath>],
) {
    let (target_indices, mut selected_indices) =
        editor_target_indices(document, service, filter, &[]);
    let sibling_counts = expand_ambiguous_editor_siblings(document, &mut selected_indices);
    append_editor_target_instance_upserts_for_indices(
        changes,
        document,
        service,
        paths_by_index,
        &sibling_counts,
        &target_indices,
        &selected_indices,
    );
}

pub(crate) fn editor_target_indices(
    document: &SettingsBytecode,
    service: &str,
    filter: &EditorPropertyFilter,
    untold: &[bool],
) -> (HashSet<usize>, HashSet<usize>) {
    let scoped = filter.service_settings_ids.get(service);
    let named = (filter
        .settings_ids
        .iter()
        .chain(scoped.into_iter().flatten()))
    .map(String::as_str)
    .collect::<AHashSet<_>>();
    let all = !filter.has_target_ids();
    let target_indices = (document.instances.par_iter().enumerate())
        .filter(|(index, instance)| {
            !untold.get(*index).is_some_and(|untold| *untold)
                && (all || named.contains(instance.settings_id.as_str()))
                && instance.class_name != "PackageLink"
        })
        .map(|(index, _)| index)
        .collect::<HashSet<_>>();
    let mut selected_indices = HashSet::new();
    for index in &target_indices {
        let mut current = Some(*index);
        while let Some(current_index) = current {
            let Some(current_instance) = document.instances.get(current_index) else {
                break;
            };
            if current_instance.parent_index.is_none() {
                break;
            }
            // A previously selected ancestor already contributed its full chain.
            if !selected_indices.insert(current_index) {
                break;
            }
            current = current_instance.parent_index;
        }
    }
    (target_indices, selected_indices)
}

pub(crate) fn expand_ambiguous_editor_siblings<'a>(
    document: &'a SettingsBytecode,
    selected_indices: &mut HashSet<usize>,
) -> EditorSiblingGroupCounts<'a> {
    let selected_groups = selected_indices
        .iter()
        .map(|index| {
            let instance = &document.instances[*index];
            (instance.parent_index, instance.name.as_str())
        })
        .collect::<AHashSet<_>>();
    let mut holds_selected = vec![false; document.instances.len() + 1];
    for (parent, _) in &selected_groups {
        holds_selected[parent.map_or(0, |parent| parent + 1)] = true;
    }
    let siblings = (document.instances.par_iter().enumerate())
        .filter(|(_, instance)| holds_selected[instance.parent_index.map_or(0, |at| at + 1)])
        .map(|(index, instance)| ((instance.parent_index, instance.name.as_str()), index))
        .filter(|(group, _)| selected_groups.contains(group))
        .collect::<Vec<_>>();
    let mut sibling_groups: HashMap<(Option<usize>, &str), Vec<usize>> = HashMap::new();
    for (group, index) in siblings {
        sibling_groups.entry(group).or_default().push(index);
    }
    for siblings in sibling_groups.values() {
        if siblings.len() > 1 {
            selected_indices.extend(siblings);
        }
    }
    sibling_groups
        .into_iter()
        .filter_map(|((parent_index, name), siblings)| {
            parent_index.map(|parent_index| ((parent_index, name), siblings))
        })
        .collect()
}

/// The rows by which Studio finds the instances `ids` of a store: theirs, those
/// of what holds them, and those of all their namesakes.
pub(crate) fn editor_rows_to_find(
    document: &SettingsBytecode,
    service: &str,
    ids: &HashSet<&str>,
) -> Vec<EditorInstanceDescriptor> {
    let mut filter = EditorPropertyFilter::default();
    filter.add_service_ids(service, ids.iter().map(ToString::to_string));
    let (targets, mut selected) = editor_target_indices(document, service, &filter, &[]);
    let counts = expand_ambiguous_editor_siblings(document, &mut selected);
    let mut paths = vec![None; document.instances.len()];
    let indices = selected.iter().copied().collect::<Vec<_>>();
    for (index, path) in build_editor_instance_paths_for_indices(document, service, &indices) {
        paths[index] = Some(path);
    }
    let mut changes = EditorChangeSet::default();
    append_editor_target_instance_upserts_for_indices(
        &mut changes,
        document,
        service,
        &paths,
        &counts,
        &targets,
        &selected,
    );
    let change = changes.instance_changes.pop();
    change.map(|change| change.instances).unwrap_or_default()
}

fn append_editor_target_instance_upserts_for_indices(
    changes: &mut EditorChangeSet,
    document: &SettingsBytecode,
    service: &str,
    paths_by_index: &[Option<EditorInstancePath>],
    sibling_counts: &EditorSiblingGroupCounts<'_>,
    target_indices: &HashSet<usize>,
    selected_indices: &HashSet<usize>,
) {
    let instances = selected_indices
        .par_iter()
        .copied()
        .filter_map(|index| {
            let mut descriptor = editor_instance_descriptor(
                document,
                paths_by_index,
                service,
                index,
                sibling_counts,
            )?;
            descriptor.anchor_only |= !target_indices.contains(&index);
            Some(descriptor)
        })
        .collect::<Vec<_>>();
    push_editor_instance_change(changes, "upsertInstances", service, false, instances);
}

fn append_editor_target_inline_source_changes_with_paths(
    changes: &mut EditorChangeSet,
    document: &SettingsBytecode,
    service: &str,
    filter: &EditorPropertyFilter,
    paths_by_index: &[Option<EditorInstancePath>],
) {
    // A script whose file is already in the push is sent once, from the file.
    let from_files = changes
        .source_changes
        .iter()
        .filter(|change| change.service == service)
        .filter_map(|change| change.settings_id.clone())
        .collect::<HashSet<_>>();
    for (instance, path_info) in document.instances.iter().zip(paths_by_index) {
        let Some(path_info) = path_info else {
            continue;
        };
        if !filter.includes_instance_in(service, &instance.settings_id)
            || !is_lua_source_class(&instance.class_name)
            || from_files.contains(&instance.settings_id)
        {
            continue;
        }
        let Some(source) = instance.properties.get("Source").and_then(Value::as_str) else {
            continue;
        };
        if source == EXTERNAL_SOURCE_MARKER || !path_info.is_descendant_of(service) {
            continue;
        }
        let path_info = path_info.clone();
        changes.source_changes.push(EditorSourceChange {
            service: service.to_string(),
            settings_id: Some(instance.settings_id.clone()),
            path_segments: path_info.path_segments,
            path_ordinals: path_info.path_ordinals,
            class_name: instance.class_name.clone(),
            source: Some(source.to_string()),
            deleted: false,
        });
    }
}

struct EditorPropertyPaths<'a> {
    paths_by_index: &'a [Option<EditorInstancePath>],
    settings_ids_by_index: &'a EditorReferenceIds<'a>,
    scope: EditorPropertyScope<'a>,
    created: Option<CreatedRows<'a>>,
}

/// New instances of a service, and whether they alone get rows for their
/// values or all others.
#[derive(Clone, Copy)]
pub(crate) struct CreatedRows<'a> {
    pub(crate) ids: &'a HashSet<String>,
    pub(crate) alone: bool,
}

/// Whether the values of `instance` are asked for.
fn asks_values_of(created: Option<CreatedRows<'_>>, instance: &SettingsBytecodeInstance) -> bool {
    created.is_none_or(|created| created.ids.contains(&instance.settings_id) == created.alone)
}

#[derive(Clone, Copy)]
pub(crate) enum EditorPropertyScope<'a> {
    All,
    RetainedContainers,
    Imported(Option<&'a EditorBinaryImport>),
}

/// The deprecated fields a part still saves and takes, such as its speed and
/// the parameters of its surfaces.
fn is_legacy_part_field(name: &str, database: &ReflectionDatabase<'_>) -> bool {
    (database.classes["BasePart"].properties.get(name)).is_some_and(|field| {
        field
            .tags
            .contains(&rbx_reflection::PropertyTag::Deprecated)
    })
}

fn append_editor_property_changes_with_paths(
    changes: &mut EditorChangeSet,
    document: &SettingsBytecode,
    service: &str,
    filter: &EditorPropertyFilter,
    database: &ReflectionDatabase<'_>,
    paths: EditorPropertyPaths<'_>,
) {
    let change = |(index, instance): (usize, &SettingsBytecodeInstance)| {
        let path_info = paths.paths_by_index.get(index)?.as_ref()?;
        if instance.class_name == "PackageLink"
            || !filter.includes_instance_in(service, &instance.settings_id)
            || !asks_values_of(paths.created, instance)
        {
            return None;
        }
        let path_segments = &path_info.path_segments;
        if is_reconciliation_protected_workspace_camera(document, index) {
            return None;
        }
        let retained_container = !matches!(paths.scope, EditorPropertyScope::All)
            && (path_segments.as_slice() == [service]
                || path_segments.len() == 2
                    && crate::roblox::services::is_engine_managed_container(
                        service,
                        &instance.class_name,
                    ));
        let import = match paths.scope {
            EditorPropertyScope::All => None,
            EditorPropertyScope::RetainedContainers if !retained_container => return None,
            EditorPropertyScope::RetainedContainers => None,
            EditorPropertyScope::Imported(_) if retained_container => return None,
            EditorPropertyScope::Imported(import) => import.filter(|import| {
                import.imports_path(service, path_segments, &path_info.path_ordinals)
            }),
        };
        let retained_payload = import.is_some_and(|import| {
            import.retains_path(service, path_segments, &path_info.path_ordinals)
        });
        let class_names = import.and_then(|import| {
            import
                .post_apply_properties_by_class
                .get(&instance.class_name)
        });
        let path_names = import.and_then(|import| {
            import.post_apply_properties_by_path.get(
                &crate::bytecode::edit::instance_path_parts_key(
                    path_segments,
                    &path_info.path_ordinals,
                ),
            )
        });

        let mut properties = Map::new();
        for (name, value) in &instance.properties {
            let logical_name =
                rbx_logical_property_name(database, &instance.class_name, name).unwrap_or(name);
            if name.eq_ignore_ascii_case("Source") {
                continue;
            }
            if !filter.includes_property(logical_name) {
                continue;
            }
            let post_apply_class = class_names.is_some_and(|names| names.contains(logical_name));
            let post_apply_pivot = (instance.class_name.as_str(), logical_name)
                == crate::editor::types::IMPORT_MODEL_PIVOT
                && post_apply_class;
            if import.is_some()
                && !post_apply_pivot
                && (retained_payload
                    || !(post_apply_class
                        || path_names.is_some_and(|names| names.contains(logical_name))))
            {
                continue;
            }
            if is_externally_managed_editor_property(
                service,
                &instance.class_name,
                path_segments,
                logical_name,
            ) || is_engine_managed_editor_property(&instance.class_name, logical_name, database)
                && !is_legacy_part_field(logical_name, database)
                && !super::native_roots::is_weld_state(
                    service,
                    &instance.class_name,
                    logical_name,
                    value,
                )
            {
                continue;
            }
            properties.insert(
                logical_name.to_string(),
                normalize_editor_bridge_value(
                    value,
                    paths.paths_by_index,
                    paths.settings_ids_by_index,
                ),
            );
        }

        // The store has no CollisionFidelity member (Roblox keeps it inside the
        // cooked hull), yet the plugin cooks a recreated part at the fidelity it
        // reads from the new instance. Hand it the saved one.
        if filter.property_names.is_empty()
            && import.is_none()
            && !instance.properties.contains_key("CollisionFidelity")
            && !properties.contains_key("CollisionFidelity")
            && crate::rbx::decode::rbx_reflection_class_is_a(
                database,
                &instance.class_name,
                "TriangleMeshPart",
            )
            && let Some(hull) = instance
                .properties
                .get(crate::rbx::encode::COLLISION_HULL_PROPERTY)
            && let Some(fidelity) = crate::rbx::encode::collision_fidelity_from_hull(hull)
        {
            properties.insert("CollisionFidelity".to_string(), fidelity);
        }

        // A store of a place that Rojo built can hold the hour as ClockTime
        // alone, which Studio takes as TimeOfDay.
        if instance.class_name == "Lighting"
            && import.is_none()
            && filter.includes_property("TimeOfDay")
            && !properties.contains_key("TimeOfDay")
            && let Some(hours) = instance.properties.get("ClockTime")
            && let Ok(time) = crate::bytecode::edit::time_of_day_from_hours(hours)
        {
            properties.insert("TimeOfDay".to_string(), time);
        }

        let attributes_complete = filter.property_names.is_empty() && import.is_none();
        let attributes = if attributes_complete {
            normalized_editor_attributes(
                instance,
                paths.paths_by_index,
                paths.settings_ids_by_index,
            )
        } else {
            Map::new()
        };

        // A targeted push names its instances, so an empty complete map is
        // still worth sending: it removes attributes Studio still holds.
        let targeted = filter.has_target_ids();
        (!properties.is_empty() || !attributes.is_empty() || (attributes_complete && targeted))
            .then(|| EditorPropertyChange {
                service: service.to_string(),
                settings_id: Some(instance.settings_id.clone()),
                path_segments: path_info.path_segments.clone(),
                path_ordinals: path_info.path_ordinals.clone(),
                class_name: instance.class_name.clone(),
                properties,
                reset_properties: Vec::new(),
                attributes,
                deleted_attributes: Vec::new(),
                attributes_complete,
                ..Default::default()
            })
    };
    let made = (document.instances.par_iter().enumerate()).filter_map(change);
    changes.property_changes.par_extend(made);
}

pub(crate) struct EditorTargetChangeOptions<'a, 'db> {
    pub(crate) upsert_instances: bool,
    pub(crate) properties: bool,
    pub(crate) property_scope: EditorPropertyScope<'a>,
    pub(crate) database: &'db ReflectionDatabase<'db>,
    /// The project's other stores, for the paths of references into them.
    pub(crate) outside_references: Option<&'a OutsideReferencePaths<'a>>,
    pub(crate) created: Option<CreatedRows<'a>>,
    /// Which instances get no upsert, by their index.
    pub(crate) untold: &'a [bool],
}

/// The instances below the topmost ones that `is_new` by their ids, where all
/// that stands below such a one is new.
pub(crate) fn below_new_roots(
    document: &SettingsBytecode,
    is_new: impl Fn(&str) -> bool + Sync,
) -> Vec<bool> {
    let rows = &document.instances;
    let is_new = (rows.par_iter())
        .map(|row| is_new(&row.settings_id))
        .collect::<Vec<_>>();
    let children = crate::settings::tree::settings_children_by_parent(document);
    let mut below = vec![false; rows.len()];
    let mut tree = Vec::new();
    for (root, row) in rows.iter().enumerate() {
        if !is_new[root] || row.parent_index.is_none_or(|above| is_new[above]) {
            continue;
        }
        tree.clear();
        crate::bytecode::edit::collect_settings_subtree_preorder(&children, root, &mut tree);
        if (tree.iter()).all(|&row| is_new[row] || rows[row].class_name == "PackageLink") {
            for &row in &tree[1..] {
                below[row] = true;
            }
        }
    }
    below
}

/// Whether each instance stands in one of the new roots `import` brings.
pub(crate) fn brought_by_import(
    document: &SettingsBytecode,
    service: &str,
    import: &EditorBinaryImport,
) -> Vec<bool> {
    let roots = (import.groups.iter())
        .filter(|group| group.additive && group.service == service)
        .flat_map(|group| &group.root_settings_ids)
        .collect::<HashSet<_>>();
    let children = crate::settings::tree::settings_children_by_parent(document);
    let mut brought = vec![false; document.instances.len()];
    let mut below = Vec::new();
    for (index, instance) in document.instances.iter().enumerate() {
        if roots.contains(&instance.settings_id) {
            crate::bytecode::edit::collect_settings_subtree_preorder(&children, index, &mut below);
        }
    }
    for index in below {
        brought[index] = true;
    }
    brought
}

// A native import needs paths only for retained fields, inline sources, new
// instances it does not bring and serializer exceptions. Decide that before
// allocating every descendant's path. Other additive/partial imports keep the
// full-path route: their ordinary fields still depend on exact root membership.
// Final emission below remains authoritative.
fn native_target_path_indices(
    document: &SettingsBytecode,
    service: &str,
    filter: &EditorPropertyFilter,
    options: &EditorTargetChangeOptions<'_, '_>,
    ids: &EditorReferenceIds<'_>,
) -> Option<HashSet<usize>> {
    let retained = matches!(
        options.property_scope,
        EditorPropertyScope::RetainedContainers
    );
    if options.upsert_instances && !retained {
        return None;
    }
    let import = match options.property_scope {
        EditorPropertyScope::RetainedContainers => None,
        EditorPropertyScope::Imported(Some(import))
            if import.imports_service(service) || options.created.is_some() =>
        {
            Some(import)
        }
        _ => return None,
    };
    let brought = import
        .filter(|import| !import.imports_service(service))
        .map(|import| brought_by_import(document, service, import));
    let mut indices = HashSet::new();
    let Some(root) = editor_service_root_index(document, service) else {
        return Some(indices);
    };
    // Path-specific exceptions cannot be resolved yet. Their union is a safe
    // candidate superset; emission checks the exact path AND sibling ordinals.
    let path_names = import
        .into_iter()
        .flat_map(|import| import.post_apply_properties_by_path.values())
        .flatten()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    let mut property_candidates: HashMap<&str, HashMap<&str, bool>> = HashMap::new();
    for (index, instance) in document.instances.iter().enumerate() {
        if !filter.includes_instance_in(service, &instance.settings_id) {
            continue;
        }
        if brought.as_ref().is_some_and(|brought| !brought[index]) {
            indices.insert(index);
            for value in instance
                .properties
                .values()
                .chain(instance.attributes.values())
            {
                collect_editor_reference_indices(value, ids, &mut indices);
            }
            continue;
        }
        if options.upsert_instances
            && is_lua_source_class(&instance.class_name)
            && instance
                .properties
                .get("Source")
                .and_then(Value::as_str)
                .is_some_and(|source| source != EXTERNAL_SOURCE_MARKER)
        {
            indices.insert(index);
        }
        if !asks_values_of(options.created, instance) {
            continue;
        }
        let retained_container = index == root && instance.name == service
            || instance.parent_index == Some(root)
                && crate::roblox::services::is_engine_managed_container(
                    service,
                    &instance.class_name,
                );
        if !options.properties
            || instance.class_name == "PackageLink"
            || retained != retained_container
        {
            continue;
        }
        let class_names = import.and_then(|import| {
            import
                .post_apply_properties_by_class
                .get(&instance.class_name)
        });
        if !retained && path_names.is_empty() && class_names.is_none_or(HashSet::is_empty) {
            continue;
        }
        // Resolve each raw/serialized/alias name once per class, rather than
        // repeating reflection lookup for every value in the service.
        let candidates = property_candidates.entry(&instance.class_name).or_default();
        for (name, value) in &instance.properties {
            let selected = *candidates.entry(name).or_insert_with(|| {
                let logical =
                    rbx_logical_property_name(options.database, &instance.class_name, name)
                        .unwrap_or(name);
                !name.eq_ignore_ascii_case("Source")
                    && filter.includes_property(logical)
                    && (retained
                        || class_names.is_some_and(|names| names.contains(logical))
                        || path_names.contains(logical))
            });
            if selected {
                indices.insert(index);
                collect_editor_reference_indices(value, ids, &mut indices);
            }
        }
        if retained && filter.property_names.is_empty() && !instance.attributes.is_empty() {
            indices.insert(index);
            for value in instance.attributes.values() {
                collect_editor_reference_indices(value, ids, &mut indices);
            }
        }
    }
    Some(indices)
}

pub(crate) fn append_editor_target_changes(
    changes: &mut EditorChangeSet,
    document: &SettingsBytecode,
    service: &str,
    filter: &EditorPropertyFilter,
    options: EditorTargetChangeOptions<'_, '_>,
) {
    let settings_ids_by_index = editor_settings_ids(document, service, options.outside_references);
    let native_indices =
        native_target_path_indices(document, service, filter, &options, &settings_ids_by_index);
    if filter.has_target_ids() && native_indices.is_none() {
        let (target_indices, mut selected_indices) =
            editor_target_indices(document, service, filter, options.untold);
        let upsert_descriptors = options.upsert_instances
            && !matches!(
                options.property_scope,
                EditorPropertyScope::RetainedContainers
            );
        let sibling_counts = if upsert_descriptors {
            expand_ambiguous_editor_siblings(document, &mut selected_indices)
        } else {
            EditorSiblingGroupCounts::new()
        };
        let mut path_indices = selected_indices.clone();
        if options.properties {
            // Upsert selection excludes the service root (it cannot be created),
            // but targeted root properties/attributes still need its live path.
            path_indices.extend(target_indices.iter().copied());
            for index in &target_indices {
                let instance = &document.instances[*index];
                if !asks_values_of(options.created, instance) {
                    continue;
                }
                for value in instance
                    .properties
                    .values()
                    .chain(instance.attributes.values())
                {
                    collect_editor_reference_indices(
                        value,
                        &settings_ids_by_index,
                        &mut path_indices,
                    );
                }
            }
        }
        let path_indices = path_indices.into_iter().collect::<Vec<_>>();
        let mut paths_by_index = vec![None; document.instances.len()];
        for (index, path) in
            build_editor_instance_paths_for_indices(document, service, &path_indices)
        {
            paths_by_index[index] = Some(path);
        }
        if options.upsert_instances {
            if upsert_descriptors {
                append_editor_target_instance_upserts_for_indices(
                    changes,
                    document,
                    service,
                    &paths_by_index,
                    &sibling_counts,
                    &target_indices,
                    &selected_indices,
                );
            }
            append_editor_target_inline_source_changes_with_paths(
                changes,
                document,
                service,
                filter,
                &paths_by_index,
            );
        }
        if options.properties {
            append_editor_property_changes_with_paths(
                changes,
                document,
                service,
                filter,
                options.database,
                EditorPropertyPaths {
                    paths_by_index: &paths_by_index,
                    settings_ids_by_index: &settings_ids_by_index,
                    scope: options.property_scope,
                    created: options.created,
                },
            );
        }
        return;
    }

    let paths_by_index = if let Some(indices) = native_indices {
        let mut paths = vec![None; document.instances.len()];
        for (index, path) in build_editor_instance_paths_for_indices(
            document,
            service,
            &indices.into_iter().collect::<Vec<_>>(),
        ) {
            paths[index] = Some(path);
        }
        paths
    } else {
        build_editor_instance_paths(document, service)
    };
    if options.upsert_instances {
        if !matches!(
            options.property_scope,
            EditorPropertyScope::RetainedContainers
        ) {
            append_editor_target_instance_upserts_with_paths(
                changes,
                document,
                service,
                filter,
                &paths_by_index,
            );
        }
        append_editor_target_inline_source_changes_with_paths(
            changes,
            document,
            service,
            filter,
            &paths_by_index,
        );
    }
    if options.properties {
        append_editor_property_changes_with_paths(
            changes,
            document,
            service,
            filter,
            options.database,
            EditorPropertyPaths {
                paths_by_index: &paths_by_index,
                settings_ids_by_index: &settings_ids_by_index,
                scope: options.property_scope,
                created: options.created,
            },
        );
    }
}

fn editor_settings_ids<'a>(
    document: &'a SettingsBytecode,
    service: &'a str,
    outside: Option<&'a OutsideReferencePaths<'a>>,
) -> EditorReferenceIds<'a> {
    EditorReferenceIds::new(
        document
            .instances
            .iter()
            .map(|instance| instance.settings_id.as_str()),
    )
    .in_service(service)
    .with_outside(outside)
}

fn normalized_editor_attributes(
    instance: &SettingsBytecodeInstance,
    paths_by_index: &[Option<EditorInstancePath>],
    settings_ids_by_index: &EditorReferenceIds<'_>,
) -> Map<String, Value> {
    instance
        .attributes
        .iter()
        .map(|(name, value)| {
            let canonical = crate::settings::bytecode::canonical_attribute_value(value);
            (
                name.clone(),
                normalize_editor_bridge_value(
                    canonical.as_ref().unwrap_or(value),
                    paths_by_index,
                    settings_ids_by_index,
                ),
            )
        })
        .collect()
}

#[cfg(test)]
pub(crate) fn append_editor_property_changes(
    changes: &mut EditorChangeSet,
    document: &SettingsBytecode,
    service: &str,
    filter: &EditorPropertyFilter,
    database: &ReflectionDatabase<'_>,
) {
    let paths_by_index = build_editor_instance_paths(document, service);
    let settings_ids_by_index = editor_settings_ids(document, service, None);
    append_editor_property_changes_with_paths(
        changes,
        document,
        service,
        filter,
        database,
        EditorPropertyPaths {
            paths_by_index: &paths_by_index,
            settings_ids_by_index: &settings_ids_by_index,
            scope: EditorPropertyScope::All,
            created: None,
        },
    );
}

#[cfg(test)]
#[test]
fn only_a_few_namesakes_are_told_apart_by_their_values() {
    use crate::tests::support::{settings_document, settings_instance};
    for (namesakes, is_told) in [
        (1, false),
        (2, true),
        (MAX_EDITOR_MATCH_CANDIDATES_TO_SCORE, true),
        (MAX_EDITOR_MATCH_CANDIDATES_TO_SCORE + 1, false),
    ] {
        let mut rows = vec![settings_instance("root", "Workspace", "Workspace", None)];
        for index in 0..namesakes {
            let mut lamp = settings_instance(format!("lamp{index}"), "Lamp", "Part", Some(0));
            let transparency = serde_json::json!(index as f64 / 64.0);
            (lamp.properties).insert("Transparency".into(), transparency);
            rows.push(lamp);
        }
        let document = settings_document(rows);
        let siblings = HashMap::from([((0, "Lamp"), (1..=namesakes).collect())]);
        let path = ["Workspace", "Lamp"].map(String::from).to_vec();
        let lamp = editor_instance_descriptor_from_path(&document, 1, path, vec![1, 1], &siblings);
        let lamp = lamp.unwrap();
        assert_eq!(lamp.ambiguous_siblings, namesakes > 1);
        assert_eq!(!lamp.match_properties.is_empty(), is_told, "{namesakes}");
    }
}

#[cfg(test)]
mod native_property_tests {
    use super::*;
    use crate::bytecode::edit::instance_path_parts_key;
    use crate::editor::types::{EditorBinaryImportGroup, EditorBinaryRetainedRoot};
    use serde_json::json;

    // The production full-path algorithm before target-first selection. Keep the
    // emitter unchanged on both sides so this detects lost paths/reference closure
    // as well as changed source, property and ambiguity output.
    fn full_path_collection(
        document: &SettingsBytecode,
        service: &str,
        filter: &EditorPropertyFilter,
        options: &EditorTargetChangeOptions<'_, '_>,
    ) -> EditorChangeSet {
        let mut changes = EditorChangeSet::default();
        let paths = build_editor_instance_paths(document, service);
        if options.upsert_instances {
            if !matches!(
                options.property_scope,
                EditorPropertyScope::RetainedContainers
            ) {
                append_editor_target_instance_upserts_with_paths(
                    &mut changes,
                    document,
                    service,
                    filter,
                    &paths,
                );
            }
            append_editor_target_inline_source_changes_with_paths(
                &mut changes,
                document,
                service,
                filter,
                &paths,
            );
        }
        if options.properties {
            append_editor_property_changes_with_paths(
                &mut changes,
                document,
                service,
                filter,
                options.database,
                EditorPropertyPaths {
                    paths_by_index: &paths,
                    settings_ids_by_index: &editor_settings_ids(document, service, None),
                    scope: options.property_scope,
                    created: options.created,
                },
            );
        }
        changes
    }

    fn wire_changes(changes: &EditorChangeSet) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "instances": &changes.instance_changes,
            "sources": &changes.source_changes,
            "properties": &changes.property_changes,
        }))
        .unwrap()
    }

    fn target_first_fixture(extra_folders: usize) -> SettingsBytecode {
        let mut document = SettingsBytecode {
            version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
            instances: Vec::new(),
        };
        for (name, class, parent, properties) in [
            (
                "Workspace",
                "Workspace",
                None,
                json!({"Gravity":150, "CurrentCamera":{"_type":"Ref","instanceIndex":10}}),
            ),
            (
                "Terrain",
                "Terrain",
                Some(0),
                json!({"WaterTransparency":0.4}),
            ),
            ("Same", "Folder", Some(0), json!({})),
            ("Same", "Folder", Some(0), json!({})),
            // No MeshPart exception is requested: its path is needed ONLY as a
            // reference target, including the second same-named parent ordinal.
            ("Target", "MeshPart", Some(3), json!({"Transparency":0.5})),
            (
                "Reference",
                "ObjectValue",
                Some(2),
                json!({"Value":{"Ref":{"settingsId":"id-4"}}}),
            ),
            (
                "Car",
                "Model",
                Some(0),
                json!({"WorldPivot":{"_type":"CFrame","components":[1,2,3,1,0,0,0,1,0,0,0,1]},
                    "PrimaryPart":{"_type":"Ref","instanceIndex":5}}),
            ),
            (
                "Inline",
                "ModuleScript",
                Some(2),
                json!({"Source":"return 42"}),
            ),
            (
                "External",
                "ModuleScript",
                Some(3),
                json!({"Source":EXTERNAL_SOURCE_MARKER}),
            ),
            ("Active", "Camera", Some(0), json!({"FieldOfView":75})),
            ("Gui", "Frame", Some(0), json!({"Sink":true})),
            (
                "Joint",
                "WeldConstraint",
                Some(2),
                json!({"Part0":{"_type":"Ref","settingsId":"id-4","instanceIndex":1},
                    "Part1":{"_type":"Ref","instanceIndex":0}}),
            ),
            ("Retained", "Folder", Some(0), json!({})),
            ("Part", "Part", Some(12), json!({"Transparency":0.7})),
            (
                "Model",
                "Model",
                Some(12),
                json!({"WorldPivot":{"_type":"CFrame","components":[4,5,6,1,0,0,0,1,0,0,0,1]}}),
            ),
            (
                "PackageLink",
                "PackageLink",
                Some(12),
                json!({"PackageId":"rbxassetid://1"}),
            ),
            ("Data", "StringValue", Some(2), json!({"Value":"keep\0雪"})),
            ("Part", "Part", Some(0), json!({"transparency":0.25})),
        ] {
            let mut instance = SettingsBytecodeInstance::new(
                format!("id-{}", document.instances.len()),
                name.into(),
                class.into(),
                parent,
            );
            instance.properties = properties.as_object().unwrap().clone();
            instance.attributes.insert("Kept".into(), json!(true));
            document.instances.push(instance);
        }
        document.instances[1].attributes.insert(
            "Nested".into(),
            json!([
                {"Ref":{"settingsId":"id-4"}},
                {"child":{"_type":"Ref","instanceIndex":10}},
                {"_type":"Ref","instanceIndex":0},
                {"_type":"Ref","instanceIndex":999999},
                {"_type":"Ref","pathSegments":["ReplicatedStorage","Outside"],"pathOrdinals":[1,2]}
            ]),
        );
        for index in 0..extra_folders {
            let mut instance = SettingsBytecodeInstance::new(
                format!("unused-{index}"),
                format!("Folder-{index}"),
                "Folder".into(),
                Some(2),
            );
            instance
                .attributes
                .insert("SavedByNative".into(), json!(true));
            document.instances.push(instance);
        }
        document
    }

    fn target_first_import(additive: bool) -> EditorBinaryImport {
        let logical_sink =
            rbx_logical_property_name(rbx_reflection_database::get().unwrap(), "Frame", "Sink")
                .unwrap_or("Sink");
        EditorBinaryImport {
            kept_rows: HashMap::new(),
            bytes: Vec::new(),
            native_replacement: None,
            pending_encode: None,
            fallback_reason: None,
            instance_count: 18,
            external_references_post_applied: true,
            viewport_references_post_applied: true,
            extremes: Vec::new(),
            imported: std::sync::OnceLock::new(),
            groups: vec![EditorBinaryImportGroup {
                service: "Workspace".into(),
                additive,
                target_path: vec!["Workspace".into()],
                target_ordinals: Vec::new(),
                target_settings_id: None,
                count: 1,
                payload_root_name: "payload".into(),
                expected_structure: None,
                root_paths: vec![crate::editor::types::EditorBinaryRootPath {
                    path_segments: vec!["Workspace".into(), "Same".into()],
                    path_ordinals: vec![1, 2],
                }],
                root_settings_ids: vec!["id-3".into()],
                instance_identities: None,
                viewport_camera: None,
                retained_roots: vec![EditorBinaryRetainedRoot {
                    path_segments: vec!["Workspace".into(), "Retained".into()],
                    path_ordinals: vec![1, 1],
                    class_name: "Folder".into(),
                    payload_index: 1,
                    instance_count: 4,
                    payload_omitted: true,
                }],
                package_roots: Vec::new(),
                mutation_package_roots: Vec::new(),
                change_generation: Some(0),
            }],
            post_apply_properties_by_class: HashMap::from([
                ("Part".into(), HashSet::from(["Transparency".into()])),
                ("ObjectValue".into(), HashSet::from(["Value".into()])),
                (
                    "WeldConstraint".into(),
                    HashSet::from(["Part0".into(), "Part1".into()]),
                ),
            ]),
            post_apply_properties_by_path: HashMap::from([(
                instance_path_parts_key(&["Workspace".into(), "Gui".into()], &[1, 1]),
                HashSet::from([logical_sink.into()]),
            )]),
        }
    }

    #[test]
    fn target_first_native_collection_matches_full_path_output() {
        let document = target_first_fixture(64);
        let import = target_first_import(false);
        let additive = target_first_import(true);
        // One root the import brings with what is in it, one it does not.
        let ids = ["id-3", "id-4", "id-8", "id-17"].map(String::from).into();
        let created = [false, true].map(|alone| CreatedRows { ids: &ids, alone });
        for scope in [
            EditorPropertyScope::All,
            EditorPropertyScope::RetainedContainers,
            EditorPropertyScope::Imported(None),
            EditorPropertyScope::Imported(Some(&import)),
            EditorPropertyScope::Imported(Some(&additive)),
        ] {
            for filter in [
                EditorPropertyFilter::default(),
                EditorPropertyFilter {
                    property_names: HashSet::from(["transparency".into(), "value".into()]),
                    ..Default::default()
                },
                EditorPropertyFilter {
                    settings_ids: HashSet::from([
                        "id-0".into(),
                        "id-1".into(),
                        "id-3".into(),
                        "id-5".into(),
                        "id-7".into(),
                        "id-11".into(),
                    ]),
                    ..Default::default()
                },
            ] {
                for upsert_instances in [false, true] {
                    for (properties, created) in [
                        (false, None),
                        (true, None),
                        (true, Some(created[0])),
                        (true, Some(created[1])),
                    ] {
                        let options = EditorTargetChangeOptions {
                            upsert_instances,
                            properties,
                            property_scope: scope,
                            database: rbx_reflection_database::get().unwrap(),
                            outside_references: None,
                            created,
                            untold: &[],
                        };
                        let expected =
                            full_path_collection(&document, "Workspace", &filter, &options);
                        let mut actual = EditorChangeSet::default();
                        append_editor_target_changes(
                            &mut actual,
                            &document,
                            "Workspace",
                            &filter,
                            options,
                        );
                        assert_eq!(wire_changes(&actual), wire_changes(&expected));
                    }
                }
            }
        }
    }

    /// A push of some instances sends the text that a store holds of these
    /// alone, and that of scripts only.
    #[test]
    fn a_push_of_some_instances_sends_no_text_of_another() {
        let mut document = target_first_fixture(0);
        let text = ("Source".to_string(), json!("no script"));
        document.instances[3].properties.extend([text]);
        for (id, texts) in [("id-3", 0), ("id-5", 0), ("id-7", 1)] {
            let filter = EditorPropertyFilter {
                settings_ids: HashSet::from([id.into()]),
                ..Default::default()
            };
            let options = EditorTargetChangeOptions {
                upsert_instances: true,
                properties: true,
                property_scope: EditorPropertyScope::All,
                database: rbx_reflection_database::get().unwrap(),
                outside_references: None,
                created: None,
                untold: &[],
            };
            let paths = build_editor_instance_paths(&document, "Workspace");
            let mut named = EditorChangeSet::default();
            append_editor_target_inline_source_changes_with_paths(
                &mut named,
                &document,
                "Workspace",
                &filter,
                &paths,
            );
            let mut pushed = EditorChangeSet::default();
            append_editor_target_changes(&mut pushed, &document, "Workspace", &filter, options);
            for changes in [named, pushed] {
                assert_eq!(changes.source_changes.len(), texts, "{id}");
            }
        }
    }

    /// Studio can list same-named siblings in another order than the store, so
    /// a push looks for each by its values: where it stands first of all.
    #[test]
    fn a_push_tells_same_named_siblings_apart_by_where_they_stand() {
        let turned = json!({ "_type": "CFrame", "components": [
            -432.8838195800781, 315.58221435546875, 1534.07373046875,
            -0.9594420194625854, 0.23679086565971375, 0.15296611189842224,
            0.24954324960708618, 0.9658222198486328, 0.07011086493730545,
            -0.1311403512954712, 0.10544037073850632, -0.9857407808303833,
        ] });
        for (class, place) in [("Model", "WorldPivot"), ("MeshPart", "CFrame")] {
            let mut document = target_first_fixture(1);
            let template = document.instances[1].clone();
            for at in [1, 2] {
                let mut twin = template.clone();
                twin.name = "Twin".into();
                twin.class_name = class.into();
                twin.settings_id = format!("twin-{at}");
                twin.properties = Map::from_iter([(place.to_string(), turned.clone())]);
                document.instances.push(twin);
            }
            let twin = editor_instance_descriptor_for_known_path(
                &document,
                document.instances.len() - 1,
                vec!["Workspace".into(), "Twin".into()],
                vec![1, 2],
            )
            .unwrap();
            assert!(twin.match_properties.contains_key(place), "{class}");
        }
    }

    /// The keys of a curve, the emotes of a description and the values of a
    /// style rule go to an instance that Studio has already.
    #[test]
    fn a_script_whose_text_is_in_the_store_is_sent_with_it() {
        let instance = |name: &str, class: &str, parent| {
            SettingsBytecodeInstance::new(name.into(), name.into(), class.into(), parent)
        };
        let script = |name: &str, source: &str| {
            let mut script = instance(name, "ModuleScript", Some(0));
            script.properties.insert("Source".into(), json!(source));
            script
        };
        let document = SettingsBytecode {
            version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
            instances: vec![
                instance("ServerStorage", "ServerStorage", None),
                script("Kit", "return 1"),
                script("InAFile", EXTERNAL_SOURCE_MARKER),
                script("Sent", "return 2"),
            ],
        };
        let all = EditorPropertyFilter::default();
        let named = EditorPropertyFilter {
            settings_ids: HashSet::from(["Kit", "InAFile", "Sent"].map(String::from)),
            ..Default::default()
        };
        for filter in [all, named] {
            let mut changes = EditorChangeSet::default();
            changes.source_changes.push(EditorSourceChange {
                service: "ServerStorage".into(),
                settings_id: Some("Sent".into()),
                path_segments: vec!["ServerStorage".into(), "Sent".into()],
                path_ordinals: vec![1, 1],
                class_name: "ModuleScript".into(),
                source: Some("return 3".into()),
                deleted: false,
            });
            append_editor_target_changes(
                &mut changes,
                &document,
                "ServerStorage",
                &filter,
                EditorTargetChangeOptions {
                    upsert_instances: true,
                    properties: true,
                    property_scope: EditorPropertyScope::All,
                    database: rbx_reflection_database::get().unwrap(),
                    outside_references: None,
                    created: None,
                    untold: &[],
                },
            );
            let sent = (changes.source_changes.iter())
                .map(|sent| (sent.path_segments[1].as_str(), sent.source.as_deref()))
                .collect::<Vec<_>>();
            assert_eq!(
                sent,
                [("Sent", Some("return 3")), ("Kit", Some("return 1"))]
            );
        }
    }

    #[test]
    fn a_row_has_the_values_that_only_functions_set() {
        let held = [
            (
                "FloatCurve",
                "ValuesAndTimes",
                json!({"_type": "BinaryString", "base64": "AgAA"}),
            ),
            ("HumanoidDescription", "EmotesDataInternal", json!("Wave")),
            ("StyleRule", "Properties", json!({"Rotation": 1.0})),
        ];
        let instance = |class: &str, parent| {
            SettingsBytecodeInstance::new(class.into(), class.into(), class.into(), parent)
        };
        let mut document = SettingsBytecode {
            version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
            instances: vec![instance("ReplicatedStorage", None)],
        };
        for (class, name, value) in &held {
            let mut one = instance(class, Some(0));
            one.properties.insert((*name).into(), value.clone());
            document.instances.push(one);
        }
        let mut changes = EditorChangeSet::default();
        append_editor_target_changes(
            &mut changes,
            &document,
            "ReplicatedStorage",
            &EditorPropertyFilter::default(),
            EditorTargetChangeOptions {
                upsert_instances: false,
                properties: true,
                property_scope: EditorPropertyScope::All,
                database: rbx_reflection_database::get().unwrap(),
                outside_references: None,
                created: None,
                untold: &[],
            },
        );
        for (class, name, value) in &held {
            let mut rows = changes.property_changes.iter();
            let row = rows.find(|row| row.class_name == *class);
            assert_eq!(row.and_then(|row| row.properties.get(*name)), Some(value));
        }
    }

    #[test]
    fn native_plan_materializes_only_exceptions_and_retained_containers() {
        let mut document = SettingsBytecode {
            version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
            instances: Vec::new(),
        };
        for (name, class, parent, properties) in [
            ("Workspace", "Workspace", None, json!({"Gravity": 150})),
            (
                "Terrain",
                "Terrain",
                Some(0),
                json!({"WaterTransparency": 0.4}),
            ),
            (
                "Same",
                "Part",
                Some(0),
                json!({"Transparency": 0.5, "Reflectance": 0.2}),
            ),
            (
                "Same",
                "Part",
                Some(0),
                json!({"Transparency": 0.6, "Reflectance": 0.3}),
            ),
            (
                "Car",
                "Model",
                Some(0),
                json!({"WorldPivot": {"_type":"CFrame", "components":[1,2,3,1,0,0,0,1,0,0,0,1]}}),
            ),
            (
                "Logic",
                "ModuleScript",
                Some(0),
                json!({"Source":"return 42"}),
            ),
        ] {
            let mut instance = SettingsBytecodeInstance::new(
                document.instances.len().to_string(),
                name.into(),
                class.into(),
                parent,
            );
            instance.properties = properties.as_object().unwrap().clone();
            instance.attributes.insert("Kept".into(), json!(true));
            document.instances.push(instance);
        }
        fn run(
            document: &SettingsBytecode,
            scope: EditorPropertyScope<'_>,
            upsert_instances: bool,
        ) -> EditorChangeSet {
            let mut changes = EditorChangeSet::default();
            append_editor_target_changes(
                &mut changes,
                document,
                "Workspace",
                &EditorPropertyFilter::default(),
                EditorTargetChangeOptions {
                    upsert_instances,
                    properties: true,
                    property_scope: scope,
                    database: rbx_reflection_database::get().unwrap(),
                    outside_references: None,
                    created: None,
                    untold: &[],
                },
            );
            changes
        }
        let all = run(&document, EditorPropertyScope::All, true);
        let roots = run(&document, EditorPropertyScope::RetainedContainers, true);
        assert!(roots.instance_changes.is_empty());
        assert_eq!(
            serde_json::to_value(&roots.source_changes).unwrap(),
            serde_json::to_value(&all.source_changes).unwrap()
        );
        assert_eq!(roots.property_changes.len(), 2);
        assert_eq!(roots.property_changes[0].properties["Gravity"], 150);
        assert_eq!(roots.property_changes[1].attributes["Kept"], true);

        // If no binary plan can be used, the original complete property plan
        // remains representable without silently losing imported fields.
        let rest = run(&document, EditorPropertyScope::Imported(None), false);
        let mut reconstructed = roots.property_changes;
        reconstructed.extend(rest.property_changes);
        assert_eq!(
            serde_json::to_value(reconstructed).unwrap(),
            serde_json::to_value(&all.property_changes).unwrap()
        );

        let segments = vec!["Workspace".into(), "Same".into()];
        let mut import = EditorBinaryImport {
            kept_rows: HashMap::new(),
            bytes: Vec::new(),
            native_replacement: None,
            pending_encode: None,
            fallback_reason: None,
            instance_count: 6,
            external_references_post_applied: true,
            viewport_references_post_applied: false,
            extremes: Vec::new(),
            imported: std::sync::OnceLock::new(),
            groups: vec![EditorBinaryImportGroup {
                service: "Workspace".into(),
                additive: false,
                target_path: vec!["Workspace".into()],
                target_ordinals: Vec::new(),
                target_settings_id: None,
                count: 5,
                payload_root_name: "payload".into(),
                expected_structure: None,
                root_paths: Vec::new(),
                root_settings_ids: Vec::new(),
                instance_identities: None,
                viewport_camera: None,
                retained_roots: Vec::new(),
                package_roots: Vec::new(),
                mutation_package_roots: Vec::new(),
                change_generation: Some(0),
            }],
            post_apply_properties_by_class: HashMap::from([(
                "Part".into(),
                HashSet::from(["Transparency".into()]),
            )]),
            post_apply_properties_by_path: HashMap::from([(
                instance_path_parts_key(&segments, &[1, 2]),
                HashSet::from(["Reflectance".into()]),
            )]),
        };
        let native_supplemental = run(
            &document,
            EditorPropertyScope::Imported(Some(&import)),
            false,
        );
        assert_eq!(native_supplemental.property_changes.len(), 2);
        assert!(
            native_supplemental
                .property_changes
                .iter()
                .all(|change| !change.properties.contains_key("WorldPivot"))
        );
        import
            .post_apply_properties_by_class
            .insert("Model".into(), HashSet::from(["WorldPivot".into()]));
        let supplemental = run(
            &document,
            EditorPropertyScope::Imported(Some(&import)),
            false,
        );
        assert_eq!(supplemental.property_changes.len(), 3);
        assert_eq!(
            supplemental.property_changes[0].properties,
            Map::from_iter([("Transparency".into(), json!(0.5))])
        );
        assert_eq!(
            supplemental.property_changes[1].properties,
            Map::from_iter([
                ("Transparency".into(), json!(0.6)),
                ("Reflectance".into(), json!(0.3))
            ])
        );
        assert!(
            supplemental.property_changes[2]
                .properties
                .contains_key("WorldPivot")
        );
        assert!(
            supplemental
                .property_changes
                .iter()
                .all(|change| change.attributes.is_empty())
        );
        import.imported = std::sync::OnceLock::new();
        import.groups[0]
            .retained_roots
            .push(EditorBinaryRetainedRoot {
                path_segments: segments,
                path_ordinals: vec![1, 2],
                class_name: "Part".into(),
                payload_index: 3,
                instance_count: 1,
                payload_omitted: true,
            });
        assert_eq!(
            run(
                &document,
                EditorPropertyScope::Imported(Some(&import)),
                false
            )
            .property_changes
            .len(),
            2
        );
    }

    #[test]
    fn only_a_few_instances_of_one_name_are_told_apart_by_their_values() {
        for (count, told) in [(1, false), (2, true), (32, true), (33, false)] {
            let mut document = target_first_fixture(0);
            let twin = document.instances.len();
            for at in 0..count {
                let id = format!("twin-{at}");
                let mut row =
                    SettingsBytecodeInstance::new(id, "Twin".into(), "Part".into(), Some(0));
                row.properties.insert("Transparency".into(), json!(at));
                document.instances.push(row);
            }
            let given = editor_instance_descriptor_from_path(
                &document,
                twin,
                vec!["Workspace".into(), "Twin".into()],
                vec![1, 1],
                &editor_sibling_group_counts(&document),
            );
            let values = given.unwrap().match_properties;
            assert_eq!(!values.is_empty(), told, "{count}");
        }
    }

    #[test]
    fn a_script_in_the_store_goes_to_studio_beside_a_file_of_the_same_id_elsewhere() {
        let document = target_first_fixture(0);
        let paths = build_editor_instance_paths(&document, "Workspace");
        for (service, sent) in [("ReplicatedStorage", 2), ("Workspace", 1)] {
            let mut changes = EditorChangeSet::default();
            let inline = (document.instances.iter()).find(|row| row.name == "Inline");
            changes.source_changes.push(EditorSourceChange {
                service: service.into(),
                settings_id: Some(inline.unwrap().settings_id.clone()),
                path_segments: vec![service.into(), "Inline".into()],
                path_ordinals: vec![1, 1],
                class_name: "ModuleScript".into(),
                source: Some("return 1".into()),
                deleted: false,
            });
            append_editor_target_inline_source_changes_with_paths(
                &mut changes,
                &document,
                "Workspace",
                &EditorPropertyFilter::default(),
                &paths,
            );
            assert_eq!(changes.source_changes.len(), sent, "{service}");
        }
    }
}
