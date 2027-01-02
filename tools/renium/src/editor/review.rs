use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use rbx_dom_weak::types::{Variant as RbxVariant, VariantType as RbxVariantType};
use rbx_reflection::{
    DataType as RbxDataType, PropertyDescriptor as RbxPropertyDescriptor,
    PropertyKind as RbxPropertyKind, PropertySerialization as RbxPropertySerialization,
    PropertyTag as RbxPropertyTag, ReflectionDatabase, Scriptability as RbxScriptability,
};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::app::output::global_log_enabled;
use crate::app::timing::current_millis;
use crate::bytecode::edit::{path_ordinals_from_value, path_segments_from_value};
use crate::cli::PushEditorChangesArgs;
use crate::editor::document::is_protected_engine_container;
use crate::editor::paths::{build_editor_instance_paths, build_editor_instance_paths_for_indices};
use crate::editor::sync::is_lua_source_class;
use crate::editor::types::{
    BulkColumnKind, CreatedStore, EditorChangeSet, EditorInstancePath, EditorPropertyChange,
};
use crate::project::workflows;
use crate::rbx::decode::rbx_variant_to_settings_json;
use crate::rbx::encode::{
    json_to_rbx_attribute_variant, json_to_rbx_property_variant, rbx_model_top_level_refs,
};
use crate::rbx::encode::{
    rbx_logical_property_name, rbx_model_property_descriptor, rbx_property_descriptor,
};
use crate::rbx::model::BytecodeModelExportRefs;
use crate::rbx::model::{
    RbxPlaceFormat, rbx_dom_instance_by_path_unique, rbx_dom_path_import_refs,
};
use crate::roblox::schema::{
    MATERIAL_SERVICE_CLASS, TEXTURE_PACK_PROPERTY, USE_2022_MATERIALS_PROPERTY,
    has_protected_texture_pack,
};
use crate::settings::bytecode::{SettingsBytecode, SettingsBytecodeInstance};
use crate::settings::tree::settings_children_by_parent;
use crate::studio::bridge::BridgeServer;
use crate::studio::bridge::BridgeTarget;
#[cfg(any(windows, target_os = "macos"))]
use crate::studio::input as input_inject;
use crate::studio::native::editor::wait_for_editor_review_decision;
use crate::studio::native::editor::write_live_editor_place_snapshot;
use crate::studio::native::editor::{
    merge_live_service_root_property_values, read_live_service_root_property_values,
};
use crate::studio::renium::{self, Kind};

fn json_string_array(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

fn json_usize_array(value: Option<&Value>) -> Vec<usize> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .map(|value| value as usize)
        .collect()
}

pub(crate) fn is_externally_managed_editor_property(
    service: &str,
    class_name: &str,
    path_segments: &[String],
    property_name: &str,
) -> bool {
    service.eq_ignore_ascii_case("Players")
        && class_name.eq_ignore_ascii_case("Players")
        && path_segments.len() == 1
        && path_segments[0].eq_ignore_ascii_case("Players")
        && [
            "maxplayers",
            "maxplayersinternal",
            "preferredplayers",
            "preferredplayersinternal",
        ]
        .iter()
        .any(|candidate| property_name.eq_ignore_ascii_case(candidate))
}

pub(crate) fn externally_managed_property_error(service: &str, property: &str) -> String {
    format!(
        "{service}.{property} is managed through Roblox Game Settings / Creator Dashboard, not place files (.rbxl); live Roblox servers ignore the value saved in a place file. Change server capacity on the Creator Dashboard or with `rbx oc place update -q updateMask=serverSize -f serverSize=N`"
    )
}

pub(crate) fn is_engine_managed_editor_property(
    class_name: &str,
    property_name: &str,
    database: &ReflectionDatabase<'_>,
) -> bool {
    if is_editor_view_state(class_name, property_name) {
        return true;
    }
    // Studio saves the time of day as TimeOfDay; ClockTime is the same value
    // in hours, derived on load, so a stored copy only fights the string.
    if class_name == "Lighting" && property_name == "ClockTime" {
        return true;
    }
    if property_name == "Tags"
        || class_name == "Workspace" && property_name == "CollisionGroupData"
        || class_name == "Terrain"
            && matches!(
                property_name,
                "MaterialColors" | "SmoothGrid" | "PhysicsGrid"
            )
        || class_name == "LocalizationTable" && property_name == "Contents"
        || crate::settings::equivalence::plugin_unpacks_property(class_name, property_name)
        || super::native_geometry::is_mesh_geometry_property(class_name, property_name)
        || super::native_roots::is_property(class_name, property_name)
        || class_name == MATERIAL_SERVICE_CLASS && property_name == USE_2022_MATERIALS_PROPERTY
        || has_protected_texture_pack(class_name) && property_name == TEXTURE_PACK_PROPERTY
    {
        return false;
    }
    // Studio regenerates a rig's tables when it loads them, and no plugin API
    // writes one (its rootMotion table is not even in the reflection database).
    if class_name == "AnimationRigData" && property_name != "Archivable" {
        return true;
    }
    let Some(descriptor) = rbx_property_descriptor(database, class_name, property_name) else {
        // A newer Studio's computed field is unknown here and no plugin can write it.
        return crate::settings::equivalence::reconciliation_property_is_derived(property_name);
    };
    // Modern Content fields replace visible legacy ContentId properties, but
    // Roblox marks them Hidden. They remain saved, editable data, not computed
    // engine state (for example SurfaceAppearance maps and Sound.AudioContent).
    if matches!(
        descriptor.data_type,
        RbxDataType::Value(RbxVariantType::Content)
    ) && matches!(descriptor.scriptability, RbxScriptability::ReadWrite)
        && matches!(descriptor.kind, RbxPropertyKind::Canonical { ref serialization }
            if !matches!(serialization, RbxPropertySerialization::DoesNotSerialize))
    {
        return false;
    }
    if matches!(
        &descriptor.data_type,
        RbxDataType::Value(RbxVariantType::UniqueId | RbxVariantType::SecurityCapabilities)
    ) {
        return true;
    }
    descriptor.tags.iter().any(|tag| {
        matches!(
            tag,
            RbxPropertyTag::Deprecated
                | RbxPropertyTag::Hidden
                | RbxPropertyTag::NotBrowsable
                | RbxPropertyTag::ReadOnly
                | RbxPropertyTag::WriteOnly
        )
    })
}

fn is_editor_view_state(class_name: &str, property_name: &str) -> bool {
    class_name == "Workspace" && matches!(property_name, "CurrentCamera" | "InsertPoint")
        || class_name == "ScrollingFrame" && property_name == "CanvasPosition"
}

pub(crate) fn is_editor_state_property(
    class_name: &str,
    property_name: &str,
    database: &ReflectionDatabase<'_>,
) -> bool {
    if is_editor_view_state(class_name, property_name) {
        return true;
    }
    // Computed layout and media readbacks are not writes. Keep supplemental
    // saved fields (notably MeshSize) under their ordinary fidelity checks.
    !super::native_geometry::is_mesh_geometry_property(class_name, property_name)
        && !super::native_roots::is_property(class_name, property_name)
        && rbx_property_descriptor(database, class_name, property_name).is_some_and(|descriptor| {
            descriptor.tags.contains(&RbxPropertyTag::ReadOnly)
                && matches!(
                    descriptor.kind,
                    RbxPropertyKind::Canonical {
                        serialization: RbxPropertySerialization::DoesNotSerialize
                    }
                )
        })
}

pub(crate) fn is_externally_managed_protected_write(row: &Value) -> bool {
    let service = row.get("service").and_then(Value::as_str).unwrap_or("");
    let class_name = row.get("className").and_then(Value::as_str).unwrap_or("");
    let property_name = row.get("name").and_then(Value::as_str).unwrap_or("");
    let path_segments = json_string_array(row.get("pathSegments"));
    is_externally_managed_editor_property(service, class_name, &path_segments, property_name)
}

// Saved fields with no plugin API and no dedicated native setter; a push
// applies them through the native property writer and names the rest.
pub(crate) fn plugin_cannot_write_property(
    database: &ReflectionDatabase<'_>,
    class_name: &str,
    name: &str,
) -> bool {
    if name == "Tags"
        || name.starts_with("RBX_")
        || class_name == "Workspace" && name == "CollisionGroupData"
        || class_name == MATERIAL_SERVICE_CLASS
            && (name == USE_2022_MATERIALS_PROPERTY || name.ends_with("Name"))
        || has_protected_texture_pack(class_name) && name == TEXTURE_PACK_PROPERTY
        || super::native_roots::is_property(class_name, name)
        || super::native_geometry::is_mesh_geometry_property(class_name, name)
        || crate::settings::equivalence::plugin_accesses_property_natively(
            database, class_name, name,
        )
        || crate::settings::equivalence::plugin_unpacks_property(class_name, name)
    {
        return false;
    }
    rbx_property_descriptor(database, class_name, name).is_some_and(|descriptor| {
        matches!(descriptor.scriptability, RbxScriptability::None)
            && !descriptor.tags.iter().any(|tag| {
                matches!(
                    tag,
                    RbxPropertyTag::Deprecated
                        | RbxPropertyTag::Hidden
                        | RbxPropertyTag::NotBrowsable
                        | RbxPropertyTag::ReadOnly
                        | RbxPropertyTag::WriteOnly
                )
            })
    })
}

pub(crate) fn is_user_facing_protected_write(row: &Value) -> bool {
    let Some(name) = row.get("name").and_then(Value::as_str) else {
        return false;
    };
    if name.starts_with("RBX_") {
        return false;
    }
    if row.get("kind").and_then(Value::as_str) == Some("attribute") {
        return true;
    }
    let Some(class_name) = row.get("className").and_then(Value::as_str) else {
        return false;
    };
    if class_name == MATERIAL_SERVICE_CLASS && name == USE_2022_MATERIALS_PROPERTY {
        return row.get("service").and_then(Value::as_str) == Some(MATERIAL_SERVICE_CLASS)
            && row
                .get("pathSegments")
                .and_then(Value::as_array)
                .is_some_and(|segments| {
                    segments.len() == 1 && segments[0].as_str() == Some(MATERIAL_SERVICE_CLASS)
                });
    }
    has_protected_texture_pack(class_name) && name == TEXTURE_PACK_PROPERTY
        || super::native_roots::is_property(class_name, name)
        || super::native_geometry::is_mesh_geometry_property(class_name, name)
}

/// How many targets of one store are looked up one by one before the
/// paths of the whole store are built at once.
const OUTSIDE_PATHS_ONE_BY_ONE: usize = 64;

/// One store a pushed reference leads into, with the paths found so far.
struct OutsideStore {
    document: Arc<SettingsBytecode>,
    index_by_id: HashMap<String, usize>,
    paths: HashMap<usize, Option<EditorInstancePath>>,
    complete: bool,
    children: Vec<Vec<usize>>,
    /// Itself at the last sync, as Studio still has it.
    last: Option<LastStore>,
}

struct LastStore {
    document: Arc<SettingsBytecode>,
    index_by_id: HashMap<String, usize>,
    children: Vec<Vec<usize>>,
}

/// The store of a service, and as the last sync had it where a push leaves
/// what the files changed in it since.
pub(crate) type OutsideDocuments = (Arc<SettingsBytecode>, Option<Arc<SettingsBytecode>>);

fn indexed_by_id(document: &SettingsBytecode) -> HashMap<String, usize> {
    let ids = document.instances.iter().enumerate();
    ids.map(|(index, instance)| (instance.settings_id.clone(), index))
        .collect()
}

/// The instance at a path from its service.
fn index_at(
    document: &SettingsBytecode,
    children: &[Vec<usize>],
    segments: &[String],
    ordinals: &[usize],
) -> Option<usize> {
    let mut at = (document.instances.iter()).position(|row| row.parent_index.is_none())?;
    for (depth, name) in segments.iter().enumerate().skip(1) {
        let before = ordinals.get(depth).map_or(0, |ordinal| ordinal.max(&1) - 1);
        let mut named = children[at]
            .iter()
            .filter(|row| document.instances[**row].name == *name);
        at = *named.nth(before)?;
    }
    Some(at)
}

impl OutsideStore {
    fn new((document, last): OutsideDocuments) -> Self {
        let children = last.as_ref();
        let children = children.map(|_| settings_children_by_parent(&document));
        Self {
            index_by_id: indexed_by_id(&document),
            children: children.unwrap_or_default(),
            document,
            paths: HashMap::new(),
            complete: false,
            last: last.map(|document| LastStore {
                index_by_id: indexed_by_id(&document),
                children: settings_children_by_parent(&document),
                document,
            }),
        }
    }

    /// Where Studio still has the instance at `index`, if elsewhere than at
    /// `path`.
    fn stood(
        &self,
        service: &str,
        index: usize,
        path: &EditorInstancePath,
    ) -> Option<EditorInstancePath> {
        let last = self.last.as_ref()?;
        let id = &self.document.instances[index].settings_id;
        let was = *last.index_by_id.get(id)?;
        let (segments, ordinals) = (&path.path_segments, &path.path_ordinals);
        if index_at(&last.document, &last.children, segments, ordinals) == Some(was) {
            return None;
        }
        build_editor_instance_paths_for_indices(&last.document, service, &[was]).remove(&was)
    }
}

/// Where the instances of a project's other stores are now, by service and
/// settings id. A push sends a reference into another service with its
/// target's current path: the stored path is the one a pull or a command
/// last wrote, and an edit of the target's store that did not reach this
/// store leaves it behind. A store is read when a reference first names its
/// service.
pub(crate) struct OutsideReferencePaths<'a> {
    load: Box<OutsideStoreLoader<'a>>,
    stores: Mutex<HashMap<String, Option<OutsideStore>>>,
}

/// Gives the store of a service, or None when the project has none.
type OutsideStoreLoader<'a> = dyn Fn(&str) -> Option<OutsideDocuments> + Send + Sync + 'a;

impl<'a> OutsideReferencePaths<'a> {
    /// `load` gives the store of a service, or None when it has none.
    pub(crate) fn new(load: impl Fn(&str) -> Option<OutsideDocuments> + Send + Sync + 'a) -> Self {
        Self {
            load: Box::new(load),
            stores: Mutex::new(HashMap::new()),
        }
    }

    fn path(&self, service: &str, reference: &Map<String, Value>) -> Option<EditorInstancePath> {
        let mut stores = self
            .stores
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !stores.contains_key(service) {
            let store = (self.load)(service).map(OutsideStore::new);
            stores.insert(service.to_string(), store);
        }
        let store = stores.get_mut(service)?.as_mut()?;
        let settings_id = (reference.get("settingsId"))
            .or_else(|| reference.get("instanceId"))
            .and_then(Value::as_str);
        let index = match settings_id {
            Some(id) => *store.index_by_id.get(id)?,
            None => {
                store.last.as_ref()?;
                let ordinals = reference.get("pathOrdinals");
                let ordinals = ordinals.and_then(path_ordinals_from_value);
                index_at(
                    &store.document,
                    &store.children,
                    &reference
                        .get("pathSegments")
                        .and_then(path_segments_from_value)?,
                    &ordinals.unwrap_or_default(),
                )?
            }
        };
        if !store.complete && !store.paths.contains_key(&index) {
            if store.paths.len() < OUTSIDE_PATHS_ONE_BY_ONE {
                let path =
                    build_editor_instance_paths_for_indices(&store.document, service, &[index])
                        .remove(&index);
                store.paths.insert(index, path);
            } else {
                store.paths = build_editor_instance_paths(&store.document, service)
                    .into_iter()
                    .enumerate()
                    .collect();
                store.complete = true;
            }
        }
        let path = store.paths.get(&index).cloned().flatten()?;
        Some(store.stood(service, index, &path).unwrap_or(path))
    }
}

#[derive(Default)]
pub(crate) struct EditorReferenceIds<'a> {
    service: Option<&'a str>,
    by_index: Vec<&'a str>,
    by_id: OnceLock<HashMap<&'a str, usize>>,
    outside: Option<&'a OutsideReferencePaths<'a>>,
}

impl<'a> EditorReferenceIds<'a> {
    pub(crate) fn new(ids: impl IntoIterator<Item = &'a str>) -> Self {
        Self {
            by_index: ids.into_iter().collect(),
            ..Self::default()
        }
    }

    /// Names the service whose store the ids are from. Settings ids are
    /// unique within one store only, so a reference whose path leads into
    /// another service is then not taken for one of these instances.
    pub(crate) fn in_service(mut self, service: &'a str) -> Self {
        self.service = Some(service);
        self
    }

    /// Gives the other stores of the project, so that a reference into
    /// another service is sent with its target's current path.
    pub(crate) fn with_outside(mut self, outside: Option<&'a OutsideReferencePaths<'a>>) -> Self {
        self.outside = outside;
        self
    }

    /// The path in Studio of the instance that a reference into another
    /// service names.
    fn outside_path(&self, object: &Map<String, Value>) -> Option<EditorInstancePath> {
        let own = self.service?;
        let service = object
            .get("pathSegments")
            .and_then(Value::as_array)
            .and_then(|segments| segments.first())
            .and_then(Value::as_str)
            .filter(|service| *service != own)?;
        self.outside?.path(service, object)
    }

    pub(crate) fn resolve(&self, object: &Map<String, Value>) -> Option<usize> {
        if let Some(service) = self.service
            && object
                .get("pathSegments")
                .and_then(Value::as_array)
                .and_then(|segments| segments.first())
                .and_then(Value::as_str)
                .is_some_and(|target| target != service)
        {
            return None;
        }
        // Reconciled documents use stable IDs; serialized documents may instead
        // use positions. Never reinterpret a stale position when an ID is given.
        if let Some(id) = object
            .get("settingsId")
            .or_else(|| object.get("instanceId"))
            .and_then(Value::as_str)
        {
            let by_id = self.by_id.get_or_init(|| {
                let ids = self.by_index.iter().enumerate();
                ids.map(|(index, id)| (*id, index)).collect()
            });
            return by_id.get(id).copied();
        }
        object
            .get("instanceIndex")
            .and_then(Value::as_u64)
            .and_then(|index| index.checked_sub(1))
            .and_then(|index| usize::try_from(index).ok())
            .filter(|index| *index < self.by_index.len())
    }
}

pub(crate) fn normalize_editor_bridge_value(
    value: &Value,
    paths_by_index: &[Option<EditorInstancePath>],
    settings_ids_by_index: &EditorReferenceIds<'_>,
) -> Value {
    // Studio gets the payload a handle stands for.
    let held = crate::settings::held::resolve(value);
    let value: &Value = &held;
    match value {
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| {
                    normalize_editor_bridge_value(item, paths_by_index, settings_ids_by_index)
                })
                .collect(),
        ),
        Value::Object(object) => {
            normalize_editor_bridge_object(object, paths_by_index, settings_ids_by_index)
        }
        _ => value.clone(),
    }
}

fn normalize_editor_bridge_object(
    object: &Map<String, Value>,
    paths_by_index: &[Option<EditorInstancePath>],
    settings_ids_by_index: &EditorReferenceIds<'_>,
) -> Value {
    if object.get("_type").and_then(Value::as_str) == Some("MaterialColors")
        && let Some(encoded) = object.get("base64").and_then(Value::as_str)
        && let Ok(bytes) = base64::decode(encoded)
        && let Ok(colors) = rbx_dom_weak::types::MaterialColors::decode(&bytes)
    {
        return json!({"_type": "MaterialColors", "colors": colors});
    }
    if object.get("_type").and_then(Value::as_str) == Some("Ref") {
        return normalize_editor_ref_value(object, paths_by_index, settings_ids_by_index);
    }
    if let Some(ref_object) = object.get("Ref").and_then(Value::as_object) {
        return normalize_editor_ref_value(ref_object, paths_by_index, settings_ids_by_index);
    }
    if let Some(number) = object.get("BrickColor") {
        let mut out = Map::new();
        out.insert("_type".to_string(), Value::String("BrickColor".to_string()));
        out.insert("number".to_string(), number.clone());
        return Value::Object(out);
    }
    if let Some(sequence) = object.get("ColorSequence") {
        return normalize_editor_sequence_value(sequence, "ColorSequence");
    }
    if let Some(sequence) = object.get("NumberSequence") {
        return normalize_editor_sequence_value(sequence, "NumberSequence");
    }
    if object.get("_type").and_then(Value::as_str) == Some("ColorSequence") {
        return normalize_editor_sequence_value(&Value::Object(object.clone()), "ColorSequence");
    }
    if object.get("_type").and_then(Value::as_str) == Some("NumberSequence") {
        return normalize_editor_sequence_value(&Value::Object(object.clone()), "NumberSequence");
    }

    let mut out = Map::with_capacity(object.len() + 1);
    for (key, nested) in object {
        out.insert(
            key.clone(),
            normalize_editor_bridge_value(nested, paths_by_index, settings_ids_by_index),
        );
    }
    Value::Object(out)
}

fn normalize_editor_ref_value(
    object: &Map<String, Value>,
    paths_by_index: &[Option<EditorInstancePath>],
    settings_ids_by_index: &EditorReferenceIds<'_>,
) -> Value {
    let mut out = Map::with_capacity(object.len() + 3);
    for (key, nested) in object {
        out.insert(
            key.clone(),
            normalize_editor_bridge_value(nested, paths_by_index, settings_ids_by_index),
        );
    }
    out.insert("_type".to_string(), Value::String("Ref".to_string()));
    if let Some(zero_index) = settings_ids_by_index.resolve(object) {
        if let Some(settings_id) = settings_ids_by_index.by_index.get(zero_index) {
            out.insert(
                "settingsId".to_string(),
                Value::String((*settings_id).to_string()),
            );
        }
        if let Some(Some(path)) = paths_by_index.get(zero_index) {
            insert_reference_path(&mut out, path);
        }
    } else if let Some(path) = settings_ids_by_index.outside_path(object) {
        insert_reference_path(&mut out, &path);
    }
    Value::Object(out)
}

fn insert_reference_path(reference: &mut Map<String, Value>, path: &EditorInstancePath) {
    reference.insert(
        "pathSegments".to_string(),
        Value::Array(
            path.path_segments
                .iter()
                .map(|segment| Value::String(segment.clone()))
                .collect(),
        ),
    );
    reference.insert(
        "pathOrdinals".to_string(),
        Value::Array(
            path.path_ordinals
                .iter()
                .map(|ordinal| json!(*ordinal as u64))
                .collect(),
        ),
    );
}

pub(crate) fn normalize_editor_sequence_value(value: &Value, type_name: &str) -> Value {
    let sequence = value.as_object();
    let keypoints = sequence
        .and_then(|object| {
            object
                .get("keypoints")
                .or_else(|| object.get("Keypoints"))
                .and_then(Value::as_array)
        })
        .map_or(&[][..], Vec::as_slice);
    let mut out_keypoints = Vec::with_capacity(keypoints.len());
    for raw_keypoint in keypoints {
        let Some(keypoint) = raw_keypoint.as_object() else {
            continue;
        };
        let mut out = Map::new();
        out.insert(
            "time".to_string(),
            keypoint
                .get("time")
                .or_else(|| keypoint.get("Time"))
                .cloned()
                .unwrap_or(Value::Null),
        );
        if type_name == "ColorSequence" {
            let color = keypoint
                .get("value")
                .or_else(|| keypoint.get("color"))
                .or_else(|| keypoint.get("Value"));
            out.insert("value".to_string(), normalize_editor_color3_value(color));
        } else {
            out.insert(
                "value".to_string(),
                keypoint
                    .get("value")
                    .or_else(|| keypoint.get("Value"))
                    .cloned()
                    .unwrap_or(Value::Null),
            );
            out.insert(
                "envelope".to_string(),
                keypoint
                    .get("envelope")
                    .or_else(|| keypoint.get("Envelope"))
                    .cloned()
                    .unwrap_or(Value::Null),
            );
        }
        out_keypoints.push(Value::Object(out));
    }

    let mut out = Map::new();
    out.insert("_type".to_string(), Value::String(type_name.to_string()));
    out.insert("keypoints".to_string(), Value::Array(out_keypoints));
    Value::Object(out)
}

fn normalize_editor_color3_value(value: Option<&Value>) -> Value {
    let Some(value) = value else {
        return json!({ "_type": "Color3", "r": 0, "g": 0, "b": 0 });
    };
    if let Some(items) = value.as_array() {
        return json!({
            "_type": "Color3",
            "r": items.first().cloned().unwrap_or(Value::Null),
            "g": items.get(1).cloned().unwrap_or(Value::Null),
            "b": items.get(2).cloned().unwrap_or(Value::Null),
        });
    }
    if let Some(object) = value.as_object() {
        let mut out = Map::new();
        out.insert("_type".to_string(), Value::String("Color3".to_string()));
        out.insert(
            "r".to_string(),
            object
                .get("r")
                .or_else(|| object.get("R"))
                .cloned()
                .unwrap_or(Value::Null),
        );
        out.insert(
            "g".to_string(),
            object
                .get("g")
                .or_else(|| object.get("G"))
                .cloned()
                .unwrap_or(Value::Null),
        );
        out.insert(
            "b".to_string(),
            object
                .get("b")
                .or_else(|| object.get("B"))
                .cloned()
                .unwrap_or(Value::Null),
        );
        return Value::Object(out);
    }
    json!({ "_type": "Color3", "r": 0, "g": 0, "b": 0 })
}

fn editor_review_value(value: &Value) -> Value {
    let held = crate::settings::held::resolve(value);
    let value: &Value = &held;
    let encoded_len = serde_json::to_vec(value).map_or(0, |encoded| encoded.len());
    if encoded_len <= 16384 {
        return value.clone();
    }
    let summary = match value {
        Value::String(text) => {
            format!("String ({} characters)", text.chars().count())
        }
        Value::Array(items) => format!("Array ({} values)", items.len()),
        Value::Object(object) => {
            let label = object
                .get("_type")
                .and_then(Value::as_str)
                .unwrap_or("Object");
            if let Some(base64) = object.get("base64").and_then(Value::as_str) {
                let padding = base64
                    .as_bytes()
                    .iter()
                    .rev()
                    .take_while(|byte| **byte == b'=')
                    .count();
                let bytes = base64.len().saturating_mul(3) / 4 - padding;
                format!("{label} ({bytes} bytes)")
            } else {
                format!("{label} ({encoded_len} bytes)")
            }
        }
        _ => return value.clone(),
    };
    json!({ "_reviewTruncated": true, "summary": summary })
}

#[derive(Clone, Copy)]
struct EditorReviewTarget<'a> {
    service: &'a str,
    settings_id: Option<&'a str>,
    path_segments: &'a [String],
    path_ordinals: &'a [usize],
    class_name: &'a str,
}

fn append_editor_review_entry<'a>(
    rows: &'a mut Vec<Value>,
    row_index_by_key: &mut HashMap<String, usize>,
    target: EditorReviewTarget<'_>,
    entry: Value,
) -> &'a mut Value {
    let key = target.settings_id.map_or_else(
        || {
            serde_json::to_string(&(target.service, target.path_segments, target.path_ordinals))
                .unwrap_or_else(|_| {
                    format!("{}:{}", target.service, target.path_segments.join("."))
                })
        },
        |settings_id| format!("{}\0{settings_id}", target.service),
    );
    let row_index = *row_index_by_key.entry(key).or_insert_with(|| {
        let index = rows.len();
        rows.push(json!({
            "service": target.service,
            "settingsId": target.settings_id,
            "pathSegments": target.path_segments,
            "pathOrdinals": target.path_ordinals,
            "className": target.class_name,
            "entries": [],
        }));
        index
    });
    let row = &mut rows[row_index];
    if let Some(entries) = row["entries"].as_array_mut() {
        entries.push(entry);
    }
    row
}

fn is_marked(folder: &SettingsBytecodeInstance) -> bool {
    !folder.attributes.is_empty() || folder.properties.contains_key("Tags")
}

/// By service, the new folders with attributes or tags among those that
/// `changes` left in the store files.
pub(crate) fn marked_folders(
    changes: &EditorChangeSet,
    stores_root: &Path,
) -> Result<HashMap<String, HashSet<String>>> {
    let created = (changes.created.stores.iter()).map(|store| (&store.service, &store.document));
    let mut marked = HashMap::<_, HashSet<_>>::new();
    for (service, document) in created.chain(whole_services(changes)) {
        let instances = &document.instances;
        let folders = (instances.iter().enumerate())
            .filter(|(_, row)| {
                row.class_name == "Folder"
                    && crate::settings::held::stands_unchanged(&row.properties)
            })
            .map(|(row, _)| row)
            .collect::<Vec<_>>();
        if folders.is_empty() {
            continue;
        }
        let store = crate::editor::sync::store_bytes(stores_root, service)?;
        let read = crate::automation::reconcile::instances_at(&store, instances, &folders)?;
        let ids = (folders.into_iter().zip(&read))
            .filter(|(_, folder)| is_marked(folder))
            .map(|(row, _)| instances[row].settings_id.clone());
        marked.entry(service.clone()).or_default().extend(ids);
    }
    Ok(marked)
}

/// What a push makes in one service.
struct NewInstances<'a> {
    service: &'a str,
    document: &'a SettingsBytecode,
    new: Vec<bool>,
    /// Which of them come in another new one, where all that comes in it is new.
    below: Cow<'a, [bool]>,
}

/// What comes with a new instance that has a row.
struct Arrival {
    inside: u64,
    /// How many of all these a push waits for: scripts and the folders around
    /// them need no approval.
    counted: u64,
    /// Whether no other row stands above or below it.
    alone: bool,
}

impl<'a> NewInstances<'a> {
    fn of_created(store: &'a CreatedStore, ids: Option<&HashSet<String>>) -> Self {
        let rows = store.document.instances.iter().zip(&store.below);
        let is_new = |id: &str| ids.is_some_and(|ids| ids.contains(id));
        Self {
            service: &store.service,
            document: &store.document,
            new: rows
                .map(|(row, below)| *below || is_new(&row.settings_id))
                .collect(),
            below: Cow::Borrowed(&store.below),
        }
    }

    fn of_whole(service: &'a str, document: &'a SettingsBytecode) -> Self {
        let rows = 0..document.instances.len();
        let new = (rows.clone())
            .map(|row| !is_kept_by_engine(document, row))
            .collect::<Vec<_>>();
        let above = |row: usize| document.instances[row].parent_index;
        Self {
            service,
            document,
            below: (rows.map(|row| new[row] && above(row).is_some_and(|above| new[above])))
                .collect(),
            new,
        }
    }

    fn arrivals(&self, marked: Option<&HashSet<String>>) -> BTreeMap<usize, Arrival> {
        let rows = &self.document.instances;
        let mut arrivals = BTreeMap::new();
        for (index, row) in rows.iter().enumerate() {
            if row.class_name == "PackageLink" || !self.new[index] {
                continue;
            }
            let mut told = index;
            while self.below[told]
                && let Some(above) = rows[told].parent_index
            {
                told = above;
            }
            let plain = row.class_name == "Folder"
                && !is_marked(row)
                && !marked.is_some_and(|marked| marked.contains(&row.settings_id));
            let arrival = arrivals.entry(told).or_insert(Arrival {
                inside: 0,
                counted: 0,
                alone: true,
            });
            arrival.inside += u64::from(told != index);
            arrival.counted += u64::from(!plain && !is_lua_source_class(&row.class_name));
        }
        for index in (0..rows.len()).filter(|index| !self.below[*index]) {
            let mut above = rows[index].parent_index;
            while let Some(row) = above {
                if self.new[row] {
                    for row in [row, index] {
                        if let Some(arrival) = arrivals.get_mut(&row) {
                            arrival.alone = false;
                        }
                    }
                }
                above = rows[row].parent_index;
            }
        }
        arrivals
    }

    fn ids(&self) -> impl Iterator<Item = (&'a str, &'a str)> {
        let rows = self.document.instances.iter().zip(&self.new);
        rows.filter(|(_, new)| **new)
            .map(|(row, _)| (self.service, &*row.settings_id))
    }
}

impl Arrival {
    fn tell(&self, row: &mut Value) {
        row["inside"] = json!(self.inside);
        row["counted"] = json!(self.counted);
    }
}

/// A new instance to be listed.
struct Arriving<'a> {
    target: EditorReviewTarget<'a>,
    entry: Value,
    recreate: bool,
    arrival: Arrival,
}

impl Arriving<'_> {
    fn list(self, rows: &mut Vec<Value>, row_index_by_key: &mut HashMap<String, usize>) {
        let row = append_editor_review_entry(rows, row_index_by_key, self.target, self.entry);
        if self.recreate {
            row["recreate"] = json!(true);
        }
        self.arrival.tell(row);
    }
}

/// As many new instances as a report has lines, and one that tells whether the
/// last line needs a number among siblings of its name.
const MOST_LISTED: usize = 31;

/// The new instances whose lines a report has no room for.
#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Unlisted {
    rows: u64,
    changes: u64,
    counted: u64,
    /// Those that a push does not wait for.
    script_rows: u64,
    script_changes: u64,
    /// Their rows, for a panel.
    #[serde(skip)]
    pub(crate) kept: Vec<Value>,
}

/// Takes from `arriving` what stands after the first of its service, in the
/// order of the review, and keeps the rows of it where a panel may follow.
fn take_unlisted(arriving: Vec<Arriving<'_>>, keep: bool) -> (Vec<Arriving<'_>>, Unlisted) {
    let mut kinds = BTreeMap::<_, Vec<_>>::new();
    for new in arriving {
        let kind = (new.target.service, new.arrival.counted == 0);
        kinds.entry(kind).or_default().push(new);
    }
    let mut unlisted = Unlisted::default();
    let mut listed = Vec::new();
    for ((_, scripts), mut arriving) in kinds {
        let order = |a: &Arriving<'_>, b: &Arriving<'_>| review_order(a.target, b.target);
        if arriving.len() > MOST_LISTED {
            arriving.select_nth_unstable_by(MOST_LISTED, order);
            for new in arriving.drain(MOST_LISTED..) {
                let changes = 1 + new.arrival.inside;
                if scripts {
                    unlisted.script_rows += 1;
                    unlisted.script_changes += changes;
                } else {
                    unlisted.rows += 1;
                    unlisted.changes += changes;
                    unlisted.counted += new.arrival.counted;
                }
                if keep {
                    new.list(&mut unlisted.kept, &mut HashMap::new());
                }
            }
        }
        arriving.sort_unstable_by(order);
        listed.append(&mut arriving);
    }
    (listed, unlisted)
}

/// Where two instances of a service stand in the tree of a review
/// (`compareReviewNodes`).
fn review_order(left: EditorReviewTarget<'_>, right: EditorReviewTarget<'_>) -> Ordering {
    let step = |target: EditorReviewTarget<'_>, at: usize| {
        let ordinal = target.path_ordinals.get(at).copied().unwrap_or(1);
        target.path_segments.get(at).map(|_| ordinal)
    };
    let shared = left.path_segments.iter().zip(right.path_segments);
    for (at, (one, other)) in shared.enumerate() {
        let order = name_order(one, other).then_with(|| step(left, at).cmp(&step(right, at)));
        if order.is_ne() {
            return order;
        }
    }
    left.path_segments.len().cmp(&right.path_segments.len())
}

fn name_order(left: &str, right: &str) -> Ordering {
    fn lower(text: &str) -> impl Iterator<Item = u8> {
        text.bytes().map(|byte| byte.to_ascii_lowercase())
    }
    fn split(name: &str) -> (&str, Option<(usize, &str)>) {
        let prefix = name.trim_end_matches(|ch: char| ch.is_ascii_digit());
        let digits = &name[prefix.len()..];
        let number = digits.trim_start_matches('0');
        (
            prefix,
            (!digits.is_empty()).then_some((number.len(), number)),
        )
    }
    let ((left_prefix, left_number), (right_prefix, right_number)) = (split(left), split(right));
    lower(left_prefix)
        .cmp(lower(right_prefix))
        .then_with(|| left_number.cmp(&right_number))
        .then_with(|| lower(left).cmp(lower(right)))
}

/// The services a push imports whole, in which Studio has only what the
/// engine keeps there.
fn whole_services(
    changes: &EditorChangeSet,
) -> impl Iterator<Item = (&String, &Arc<SettingsBytecode>)> {
    (changes.instance_changes.iter())
        .filter(|change| change.mode == "reconcileService" && change.instances.is_empty())
        .filter_map(|change| {
            changes
                .native_property_documents
                .get_key_value(&change.service)
        })
}

fn is_kept_by_engine(document: &SettingsBytecode, row: usize) -> bool {
    document.instances[row].parent_index.is_none() || is_protected_engine_container(document, row)
}

/// What a review shows of a push.
pub(crate) struct EditorReview {
    pub(crate) change_count: u64,
    pub(crate) rows: Vec<Value>,
    pub(crate) unlisted: Unlisted,
}

/// `panel` tells that all of it may have to be shown in Studio.
pub(crate) fn editor_review_payload(changes: &EditorChangeSet, panel: bool) -> EditorReview {
    let mut brought = HashSet::new();
    let mut arrived = HashMap::new();
    for store in &changes.created.stores {
        let new = NewInstances::of_created(store, changes.created.ids.get(&store.service));
        brought.extend(new.ids());
        for (row, arrival) in new.arrivals(changes.marked_folders.get(new.service)) {
            let id = &*new.document.instances[row].settings_id;
            arrived.insert((new.service, id), arrival);
        }
    }
    let mut whole = whole_services(changes)
        .map(|(service, document)| {
            let new = NewInstances::of_whole(service, document);
            brought.extend(new.ids());
            let arrivals = new.arrivals(changes.marked_folders.get(new.service));
            let told = arrivals.keys().copied().collect::<Vec<_>>();
            let paths = build_editor_instance_paths_for_indices(new.document, new.service, &told);
            (new, arrivals, paths)
        })
        .collect::<Vec<_>>();
    let mut arriving = Vec::new();
    let mut rows = Vec::new();
    let mut row_index_by_key = HashMap::new();
    let mut change_count: u64 = 0;
    // A new instance arrives with its properties; they are part of the one
    // addition, not separate changes to review. A service sent whole names
    // the containers the engine keeps in it, which are no addition.
    let mut added_instances = HashSet::new();
    let removed = (changes.instance_changes.iter())
        .filter(|change| change.mode == "deleteInstances")
        .flat_map(|change| {
            let ids = change.instances.iter();
            ids.map(|instance| (&*change.service, &*instance.settings_id))
        })
        .collect::<HashSet<_>>();
    for change in &changes.instance_changes {
        let kind = match change.mode.as_str() {
            "deleteInstances" => "instanceRemove",
            "replaceInstances" => "instanceReplace",
            "upsertInstances" => "instanceAdd",
            _ => "instanceReconcile",
        };
        for instance in &change.instances {
            let id = (&*change.service, &*instance.settings_id);
            let arrival = (kind != "instanceRemove").then(|| arrived.remove(&id));
            let arrival = arrival.flatten();
            if kind == "instanceAdd" && arrival.is_none() && brought.contains(&id) {
                continue;
            }
            if matches!(kind, "instanceAdd" | "instanceReconcile") {
                added_instances.insert((change.service.clone(), instance.settings_id.clone()));
            }
            if kind == "instanceReconcile"
                && instance.path_segments.len() == 2
                && crate::roblox::services::is_engine_managed_container(
                    &change.service,
                    &instance.class_name,
                )
            {
                continue;
            }
            change_count += 1 + arrival.as_ref().map_or(0, |arrival| arrival.inside);
            let target = EditorReviewTarget {
                service: &change.service,
                settings_id: Some(&instance.settings_id),
                path_segments: &instance.path_segments,
                path_ordinals: &instance.path_ordinals,
                class_name: &instance.class_name,
            };
            let entry = json!({ "kind": kind, "allowDeletes": change.allow_deletes });
            let arrival = match arrival {
                Some(arrival)
                    if arrival.alone
                        && kind == "instanceAdd"
                        && !removed.contains(&id)
                        && instance.previous_path_segments.is_empty() =>
                {
                    arriving.push(Arriving {
                        target,
                        entry,
                        recreate: instance.recreate,
                        arrival,
                    });
                    continue;
                }
                arrival => arrival,
            };
            let row = append_editor_review_entry(&mut rows, &mut row_index_by_key, target, entry);
            if !instance.previous_path_segments.is_empty() {
                row["previousPathSegments"] = json!(instance.previous_path_segments);
                row["previousPathOrdinals"] = json!(instance.previous_path_ordinals);
            }
            if instance.recreate {
                row["recreate"] = json!(true);
            }
            if let Some(arrival) = arrival {
                arrival.tell(row);
            }
        }
    }
    for (new, arrivals, paths) in &mut whole {
        for (row, arrival) in std::mem::take(arrivals) {
            let Some(path) = paths.get(&row) else {
                continue;
            };
            change_count += 1 + arrival.inside;
            let instance = &new.document.instances[row];
            arriving.push(Arriving {
                target: EditorReviewTarget {
                    service: new.service,
                    settings_id: Some(&instance.settings_id),
                    path_segments: &path.path_segments,
                    path_ordinals: &path.path_ordinals,
                    class_name: &instance.class_name,
                },
                entry: json!({ "kind": "instanceAdd", "allowDeletes": false }),
                recreate: true,
                arrival,
            });
        }
    }
    let (listed, unlisted) = take_unlisted(arriving, panel);
    for new in listed {
        new.list(&mut rows, &mut row_index_by_key);
    }
    // What a new instance holds comes with it.
    let is_brought = |service: &str, id: &Option<String>| {
        (id.as_deref()).is_some_and(|id| brought.contains(&(service, id)))
    };
    for change in &changes.source_changes {
        if is_brought(&change.service, &change.settings_id) {
            continue;
        }
        change_count += 1;
        append_editor_review_entry(
            &mut rows,
            &mut row_index_by_key,
            EditorReviewTarget {
                service: &change.service,
                settings_id: change.settings_id.as_deref(),
                path_segments: &change.path_segments,
                path_ordinals: &change.path_ordinals,
                class_name: &change.class_name,
            },
            json!({ "kind": "source", "deleted": change.deleted }),
        );
    }
    for change in &changes.property_changes {
        if is_brought(&change.service, &change.settings_id) {
            continue;
        }
        let named = append_property_review_entries(change, &mut rows, &mut row_index_by_key);
        let arrives = (change.settings_id.as_ref())
            .is_some_and(|id| added_instances.contains(&(change.service.clone(), id.clone())));
        change_count += if arrives { 0 } else { named };
    }
    for patch in &changes.bulk_property_patches {
        change_count += patch.field_count as u64;
        append_bulk_property_review_entries(patch, &mut rows, &mut row_index_by_key);
    }
    EditorReview {
        change_count,
        rows,
        unlisted,
    }
}

fn append_property_review_entries(
    change: &EditorPropertyChange,
    rows: &mut Vec<Value>,
    row_index_by_key: &mut HashMap<String, usize>,
) -> u64 {
    let target = EditorReviewTarget {
        service: &change.service,
        settings_id: change.settings_id.as_deref(),
        path_segments: &change.path_segments,
        path_ordinals: &change.path_ordinals,
        class_name: &change.class_name,
    };
    let values = [
        ("property", &change.properties),
        ("attribute", &change.attributes),
    ];
    let entries = (values.into_iter())
        .flat_map(|(kind, values)| values.iter().map(move |value| (kind, value)))
        .map(|(kind, (name, value))| {
            json!({ "kind": kind, "name": name, "value": editor_review_value(value) })
        });
    let reset = (change.reset_properties.iter())
        .map(|name| json!({ "kind": "property", "name": name, "reset": true }));
    let deleted = (change.deleted_attributes.iter())
        .map(|name| json!({ "kind": "attribute", "name": name, "deleted": true }));
    let mut named = 0;
    for entry in entries.chain(reset).chain(deleted) {
        append_editor_review_entry(rows, row_index_by_key, target, entry);
        named += 1;
    }
    named
}

fn append_bulk_property_review_entries(
    patch: &crate::editor::types::EditorBulkPropertyPatch,
    rows: &mut Vec<Value>,
    row_index_by_key: &mut HashMap<String, usize>,
) {
    let paths = patch.paths();
    for column in &patch.columns {
        let (kind, name) = match column.kind {
            BulkColumnKind::Property => ("property", column.property_name.as_str()),
            BulkColumnKind::Attribute => ("attribute", column.property_name.as_str()),
            BulkColumnKind::AttributesReplace => ("property", "Attributes"),
            BulkColumnKind::Tag => ("property", "Tags"),
            BulkColumnKind::AssertModelScale | BulkColumnKind::AssertModelPivot => continue,
        };
        for (row, &node_id) in column.rows.iter().enumerate() {
            let (path_segments, path_ordinals) = &paths[node_id as usize];
            // Node 0 is the service itself.
            let class_name = node_id
                .checked_sub(1)
                .and_then(|idx| patch.nodes.get(idx as usize))
                .and_then(|node| patch.strings.get(node.class_idx as usize))
                .unwrap_or(&patch.service);
            let target = EditorReviewTarget {
                service: &patch.service,
                settings_id: None,
                class_name,
                path_segments,
                path_ordinals,
            };
            append_editor_review_entry(
                rows,
                row_index_by_key,
                target,
                json!({
                    "kind": kind,
                    "name": name,
                    "value": match (column.kind, column.values.json_at(row)) {
                        (BulkColumnKind::Tag, on) => {
                            let sign = if on == true { "+" } else { "-" };
                            json!(format!("{sign}{}", column.property_name))
                        }
                        (_, value) => editor_review_value(&value),
                    },
                }),
            );
        }
    }
}

fn editor_review_chunks(rows: Vec<Value>, max_bytes: usize) -> Result<Vec<Vec<Value>>> {
    let mut chunks = Vec::new();
    let mut chunk = Vec::new();
    let mut chunk_bytes = 2usize;
    for row in rows {
        let row_bytes = serde_json::to_vec(&row)?.len() + usize::from(!chunk.is_empty());
        if row_bytes + 2 > max_bytes {
            bail!("One editor review row is too large to preview safely");
        }
        if !chunk.is_empty() && chunk_bytes + row_bytes > max_bytes {
            chunks.push(std::mem::take(&mut chunk));
            chunk_bytes = 2;
        }
        chunk_bytes += row_bytes;
        chunk.push(row);
    }
    if !chunk.is_empty() {
        chunks.push(chunk);
    }
    Ok(chunks)
}

/// The project's review threshold (`liveSync.changesThreshold`), when the
/// configuration sets one; the plugin's own setting applies otherwise.
fn configured_changes_threshold(project_root: Option<&Path>) -> Option<u64> {
    let config = crate::project::config::load_merged_config(project_root?).ok()?;
    config.get("liveSync")?.get("changesThreshold")?.as_u64()
}

/// What a push review decided: the push goes ahead, Studio's panel skipped
/// it, or the caller asked for the change list instead of a panel and gets it
/// back to read before pushing again with `--yes`.
pub(crate) enum EditorReviewOutcome {
    Proceed,
    Skipped,
    Held(Map<String, Value>),
}

impl EditorReviewOutcome {
    pub(crate) fn proceeds(&self) -> bool {
        matches!(self, Self::Proceed)
    }
}

/// The answer of a push that Studio's plugin holds for approval: `review` has a
/// line for each instance it would change.
fn held_editor_summary(response: &mut Value) -> Map<String, Value> {
    let mut summary = Map::new();
    summary.insert("ok".to_string(), Value::Bool(false));
    summary.insert("heldForReview".to_string(), Value::Bool(true));
    for (key, field) in [
        ("effectiveChanges", "effectiveCount"),
        ("reviewInstances", "instanceCount"),
        ("reviewThreshold", "threshold"),
        ("review", "lines"),
        ("moreReviewRows", "moreLines"),
    ] {
        let value = response[field].take();
        if !value.is_null() {
            summary.insert(key.to_string(), value);
        }
    }
    summary.insert(
        "next".to_string(),
        Value::String(
            "Not applied: waiting for approval. Explain the changes in `review`, ask the user, then rerun with --yes."
                .to_string(),
        ),
    );
    summary
}

pub(crate) fn editor_review_hold_notice(label: &str, review_id: &str, change_count: u64) -> String {
    format!(
        "[renium] {label} held for review in Studio (id={review_id}, changes={change_count}); `rbx rv apply` or `rbx rv skip` decides, an unanswered review is skipped after 90 s (a protected-write review applies), `--yes` skips the review"
    )
}

fn notify_editor_review_hold(response: &Value, label: &str, change_count: u64) {
    if response.get("required").and_then(Value::as_bool) != Some(true) {
        return;
    }
    let Some(review_id) = response.get("reviewId").and_then(Value::as_str) else {
        return;
    };
    crate::daemon::emit_request_notice(&editor_review_hold_notice(label, review_id, change_count));
}

/// `report` asks Studio only whether the push is over the review threshold:
/// instead of a panel, the caller gets the change list back and decides by
/// pushing again with `--yes`.
pub(crate) fn request_editor_push_review(
    bridge: &BridgeServer,
    changes: &EditorChangeSet,
    project_root: Option<&Path>,
    report: bool,
) -> Result<EditorReviewOutcome> {
    let review = editor_review_payload(changes, !report);
    request_editor_push_review_payload(bridge, review, project_root, report)
        .map(|(outcome, _)| outcome)
}

/// Return the decision and whether Studio required an interactive review.
pub(crate) fn request_editor_push_review_payload(
    bridge: &BridgeServer,
    EditorReview {
        change_count,
        mut rows,
        mut unlisted,
    }: EditorReview,
    project_root: Option<&Path>,
    report: bool,
) -> Result<(EditorReviewOutcome, bool)> {
    if change_count == 0 {
        return Ok((EditorReviewOutcome::Proceed, false));
    }
    if !report {
        rows.append(&mut unlisted.kept);
        unlisted = Unlisted::default();
    }
    let row_count = rows.len();
    let changes_threshold = configured_changes_threshold(project_root);
    if global_log_enabled(5) {
        println!(
            "[renium] review rows: {}",
            serde_json::to_string(&rows).unwrap_or_default()
        );
    }
    let chunks = editor_review_chunks(rows, 1024 * 1024)?;
    let mut response = match if chunks.len() == 1 {
        bridge.call(
            "requestEditorPushReview",
            json!({
                "changeCount": change_count,
                "changesThreshold": changes_threshold,
                "report": report,
                "unlisted": unlisted,
                "rows": chunks.into_iter().next().unwrap_or_default(),
            }),
        )
    } else {
        let upload_id = format!("{}-{change_count}", current_millis());
        bridge.call(
            "beginEditorPushReview",
            json!({
                "uploadId": &upload_id,
                "changeCount": change_count,
                "changesThreshold": changes_threshold,
                "report": report,
                "unlisted": unlisted,
                "rowCount": row_count,
                "totalChunks": chunks.len(),
            }),
        )?;
        let upload_result = (|| -> Result<Value> {
            let transfer_threads = bridge
                .channel_count()
                .saturating_sub(1)
                .max(1)
                .min(chunks.len());
            let request = crate::studio::bridge::RequestBinding::of_this_thread();
            rayon::ThreadPoolBuilder::new()
                .num_threads(transfer_threads)
                .build()
                .context("Failed to initialize editor review transfer workers")?
                .install(|| {
                    chunks
                        .par_iter()
                        .enumerate()
                        .try_for_each(|(index, rows)| -> Result<()> {
                            let _request = request.enter();
                            bridge.call(
                                "appendEditorPushReview",
                                json!({
                                    "uploadId": &upload_id,
                                    "index": index + 1,
                                    "rows": rows,
                                }),
                            )?;
                            Ok(())
                        })
                })?;
            bridge.call("finishEditorPushReview", json!({ "uploadId": &upload_id }))
        })();
        if upload_result.is_err() {
            let _ = bridge.call("cancelEditorPushReview", json!({ "uploadId": &upload_id }));
        }
        upload_result
    } {
        Ok(value) => value,
        Err(err) => {
            return Err(err.context("Editor push review is unavailable"));
        }
    };
    if report {
        let outcome = if response["required"] == true {
            EditorReviewOutcome::Held(held_editor_summary(&mut response))
        } else {
            EditorReviewOutcome::Proceed
        };
        return Ok((outcome, false));
    }
    let shown = response.get("required").and_then(Value::as_bool) == Some(true);
    notify_editor_review_hold(&response, "editor push", change_count);
    Ok((
        if wait_for_editor_review_decision(bridge, response, change_count, "editor push")? {
            EditorReviewOutcome::Proceed
        } else {
            EditorReviewOutcome::Skipped
        },
        shown,
    ))
}

pub(crate) fn snapshot_replacement_runtime<'a>(
    previous: Option<&str>,
    receipt: &'a Value,
) -> Result<&'a str> {
    receipt["reopenedRuntimeId"]
        .as_str()
        .filter(|id| {
            !id.is_empty()
                && receipt["ok"] == true
                && previous.is_some()
                && previous == receipt["previousRuntimeId"].as_str()
                && Some(*id) != previous
        })
        .context("Protected snapshot did not identify its replacement Studio runtime")
}

pub(crate) fn request_protected_write_review(
    bridge: &BridgeServer,
    rows: &[Value],
) -> Result<bool> {
    if rows.is_empty() {
        return Ok(true);
    }
    let response = bridge
        .call("requestProtectedWriteReview", json!({ "rows": rows }))
        .context("Protected property review is unavailable")?;
    notify_editor_review_hold(&response, "protected property fallback", rows.len() as u64);
    wait_for_editor_review_decision(
        bridge,
        response,
        rows.len() as u64,
        "protected property fallback",
    )
}

pub(crate) fn protected_write_matches_previous(row: &Value) -> bool {
    if row.get("oldValueKnown").and_then(Value::as_bool) != Some(true) {
        return false;
    }
    let old_value_missing = row.get("oldValueMissing").and_then(Value::as_bool) == Some(true);
    if row.get("deleted").and_then(Value::as_bool) == Some(true) {
        return old_value_missing;
    }
    !old_value_missing
        && row
            .get("oldValue")
            .zip(row.get("value"))
            .is_some_and(|(previous, requested)| {
                previous == requested || protected_enum_values_equal(previous, requested)
            })
}

fn protected_enum_values_equal(previous: &Value, requested: &Value) -> bool {
    let Some(previous) = previous.as_object() else {
        return false;
    };
    let Some(requested) = requested.as_object() else {
        return false;
    };
    if previous.get("_type").and_then(Value::as_str) != Some("EnumItem")
        || requested.get("_type").and_then(Value::as_str) != Some("EnumItem")
    {
        return false;
    }
    let previous_type = previous.get("enumType").and_then(Value::as_str);
    let requested_type = requested.get("enumType").and_then(Value::as_str);
    if previous_type.is_some() && requested_type.is_some() && previous_type != requested_type {
        return false;
    }
    match (
        previous.get("name").and_then(Value::as_str),
        requested.get("name").and_then(Value::as_str),
    ) {
        (Some(previous), Some(requested)) => previous == requested,
        _ => previous
            .get("value")
            .zip(requested.get("value"))
            .is_some_and(|(previous, requested)| previous == requested),
    }
}

#[cfg(test)]
pub(crate) fn protected_write_rows_with_previous_values(
    path: &Path,
    rows: &[Value],
) -> Result<Vec<Value>> {
    ProtectedPlaceCache::default().enrich(path, rows)
}

/// One push owns this cache. File changes invalidate it before any values are
/// reused for approval or transaction planning.
#[derive(Default)]
pub(crate) struct ProtectedPlaceCache {
    loaded: Option<(PathBuf, u64, std::time::SystemTime, rbx_dom_weak::WeakDom)>,
    #[cfg(test)]
    pub(crate) reads: usize,
}

impl ProtectedPlaceCache {
    pub(crate) fn enrich(&mut self, path: &Path, rows: &[Value]) -> Result<Vec<Value>> {
        let metadata = std::fs::metadata(path)?;
        let stamp = (metadata.len(), metadata.modified()?);
        if !self
            .loaded
            .as_ref()
            .is_some_and(|(cached, len, modified, _)| cached == path && (*len, *modified) == stamp)
        {
            let dom = RbxPlaceFormat::from_path(path)?.read(path)?;
            let after = std::fs::metadata(path)?;
            anyhow::ensure!(
                (after.len(), after.modified()?) == stamp,
                "Local place changed while protected values were read; retry the push"
            );
            self.loaded = Some((path.into(), stamp.0, stamp.1, dom));
            #[cfg(test)]
            {
                self.reads += 1;
            }
        }
        protected_write_rows_from_dom(&self.loaded.as_ref().unwrap().3, rows)
    }
}

fn protected_write_rows_from_dom(
    dom: &rbx_dom_weak::WeakDom,
    rows: &[Value],
) -> Result<Vec<Value>> {
    let database = rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
    let refs = rbx_dom_path_import_refs(dom, true);
    let attributes_key = rbx_dom_weak::Ustr::from("Attributes");
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let mut row = row.clone();
        let Some(object) = row.as_object_mut() else {
            out.push(row);
            continue;
        };
        object.remove("oldValue");
        object.remove("oldValueMissing");
        let path_segments = json_string_array(object.get("pathSegments"));
        let path_ordinals = json_usize_array(object.get("pathOrdinals"));
        let Some(name) = object
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            out.push(row);
            continue;
        };
        let Ok(referent) = rbx_dom_instance_by_path_unique(dom, &path_segments, &path_ordinals)
        else {
            out.push(row);
            continue;
        };
        let Some(instance) = dom.get_by_ref(referent) else {
            out.push(row);
            continue;
        };
        let kind = object
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("property");
        let previous = if kind == "attribute" {
            instance
                .properties
                .get(&attributes_key)
                .and_then(|value| match value {
                    RbxVariant::Attributes(attributes) => attributes.get(name.as_str()),
                    _ => None,
                })
                .and_then(|value| rbx_variant_to_settings_json(value, None, database, &refs))
        } else {
            let class_name = instance.class.as_str();
            let descriptor = rbx_model_property_descriptor(database, class_name, &name);
            let logical = rbx_logical_property_name(database, class_name, &name);
            let find_value = |property_name: &str| {
                instance
                    .properties
                    .get(&rbx_dom_weak::Ustr::from(property_name))
                    .or_else(|| {
                        database
                            .classes
                            .get(class_name)
                            .and_then(|class| database.find_default_property(class, property_name))
                    })
            };
            let mut value = find_value(logical.unwrap_or(&name));
            let mut value_descriptor = descriptor;
            if value.is_none()
                && let Some(RbxPropertyDescriptor {
                    kind:
                        RbxPropertyKind::Canonical {
                            serialization: RbxPropertySerialization::Migrate(migration),
                        },
                    ..
                }) = descriptor
            {
                for migrated_name in migration.new_property_names() {
                    if let Some(migrated_value) = find_value(migrated_name) {
                        value = Some(migrated_value);
                        value_descriptor =
                            rbx_model_property_descriptor(database, class_name, migrated_name);
                        break;
                    }
                }
            }
            value.and_then(|value| {
                rbx_variant_to_settings_json(value, value_descriptor, database, &refs)
            })
        };
        object.insert("oldValueKnown".to_string(), Value::Bool(true));
        if let Some(previous) = previous {
            object.insert("oldValue".to_string(), previous);
        } else {
            object.insert("oldValueMissing".to_string(), Value::Bool(true));
        }
        out.push(row);
    }
    Ok(out)
}

fn is_material_service_root_write(row: &Value) -> bool {
    row["service"] == MATERIAL_SERVICE_CLASS
        && row["className"] == MATERIAL_SERVICE_CLASS
        && row["pathSegments"]
            .as_array()
            .is_some_and(|path| path.len() == 1 && path[0] == MATERIAL_SERVICE_CLASS)
        && row.get("pathOrdinals").is_none_or(|ordinals| {
            ordinals
                .as_array()
                .is_some_and(|items| items.is_empty() || items.len() == 1 && items[0] == 1)
        })
        && row.get("kind").is_none_or(|kind| kind == "property")
        && row["name"].is_string()
}

fn enrich_material_service_root_writes(rows: &mut [Value], values: &Map<String, Value>) {
    for row in rows
        .iter_mut()
        .filter(|row| is_material_service_root_write(row))
    {
        let object = row.as_object_mut().expect("root write was validated");
        let previous = values.get(object["name"].as_str().expect("name was validated"));
        object.remove("oldValue");
        object.remove("oldValueMissing");
        object.insert("oldValueKnown".to_string(), Value::Bool(true));
        if let Some(value) = previous {
            object.insert("oldValue".to_string(), value.clone());
        } else {
            object.insert("oldValueMissing".to_string(), Value::Bool(true));
        }
    }
}

pub(crate) fn protected_root_write_rows_with_live_values(
    bridge: &BridgeServer,
    mut rows: Vec<Value>,
) -> std::result::Result<Vec<Value>, Vec<Value>> {
    if rows.is_empty() {
        return Ok(rows);
    }
    if !rows.iter().any(is_material_service_root_write) {
        return Err(rows);
    }
    let Ok(database) = rbx_reflection_database::get() else {
        return Err(rows);
    };
    let serialized_values =
        match read_live_service_root_property_values(bridge, MATERIAL_SERVICE_CLASS, database) {
            Ok(values) => values,
            Err(error) => {
                if crate::app::output::global_log_enabled(5) {
                    eprintln!("[renium] MaterialService root read failed: {error:#}");
                }
                return Err(rows);
            }
        };
    let mut values = Map::new();
    merge_live_service_root_property_values(
        MATERIAL_SERVICE_CLASS,
        &mut values,
        &serialized_values,
        database,
    );
    enrich_material_service_root_writes(&mut rows, &values);
    Ok(rows)
}

pub(crate) fn studio_pid_for_bridge(bridge: &BridgeServer) -> Result<u32> {
    #[cfg(not(target_os = "macos"))]
    let target = BridgeTarget::Main;
    #[cfg(target_os = "macos")]
    let target = BridgeTarget::Edit;
    bridge.studio_pid_for_selector(target, None)
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn studio_title_for_bridge(_bridge: &BridgeServer, pid: u32) -> Result<String> {
    crate::studio::native::serializer::target_name(pid, "")
}

#[cfg(target_os = "macos")]
pub(crate) fn studio_title_for_bridge(bridge: &BridgeServer, _pid: u32) -> Result<String> {
    Ok(bridge
        .cached_bridge_info_for_target(BridgeTarget::Edit)?
        .place_name
        .clone())
}

#[cfg(windows)]
pub(crate) fn local_place_path_from_studio_title(title: &str) -> Option<PathBuf> {
    // An open script tab appends " - <Script>" to the document in the title;
    // the longest prefix that is an absolute place path is the document.
    crate::automation::context::studio_title_documents(title)
        .into_iter()
        .find_map(|value| {
            let path = PathBuf::from(value.trim_end_matches('*').trim_end());
            let extension = path.extension()?.to_str()?.to_ascii_lowercase();
            (path.is_absolute() && matches!(extension.as_str(), "rbxl" | "rbxlx")).then_some(path)
        })
}

pub(crate) fn local_place_path_for_bridge(bridge: &BridgeServer) -> Option<PathBuf> {
    let pid = studio_pid_for_bridge(bridge).ok()?;
    local_place_path_for_pid(pid)
}

#[cfg(windows)]
pub(crate) fn local_place_path_for_pid(pid: u32) -> Option<PathBuf> {
    let title = input_inject::studio_window_title(pid).ok()?;
    local_place_path_from_studio_title(&title)
}

#[cfg(target_os = "macos")]
pub(crate) fn local_place_path_for_pid(pid: u32) -> Option<PathBuf> {
    let path = match crate::studio::headless::of(pid) {
        Some(session) => session.place()?.file,
        None => input_inject::studio_document_path(pid).ok(),
    };
    path.filter(|path| {
        path.extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "rbxl" | "rbxlx"))
    })
}

#[cfg(target_os = "linux")]
pub(crate) fn local_place_path_for_pid(pid: u32) -> Option<PathBuf> {
    workflows::vinegar::place_file(pid)
}

pub(crate) fn local_place_path_for_runtime(
    bridge: &BridgeServer,
    runtime_id: &str,
) -> Option<PathBuf> {
    let pid = bridge
        .studio_pid_for_runtime(BridgeTarget::Edit, runtime_id)
        .ok()?;
    local_place_path_for_pid(pid)
}

pub(crate) fn patch_place_protected_writes(path: &Path, rows: &[Value]) -> Result<usize> {
    let format = RbxPlaceFormat::from_path(path)?;
    let mut dom = format.read(path)?;
    let database = rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
    let refs = BytecodeModelExportRefs::default();
    let mut applied = 0usize;
    for row in rows {
        let path_segments = json_string_array(row.get("pathSegments"));
        let path_ordinals = json_usize_array(row.get("pathOrdinals"));
        let name = row
            .get("name")
            .and_then(Value::as_str)
            .context("Protected write is missing its name")?;
        let referent = rbx_dom_instance_by_path_unique(&dom, &path_segments, &path_ordinals)?;
        let kind = row
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("property");
        let deleted = row.get("deleted").and_then(Value::as_bool) == Some(true);
        let value = row.get("value");
        if deleted && kind != "attribute" {
            bail!("Only protected attributes can be deleted");
        }
        if kind == "attribute" {
            let instance = dom
                .get_by_ref_mut(referent)
                .context("Protected write target disappeared")?;
            let attributes_key = rbx_dom_weak::Ustr::from("Attributes");
            let mut attributes = instance
                .properties
                .get(&attributes_key)
                .and_then(|value| match value {
                    RbxVariant::Attributes(attributes) => Some(attributes.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            if deleted {
                attributes.remove(name);
            } else {
                let variant = json_to_rbx_attribute_variant(
                    value.context("Protected write is missing its value")?,
                    database,
                    &refs,
                )
                .with_context(|| format!("Could not encode protected attribute {name}"))?;
                attributes.insert(name.to_string(), variant);
            }
            instance
                .properties
                .insert(attributes_key, RbxVariant::Attributes(attributes));
        } else {
            let class_name = dom
                .get_by_ref(referent)
                .map(|instance| instance.class.to_string())
                .context("Protected write target disappeared")?;
            let descriptor = rbx_model_property_descriptor(database, &class_name, name);
            let legacy_variant = json_to_rbx_property_variant(
                value.context("Protected write is missing its value")?,
                descriptor,
                database,
                &refs,
            )
            .with_context(|| format!("Could not encode protected property {name}"))?;
            let mut serialized_name = descriptor.map_or(name, |value| value.name);
            let mut variant = legacy_variant;
            if let Some(RbxPropertyDescriptor {
                kind:
                    RbxPropertyKind::Canonical {
                        serialization: RbxPropertySerialization::Migrate(migration),
                    },
                ..
            }) = descriptor
                && let [migrated_name] = migration.new_property_names()
            {
                variant = migration.perform(&variant).with_context(|| {
                    format!("Could not migrate protected property {name} to {migrated_name}")
                })?;
                serialized_name = migrated_name;
            }
            let instance = dom
                .get_by_ref_mut(referent)
                .context("Protected write target disappeared")?;
            if serialized_name != name {
                instance.properties.remove(&rbx_dom_weak::Ustr::from(name));
            }
            instance.properties.insert(serialized_name.into(), variant);
        }
        applied += 1;
    }
    let top_level_refs = rbx_model_top_level_refs(&dom);
    crate::rbx::encode::finish_place_dom(&mut dom);
    format.write(path, &dom, &top_level_refs)?;
    Ok(applied)
}

/// How long a Studio that opens its place again gets to connect, for a command
/// that waits `asked` for an open one: a busy computer needs over 20 s.
fn reopen_seconds(asked: f64) -> f64 {
    asked.max(90.0)
}

#[cfg(test)]
#[test]
fn a_studio_that_opens_again_gets_longer_than_an_open_one() {
    for (asked, seconds) in [(0.0, 90.0), (20.0, 90.0), (300.0, 300.0)] {
        assert_eq!(reopen_seconds(asked), seconds);
    }
}

/// Only the Workspace has the camera of whoever edits; the one of a
/// ViewportFrame belongs to the game.
#[cfg(test)]
#[test]
fn the_camera_of_a_viewport_is_no_view_of_the_editor() {
    let database = rbx_reflection_database::get().unwrap();
    for (class_name, is_managed) in [("Workspace", true), ("ViewportFrame", false)] {
        assert_eq!(
            is_engine_managed_editor_property(class_name, "CurrentCamera", database),
            is_managed,
            "{class_name}"
        );
    }
}

#[cfg(all(test, not(target_os = "linux")))]
#[test]
fn the_place_file_of_a_studio_without_a_window_is_known_by_its_process() {
    use crate::tests::support;
    if !support::runs_for_a_new_user(
        "editor::review::the_place_file_of_a_studio_without_a_window_is_known_by_its_process",
    ) {
        return;
    }
    let sessions = crate::app::update::user_data_dir()
        .unwrap()
        .join("headless");
    fs::create_dir_all(&sessions).unwrap();
    let pid = std::process::id();
    let session = json!({"port": 1, "token": "secret", "pid": pid});
    let opens = |place: Value| {
        fs::write(sessions.join("1-1.place"), place.to_string()).unwrap();
        fs::write(sessions.join("1-1.json"), session.to_string()).unwrap();
        local_place_path_for_pid(pid)
    };
    let file = sessions.join("Shop - Old.rbxlx");
    assert_eq!(opens(json!({ "file": file })), Some(file));
    assert_eq!(opens(json!({"gameId": 2, "placeId": 1})), None);
}

fn wait_for_reopened_local_studio(
    bridge: &BridgeServer,
    place: &Path,
    previous_runtime_id: &str,
    wait_seconds: f64,
) -> Result<String> {
    let expected_path = fs::canonicalize(place).unwrap_or_else(|_| place.to_path_buf());
    let required_channels = bridge.expected_channel_count();
    let deadline = Instant::now() + Duration::from_secs_f64(wait_seconds.max(1.0));
    loop {
        for client in bridge.list_bridge_clients() {
            if client.get("role").and_then(Value::as_str) != Some("edit")
                || client.get("channels").and_then(Value::as_u64).unwrap_or(0)
                    < required_channels as u64
            {
                continue;
            }
            let Some(runtime_id) = client.get("runtimeId").and_then(Value::as_str) else {
                continue;
            };
            if runtime_id == previous_runtime_id {
                continue;
            }
            let Ok(pid) = bridge.studio_pid_for_runtime(BridgeTarget::Edit, runtime_id) else {
                continue;
            };
            let Some(candidate_path) = local_place_path_for_pid(pid) else {
                continue;
            };
            let candidate_path = fs::canonicalize(&candidate_path).unwrap_or(candidate_path);
            if candidate_path == expected_path {
                return Ok(runtime_id.to_string());
            }
        }
        if Instant::now() >= deadline {
            bail!(
                "Studio reopened {} but its replacement Renium runtime did not connect within {:.1}s",
                place.display(),
                wait_seconds.max(1.0)
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn protected_write_place_path(pid: u32, rows: &[Value]) -> Result<PathBuf> {
    local_place_path_for_pid(pid).with_context(|| {
        format!(
            "Protected property writes require a local place file; the published Studio place was not changed: {}",
            serde_json::to_string(rows).unwrap_or_default()
        )
    })
}

pub(crate) fn apply_protected_writes_offline(
    bridge: &BridgeServer,
    args: &PushEditorChangesArgs,
    rows: &[Value],
    finish_transaction: impl FnOnce() -> Result<()>,
) -> Result<Value> {
    let previous_runtime_id = bridge
        .cached_bridge_info_for_target(BridgeTarget::Edit)?
        .runtime_id
        .clone();
    let pid = studio_pid_for_bridge(bridge)?;
    let opener = renium::opener(Kind::of(pid))?;
    let original_path = protected_write_place_path(pid, rows)?;
    let extension = original_path
        .extension()
        .and_then(|value| value.to_str())
        .filter(|value| matches!(value.to_ascii_lowercase().as_str(), "rbxl" | "rbxlx"))
        .unwrap_or("rbxl");
    let snapshot_name = format!(
        ".renium-protected-{}-{}.{}",
        pid,
        current_millis(),
        extension
    );
    let folder = original_path.parent().context("A place has a folder")?;
    let folder = crate::system::files::temp_folder(folder);
    let snapshot = folder.join(snapshot_name);
    let exported_instances =
        match write_live_editor_place_snapshot(bridge, args, &snapshot, Some(&original_path)) {
            Ok(count) => count,
            Err(error) => {
                let _ = fs::remove_file(&snapshot);
                return Err(error);
            }
        };
    let applied = match patch_place_protected_writes(&snapshot, rows) {
        Ok(applied) => applied,
        Err(error) => {
            let _ = fs::remove_file(&snapshot);
            return Err(error);
        }
    };
    if let Err(error) = finish_transaction() {
        let _ = fs::remove_file(&snapshot);
        return Err(error)
            .context("Studio changed before its protected snapshot could be published");
    }
    let file_name = original_path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("place.rbxl");
    let backup = folder.join(format!(
        ".{file_name}.renium-backup-{}-{}",
        pid,
        current_millis()
    ));
    let mut receipt = json!({
        "ok": true, "committed": true, "applied": 0, "preparedWrites": applied,
        "exportedInstances": exported_instances, "reopenedPath": original_path,
        "previousRuntimeId": previous_runtime_id, "localFile": true,
        "cloudSaved": false, "snapshotPath": snapshot,
        "backupPath": backup, "published": false,
    });
    let result = (|| -> Result<()> {
        receipt["phase"] = json!("closing Studio");
        crate::studio::automation::end_studio(pid)?;
        receipt["phase"] = json!("preserving the previous place file");
        fs::hard_link(&original_path, &backup)
            .or_else(|_| fs::copy(&original_path, &backup).map(drop))?;
        receipt["phase"] = json!("publishing the committed snapshot");
        let was_readonly = fs::metadata(&original_path)?.permissions().readonly();
        crate::system::files::replace_file(&snapshot, &original_path, was_readonly)?;
        receipt["published"] = json!(true);
        receipt["applied"] = json!(applied);
        receipt["phase"] = json!("reopening Studio");
        workflows::open_with(opener, &workflows::file_target(&original_path))
            .with_context(|| format!("Failed to reopen Studio with {}", original_path.display()))?;
        receipt["phase"] = json!("waiting for the replacement Studio connection");
        receipt["reopenedRuntimeId"] = json!(wait_for_reopened_local_studio(
            bridge,
            &original_path,
            &previous_runtime_id,
            reopen_seconds(args.bridge.wait_seconds),
        )?);
        if let Err(error) = fs::remove_file(&backup) {
            receipt["cleanupWarning"] =
                json!(format!("Backup retained at {}: {error}", backup.display()));
        }
        receipt.as_object_mut().unwrap().remove("phase");
        Ok(())
    })();
    if let Err(error) = result {
        receipt["recoveryPending"] = json!(true);
        receipt["error"] = json!(format!("{error:#}"));
        let recovery = if receipt["published"] == true {
            &original_path
        } else {
            &snapshot
        };
        receipt["nextStep"] = json!(offline_recovery_advice(
            receipt["phase"].as_str().unwrap_or_default(),
            pid,
            recovery,
            &backup,
        ));
    }
    Ok(receipt)
}

fn offline_recovery_advice(phase: &str, pid: u32, recovery: &Path, backup: &Path) -> String {
    let close = if phase == "closing Studio" {
        format!(
            "Studio process {pid} could not be closed and may still contain the committed changes. Close that selected Studio before reopening the recovery snapshot. "
        )
    } else {
        String::new()
    };
    format!(
        "The Studio transaction committed. Keep the project files. {close}Recover the snapshot at {} with rbx so \"{}\" before retrying the push. The previous place is retained at {} if the backup step completed.",
        recovery.display(),
        recovery.display(),
        backup.display()
    )
}

#[test]
fn protected_place_cache_reuses_only_the_same_file_size_and_time() -> Result<()> {
    let root = crate::tests::support::temp_dir("protected-place-cache");
    let _cleanup = crate::system::files::OnDrop::new(|| {
        let _ = std::fs::remove_dir_all(&root);
    });
    let path = root.join("place.rbxlx");
    let xml = r#"<roblox version="4"><Item class="Part" referent="part"><Properties><string name="Name">Part</string><bool name="Anchored">false</bool></Properties></Item></roblox>"#;
    std::fs::write(&path, xml)?;
    let rows = [json!({"pathSegments":["Part"],"name":"Anchored","value":true})];
    let mut cache = ProtectedPlaceCache::default();
    assert_eq!(cache.enrich(&path, &rows)?[0]["oldValue"], false);
    assert_eq!(cache.enrich(&path, &rows)?[0]["oldValue"], false);
    assert_eq!(cache.reads, 1);
    let modified = std::fs::metadata(&path)?.modified()?;
    std::fs::write(&path, xml.replace("false", "true"))?;
    std::fs::File::options()
        .write(true)
        .open(&path)?
        .set_modified(modified)?;
    assert_eq!(cache.enrich(&path, &rows)?[0]["oldValue"], true);
    assert_eq!(cache.reads, 2);
    std::fs::File::options()
        .write(true)
        .open(&path)?
        .set_modified(modified + std::time::Duration::from_secs(10))?;
    cache.enrich(&path, &rows)?;
    assert_eq!(cache.reads, 3);
    Ok(())
}

#[cfg(test)]
mod root_write_evidence_tests {
    use super::*;

    #[test]
    fn root_snapshot_does_not_fabricate_evidence_for_other_targets() {
        let root = json!({"service":"MaterialService","className":"MaterialService","pathSegments":["MaterialService"],"pathOrdinals":[1],"name":"Use2022Materials","oldValue":false,"oldValueMissing":true});
        let mut rows = vec![
            root.clone(),
            json!({"service":"Workspace","className":"SurfaceAppearance","pathSegments":["Workspace","Mesh","SurfaceAppearance"],"name":"TexturePack","oldValueKnown":false}),
        ];
        for (key, value) in [
            ("service", json!("Workspace")),
            ("className", json!("Folder")),
            ("pathSegments", json!(["MaterialService", "Child"])),
            ("pathOrdinals", json!([2])),
            ("kind", json!("attribute")),
        ] {
            let mut other = root.clone();
            other[key] = value;
            rows.push(other);
        }
        let others = rows[1..].to_vec();
        let values = Map::from_iter([("Use2022Materials".into(), json!(true))]);
        enrich_material_service_root_writes(&mut rows, &values);
        assert_eq!(rows[0]["oldValue"], true);
        assert_eq!(rows[0]["oldValueKnown"], true);
        assert!(rows[0].get("oldValueMissing").is_none());
        assert_eq!(&rows[1..], others);
        enrich_material_service_root_writes(&mut rows, &Map::new());
        assert!(rows[0].get("oldValue").is_none());
        assert_eq!(rows[0]["oldValueMissing"], true);
        assert_eq!(&rows[1..], others);
    }
}

#[cfg(test)]
mod unsupported_property_tests {
    use super::*;

    #[test]
    fn fields_without_a_plugin_api_or_native_setter_are_unsupported() {
        let database = rbx_reflection_database::get().unwrap();
        for (class_name, name) in [
            ("Lighting", "Technology"),
            ("Workspace", "PhysicsSteppingMethod"),
            ("SoundService", "VolumetricAudio"),
            ("ServerScriptService", "LoadStringEnabled"),
            ("Path2D", "Transparency"),
        ] {
            assert!(
                plugin_cannot_write_property(database, class_name, name),
                "{class_name}.{name}"
            );
        }
        for (class_name, name) in [
            ("Workspace", "StreamingMinRadius"),
            ("Workspace", "StreamingTargetRadius"),
            ("Workspace", "CollisionGroupData"),
            ("Players", "BanningEnabled"),
            ("Terrain", "GrassLength"),
            ("AudioEmitter", "DistanceAttenuation"),
            ("AudioListener", "AngleAttenuation"),
            ("MaterialService", "AsphaltName"),
            ("MaterialService", "Use2022Materials"),
            ("SurfaceAppearance", "TexturePack"),
            ("MeshPart", "MeshId"),
            ("Terrain", "SmoothGrid"),
            ("Lighting", "LightingStyle"),
            ("Model", "Scale"),
            ("Part", "Anchored"),
            ("Part", "Tags"),
        ] {
            assert!(
                !plugin_cannot_write_property(database, class_name, name),
                "{class_name}.{name}"
            );
        }
        let plugin = include_str!("../../../plugin_ws_bridge/BridgeQuietValues.module.luau");
        let (_, packed) = plugin.split_once("local PACKED").unwrap();
        let (_, packed) = packed.split_once(" = {\n").unwrap();
        let rows = packed.lines().take_while(|line| *line != "}");
        let rows = rows.map(|line| line.trim().split_once(" = { ").unwrap());
        let mut known = 0;
        for (class_name, names) in rows {
            let names = names.trim_end_matches(" },").split(", ");
            for name in names.map(|name| name.trim_end_matches(" = true")) {
                assert!(
                    !plugin_cannot_write_property(database, class_name, name)
                        && !is_engine_managed_editor_property(class_name, name, database),
                    "{class_name}.{name} goes to the plugin"
                );
                known += usize::from(rbx_property_descriptor(database, class_name, name).is_some());
            }
        }
        assert_eq!(known, 10, "each is a property that is saved");
    }
}

#[cfg(test)]
mod review_threshold_tests {
    use super::*;

    #[test]
    fn a_held_change_fails_its_command_and_waits_for_approval() {
        use crate::app::output::{CaptureMode, ReportedFailure, capture_output};

        let mut answer =
            json!({ "threshold": 5, "effectiveCount": 6, "lines": ["+ Workspace.Car Model"] });
        let held = held_editor_summary(&mut answer);
        let direct = crate::editor::sync::direct_editor_summary(&held);
        for summary in [held, direct] {
            assert_eq!(summary["ok"], false);
            assert_eq!(summary["heldForReview"], true);
            assert_eq!(summary["review"], json!(["+ Workspace.Car Model"]));
            assert_eq!(summary["effectiveChanges"], 6);
            let next = summary["next"].as_str().unwrap();
            assert!(next.starts_with("Not applied: waiting for approval."));
            let (printed, ..) = capture_output(CaptureMode::Structured, || {
                crate::app::output::print_json_result(&Value::Object(summary.clone()), false)
            });
            assert!(printed.unwrap_err().is::<ReportedFailure>());
        }
    }

    #[test]
    fn a_bulk_change_is_reviewed_with_its_values() {
        use crate::editor::types::{
            BulkPropertyColumn, BulkPropertyValues, BulkTreeNode, EditorBulkPropertyPatch,
        };

        let row_column = |row, kind, name: &str, values| BulkPropertyColumn {
            kind,
            property_name: name.into(),
            rows: vec![row],
            values,
        };
        let column = |kind, name: &str, values| row_column(1, kind, name, values);
        let changes = EditorChangeSet {
            bulk_property_patches: vec![EditorBulkPropertyPatch {
                service: "Workspace".into(),
                strings: vec!["Wall".into(), "Part".into()],
                nodes: vec![BulkTreeNode {
                    parent: 0,
                    name_idx: 0,
                    ordinal: 2,
                    class_idx: 1,
                }],
                columns: vec![
                    column(
                        BulkColumnKind::Property,
                        "CastShadow",
                        BulkPropertyValues::BoolConst(false),
                    ),
                    column(
                        BulkColumnKind::Attribute,
                        "Level",
                        BulkPropertyValues::F64(vec![3.]),
                    ),
                    column(
                        BulkColumnKind::Tag,
                        "Old",
                        BulkPropertyValues::BoolConst(false),
                    ),
                    row_column(
                        0,
                        BulkColumnKind::Property,
                        "Gravity",
                        BulkPropertyValues::F64(vec![90.]),
                    ),
                ],
                field_count: 4,
                instance_count: 2,
                expected_terrain_digest: None,
                return_old_values: false,
                package_targets: Vec::new(),
                other_ids: false,
            }],
            ..Default::default()
        };
        let EditorReview {
            change_count: count,
            rows,
            ..
        } = editor_review_payload(&changes, false);
        assert_eq!((count, rows.len()), (4, 2));
        assert_eq!(rows[1]["pathSegments"], json!(["Workspace"]));
        assert_eq!(rows[1]["className"], "Workspace");
        assert_eq!(rows[0]["pathOrdinals"], json!([1, 2]));
        assert_eq!(
            rows[0]["entries"],
            json!([
                { "kind": "property", "name": "CastShadow", "value": false },
                { "kind": "attribute", "name": "Level", "value": 3.0 },
                { "kind": "property", "name": "Tags", "value": "-Old" },
            ])
        );
    }

    #[test]
    fn a_new_instance_tells_how_many_come_in_it() {
        use crate::editor::types::{
            CreatedStore, CreatedStores, EditorInstanceChange, EditorInstanceDescriptor,
            EditorSourceChange,
        };
        use crate::tests::support::{settings_document, settings_instance};

        let document = settings_document(vec![
            settings_instance("Workspace", "Workspace", "Workspace", None),
            settings_instance("old", "Old", "Part", Some(0)),
            settings_instance("map", "Map", "Folder", Some(0)),
            settings_instance("car", "Car", "Model", Some(2)),
            settings_instance("hood", "Hood", "Part", Some(3)),
            settings_instance("drive", "Drive", "Script", Some(3)),
            settings_instance("code", "Code", "Folder", Some(0)),
            settings_instance("main", "Main", "ModuleScript", Some(6)),
        ]);
        let empty = settings_document(vec![
            settings_instance("ServerStorage", "ServerStorage", "ServerStorage", None),
            settings_instance("a", "Tower", "Model", Some(0)),
            settings_instance("b", "Tower", "Model", Some(0)),
            settings_instance("c", "Roof", "Part", Some(2)),
        ]);
        let ids = ["map", "car", "hood", "drive", "code", "main"];
        let row = |id: &str| EditorInstanceDescriptor {
            settings_id: id.into(),
            path_segments: vec!["Workspace".into(), id.into()],
            class_name: "Folder".into(),
            ..Default::default()
        };
        let mut changes = EditorChangeSet {
            instance_changes: vec![
                EditorInstanceChange {
                    service: "Workspace".into(),
                    mode: "upsertInstances".into(),
                    instances: ["old", "map", "code"].map(row).into(),
                    allow_deletes: false,
                    preserve_instances: Vec::new(),
                },
                EditorInstanceChange {
                    service: "ServerStorage".into(),
                    mode: "reconcileService".into(),
                    instances: Vec::new(),
                    allow_deletes: true,
                    preserve_instances: Vec::new(),
                },
            ],
            source_changes: vec![EditorSourceChange {
                service: "Workspace".into(),
                settings_id: Some("drive".into()),
                path_segments: ["Workspace", "Map", "Car", "Drive"]
                    .map(String::from)
                    .into(),
                path_ordinals: Vec::new(),
                class_name: "Script".into(),
                source: Some("return 1".into()),
                deleted: false,
            }],
            native_property_documents: [("ServerStorage".into(), Arc::new(empty))].into(),
            created: CreatedStores {
                ids: Arc::new([("Workspace".into(), ids.map(String::from).into())].into()),
                stores: vec![CreatedStore {
                    service: "Workspace".into(),
                    document: Arc::new(document),
                    untold: Vec::new(),
                    below: vec![false, false, false, true, true, true, false, true],
                }],
                ..Default::default()
            },
            ..Default::default()
        };
        let EditorReview {
            change_count: count,
            rows,
            ..
        } = editor_review_payload(&changes, false);
        assert_eq!(count, 10);
        let told = rows.iter().map(|row| (&row["inside"], &row["counted"]));
        let told = told.collect::<Vec<_>>();
        assert_eq!(
            json!(told),
            json!([[null, null], [0, 1], [1, 2], [3, 2], [1, 0]])
        );
        assert_eq!(rows[2]["pathOrdinals"], json!([1, 2]));
        changes.marked_folders = [("Workspace".into(), ["code".into()].into())].into();
        assert_eq!(editor_review_payload(&changes, false).rows[3]["counted"], 1);
    }

    #[test]
    fn a_review_lists_the_first_of_many_new_instances() {
        use crate::editor::types::{EditorInstanceChange, EditorPropertyChange};
        use crate::tests::support::{settings_document, settings_instance};

        let mut rows = vec![settings_instance(
            "root",
            "ServerStorage",
            "ServerStorage",
            None,
        )];
        for index in (0..100).rev() {
            let name = |letter: &str| format!("{letter}{index}");
            rows.push(settings_instance(name("p"), name("P"), "Model", Some(0)));
            let model = rows.len() - 1;
            rows.push(settings_instance(name("in"), "In", "Part", Some(model)));
            rows.push(settings_instance(
                name("s"),
                name("Main"),
                "Script",
                Some(0),
            ));
        }
        let changes = EditorChangeSet {
            instance_changes: vec![EditorInstanceChange {
                service: "ServerStorage".into(),
                mode: "reconcileService".into(),
                instances: Vec::new(),
                allow_deletes: true,
                preserve_instances: Vec::new(),
            }],
            property_changes: vec![EditorPropertyChange {
                service: "ServerStorage".into(),
                settings_id: Some("p99".into()),
                properties: Map::from_iter([("Name".into(), json!("P99"))]),
                ..Default::default()
            }],
            native_property_documents: [(
                "ServerStorage".into(),
                Arc::new(settings_document(rows)),
            )]
            .into(),
            ..Default::default()
        };
        let review = editor_review_payload(&changes, true);
        assert_eq!(review.change_count, 300);
        assert_eq!(review.unlisted.kept.len(), 138);
        let names = (review.rows.iter()).map(|row| row["pathSegments"][1].as_str().unwrap());
        let listed = |letter| (0..31).map(move |index| format!("{letter}{index}"));
        assert!(names.eq(listed("P").chain(listed("Main"))));
        assert_eq!(
            json!(review.unlisted),
            json!({"rows": 69, "changes": 138, "counted": 138, "scriptRows": 69, "scriptChanges": 69})
        );
    }

    #[test]
    fn the_names_of_a_review_stand_in_one_order() {
        let sorted = [
            "a",
            "P1",
            "P02",
            "p2",
            "P10",
            "p99999999999999999999",
            "P1x",
            "Q",
        ];
        for (at, left) in sorted.iter().enumerate() {
            for (other, right) in sorted.iter().enumerate() {
                assert_eq!(name_order(left, right), at.cmp(&other), "{left} {right}");
            }
        }
    }

    #[test]
    fn six_thousand_parts_with_studio_sized_names_still_chunk_the_review() -> Result<()> {
        use crate::editor::types::{EditorInstanceChange, EditorInstanceDescriptor};

        let changes = EditorChangeSet {
            instance_changes: vec![EditorInstanceChange {
                service: "Workspace".into(),
                mode: "upsertInstances".into(),
                instances: (0..6000)
                    .map(|index| EditorInstanceDescriptor {
                        settings_id: format!("editor:{index:x}"),
                        path_segments: vec![
                            "Workspace".into(),
                            "Bulk".into(),
                            format!("Part{index:05}{}", "x".repeat(91)),
                        ],
                        class_name: "Part".into(),
                        ..Default::default()
                    })
                    .collect(),
                allow_deletes: false,
                preserve_instances: Vec::new(),
            }],
            ..Default::default()
        };
        let EditorReview {
            change_count: count,
            rows,
            ..
        } = editor_review_payload(&changes, false);
        assert_eq!(count, 6000);
        assert!(serde_json::to_vec(&rows)?.len() > 1024 * 1024);
        let chunks = editor_review_chunks(rows, 1024 * 1024)?;
        assert!(chunks.len() > 1);
        assert_eq!(chunks.iter().map(Vec::len).sum::<usize>(), 6000);
        Ok(())
    }
}
