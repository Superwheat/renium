use std::collections::HashMap;
#[cfg(any(windows, target_os = "macos"))]
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
#[cfg(any(windows, target_os = "macos"))]
#[cfg(any(windows, target_os = "macos"))]
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use rbx_dom_weak::types::{Variant as RbxVariant, VariantType as RbxVariantType};
use rbx_reflection::{
    DataType as RbxDataType, PropertyDescriptor as RbxPropertyDescriptor,
    PropertyKind as RbxPropertyKind, PropertySerialization as RbxPropertySerialization,
    PropertyTag as RbxPropertyTag, ReflectionDatabase, Scriptability as RbxScriptability,
};
use serde_json::{Map, Value, json};

use crate::app::output::global_log_enabled;
use crate::app::timing::current_millis;
use crate::cli::PushEditorChangesArgs;
use crate::editor::paths::{build_editor_instance_paths, build_editor_instance_paths_for_indices};
use crate::editor::types::{EditorChangeSet, EditorInstancePath};
use crate::rbx::decode::rbx_variant_to_settings_json;
#[cfg(any(windows, target_os = "macos", test))]
use crate::rbx::encode::{
    json_to_rbx_attribute_variant, json_to_rbx_property_variant, rbx_model_top_level_refs,
};
use crate::rbx::encode::{rbx_model_property_descriptor, rbx_property_descriptor};
#[cfg(any(windows, target_os = "macos", test))]
use crate::rbx::model::BytecodeModelExportRefs;
use crate::rbx::model::{
    RbxPlaceFormat, rbx_dom_instance_by_path_unique, rbx_dom_path_import_refs,
};
use crate::roblox::schema::{
    MATERIAL_SERVICE_CLASS, PropertySchemaEntry, PropertySchemaMap, TEXTURE_PACK_PROPERTY,
    USE_2022_MATERIALS_PROPERTY, has_protected_texture_pack,
};
use crate::settings::bytecode::SettingsBytecode;
use crate::studio::bridge::BridgeServer;
use crate::studio::bridge::BridgeTarget;
#[cfg(any(windows, target_os = "macos"))]
use crate::studio::input as input_inject;
use crate::studio::native::editor::wait_for_editor_review_decision;
#[cfg(any(windows, target_os = "macos"))]
use crate::studio::native::editor::write_live_editor_place_snapshot;
#[cfg(any(windows, target_os = "macos"))]
use crate::studio::native::editor::{
    merge_live_service_root_property_values, read_live_service_root_property_values,
};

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

pub(crate) fn property_schema_entry<'a>(
    property_schema_by_class: &'a PropertySchemaMap,
    class_name: &str,
    property_name: &str,
) -> Option<&'a PropertySchemaEntry> {
    property_schema_by_class
        .get(class_name)?
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case(property_name))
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
type OutsideStoreLoader<'a> = dyn Fn(&str) -> Option<Arc<SettingsBytecode>> + Send + Sync + 'a;

impl<'a> OutsideReferencePaths<'a> {
    /// `load` gives the store of a service, or None when it has none.
    pub(crate) fn new(
        load: impl Fn(&str) -> Option<Arc<SettingsBytecode>> + Send + Sync + 'a,
    ) -> Self {
        Self {
            load: Box::new(load),
            stores: Mutex::new(HashMap::new()),
        }
    }

    fn path(&self, service: &str, settings_id: &str) -> Option<EditorInstancePath> {
        let mut stores = self
            .stores
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !stores.contains_key(service) {
            let store = (self.load)(service).map(|document| OutsideStore {
                index_by_id: document
                    .instances
                    .iter()
                    .enumerate()
                    .map(|(index, instance)| (instance.settings_id.clone(), index))
                    .collect(),
                document,
                paths: HashMap::new(),
                complete: false,
            });
            stores.insert(service.to_string(), store);
        }
        let store = stores.get_mut(service)?.as_mut()?;
        let index = *store.index_by_id.get(settings_id)?;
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
        store.paths.get(&index).cloned().flatten()
    }
}

#[derive(Default)]
pub(crate) struct EditorReferenceIds<'a> {
    service: Option<&'a str>,
    by_index: Vec<&'a str>,
    by_id: HashMap<&'a str, usize>,
    outside: Option<&'a OutsideReferencePaths<'a>>,
}

impl<'a> EditorReferenceIds<'a> {
    pub(crate) fn new(ids: impl IntoIterator<Item = &'a str>) -> Self {
        let by_index = ids.into_iter().collect::<Vec<_>>();
        let by_id = by_index
            .iter()
            .enumerate()
            .map(|(index, id)| (*id, index))
            .collect();
        Self {
            service: None,
            by_index,
            by_id,
            outside: None,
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

    /// The current path of the instance a reference into another service
    /// names by the id it has in that service's store.
    fn outside_path(&self, object: &Map<String, Value>) -> Option<EditorInstancePath> {
        let own = self.service?;
        let service = object
            .get("pathSegments")
            .and_then(Value::as_array)
            .and_then(|segments| segments.first())
            .and_then(Value::as_str)
            .filter(|service| *service != own)?;
        let settings_id = object
            .get("settingsId")
            .or_else(|| object.get("instanceId"))
            .and_then(Value::as_str)?;
        self.outside?.path(service, settings_id)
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
            return self.by_id.get(id).copied();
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
    schema_entry: Option<&PropertySchemaEntry>,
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
                    normalize_editor_bridge_value(item, None, paths_by_index, settings_ids_by_index)
                })
                .collect(),
        ),
        Value::Object(object) => normalize_editor_bridge_object(
            object,
            schema_entry,
            paths_by_index,
            settings_ids_by_index,
        ),
        _ => value.clone(),
    }
}

fn normalize_editor_bridge_object(
    object: &Map<String, Value>,
    schema_entry: Option<&PropertySchemaEntry>,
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
            normalize_editor_bridge_value(nested, None, paths_by_index, settings_ids_by_index),
        );
    }
    if object.get("_type").and_then(Value::as_str) == Some("EnumItem")
        && !object.contains_key("enumType")
        && let Some(enum_type) = schema_entry.and_then(|entry| entry.enum_type.as_ref())
    {
        out.insert("enumType".to_string(), Value::String(enum_type.clone()));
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
            normalize_editor_bridge_value(nested, None, paths_by_index, settings_ids_by_index),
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
    if encoded_len <= 512 {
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

fn append_editor_review_entry(
    rows: &mut Vec<Value>,
    row_index_by_key: &mut HashMap<String, usize>,
    target: EditorReviewTarget<'_>,
    entry: Value,
) {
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
    if let Some(entries) = rows[row_index]
        .as_object_mut()
        .and_then(|row| row.get_mut("entries"))
        .and_then(Value::as_array_mut)
    {
        entries.push(entry);
    }
}

pub(crate) fn editor_review_payload(changes: &EditorChangeSet) -> (u64, Vec<Value>) {
    let mut rows = Vec::new();
    let mut row_index_by_key = HashMap::new();
    let mut change_count: u64 = 0;
    // A new instance arrives with its properties; they are part of the one
    // addition, not separate changes to review.
    let mut added_instances = std::collections::HashSet::new();
    for change in &changes.instance_changes {
        let kind = match change.mode.as_str() {
            "deleteInstances" => "instanceRemove",
            "replaceInstances" => "instanceReplace",
            "upsertInstances" => "instanceAdd",
            _ => "instanceReconcile",
        };
        for instance in &change.instances {
            if kind == "instanceAdd" {
                added_instances.insert((change.service.clone(), instance.settings_id.clone()));
            }
            change_count += 1;
            append_editor_review_entry(
                &mut rows,
                &mut row_index_by_key,
                EditorReviewTarget {
                    service: &change.service,
                    settings_id: Some(&instance.settings_id),
                    path_segments: &instance.path_segments,
                    path_ordinals: &instance.path_ordinals,
                    class_name: &instance.class_name,
                },
                json!({ "kind": kind, "allowDeletes": change.allow_deletes }),
            );
        }
    }
    for change in &changes.source_changes {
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
        let target = || EditorReviewTarget {
            service: &change.service,
            settings_id: change.settings_id.as_deref(),
            path_segments: &change.path_segments,
            path_ordinals: &change.path_ordinals,
            class_name: &change.class_name,
        };
        let counts = !change
            .settings_id
            .as_ref()
            .is_some_and(|id| added_instances.contains(&(change.service.clone(), id.clone())));
        for (kind, values) in [
            ("property", &change.properties),
            ("attribute", &change.attributes),
        ] {
            for (name, value) in values {
                change_count += u64::from(counts);
                append_editor_review_entry(
                    &mut rows,
                    &mut row_index_by_key,
                    target(),
                    json!({
                        "kind": kind,
                        "name": name,
                        "value": editor_review_value(value),
                    }),
                );
            }
        }
        for name in &change.reset_properties {
            change_count += u64::from(counts);
            append_editor_review_entry(
                &mut rows,
                &mut row_index_by_key,
                target(),
                json!({
                    "kind": "property",
                    "name": name,
                    "reset": true,
                }),
            );
        }
        for name in &change.deleted_attributes {
            change_count += u64::from(counts);
            append_editor_review_entry(
                &mut rows,
                &mut row_index_by_key,
                target(),
                json!({
                    "kind": "attribute",
                    "name": name,
                    "deleted": true,
                }),
            );
        }
    }
    for patch in &changes.bulk_property_patches {
        change_count += patch.field_count as u64;
        append_bulk_property_review_entries(patch, &mut rows, &mut row_index_by_key);
    }
    (change_count, rows)
}

fn append_bulk_property_review_entries(
    patch: &crate::editor::types::EditorBulkPropertyPatch,
    rows: &mut Vec<Value>,
    row_index_by_key: &mut HashMap<String, usize>,
) {
    let mut paths: Vec<Option<(Vec<String>, Vec<usize>)>> = vec![None; patch.nodes.len() + 1];
    paths[0] = Some((vec![patch.service.clone()], vec![1]));
    for (idx, node) in patch.nodes.iter().enumerate() {
        let Some((mut segs, mut ords)) = paths.get(node.parent as usize).and_then(Option::clone)
        else {
            continue;
        };
        let Some(name) = patch.strings.get(node.name_idx as usize) else {
            continue;
        };
        segs.push(name.clone());
        ords.push(node.ordinal as usize);
        paths[idx + 1] = Some((segs, ords));
    }
    for column in &patch.columns {
        for &node_id in &column.rows {
            let Some(node) = node_id
                .checked_sub(1)
                .and_then(|idx| patch.nodes.get(idx as usize))
            else {
                continue;
            };
            let Some((path_segments, path_ordinals)) =
                paths.get(node_id as usize).and_then(Option::as_ref)
            else {
                continue;
            };
            let class_name = patch
                .strings
                .get(node.class_idx as usize)
                .map_or("Instance", String::as_str);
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
                    "kind": "property",
                    "name": &column.property_name,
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

/// One line per changed instance for the caller to read: its path, class and
/// the change kinds or property names, capped so a full-place push stays
/// readable; the count of rows left out comes back with it.
pub(crate) fn editor_review_digest(rows: &[Value], limit: usize) -> (Vec<Value>, usize) {
    let mut digest = Vec::with_capacity(rows.len().min(limit));
    for row in rows.iter().take(limit) {
        // A row's path starts at its service, which Studio's panel reads
        // from it; a row that gives the path below the service gets it added.
        let service = row.get("service").and_then(Value::as_str).unwrap_or("");
        let mut path = row
            .get("pathSegments")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect::<Vec<_>>();
        if path.first().map(String::as_str) != Some(service) {
            path.insert(0, service.to_string());
        }
        let changes = row
            .get("entries")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|entry| {
                let name = entry.get("name").and_then(Value::as_str).unwrap_or("");
                let flag = |key: &str| entry.get(key).and_then(Value::as_bool) == Some(true);
                match entry.get("kind").and_then(Value::as_str).unwrap_or("") {
                    "instanceAdd" => {
                        "upsert instance (created only where Studio lacks it)".to_string()
                    }
                    "instanceRemove" => "-instance".to_string(),
                    "instanceReplace" => "replace instance".to_string(),
                    "instanceReconcile" if flag("allowDeletes") => {
                        "reconcile subtree (deletes allowed)".to_string()
                    }
                    "instanceReconcile" => "reconcile subtree".to_string(),
                    "source" if flag("deleted") => "-Source".to_string(),
                    "source" => "Source".to_string(),
                    "attribute" if flag("deleted") => format!("-@{name}"),
                    "attribute" => format!("@{name}"),
                    _ if flag("reset") => format!("{name} (reset)"),
                    _ => name.to_string(),
                }
            })
            .collect::<Vec<_>>();
        digest.push(json!({
            "path": path.join("."),
            "class": row.get("className").and_then(Value::as_str).unwrap_or("Instance"),
            "changes": changes,
        }));
    }
    (digest, rows.len().saturating_sub(limit))
}

/// How many review rows a text-mode result prints.
const COMPACT_REVIEW_ROWS: usize = 20;

/// A digest row as one line: `upsert PATH Class` for an instance sent whole
/// (Studio keeps the one it has and takes its values, or gets a new one),
/// `- PATH Class` for a removed one, the kind before the path for a replaced
/// or reconciled one, and `PATH: Name, Name` for changed values. An upserted
/// instance brings everything it holds, so its value names are left out.
fn review_row_text(row: &Value) -> String {
    let path = row.get("path").and_then(Value::as_str).unwrap_or("");
    let class = row.get("class").and_then(Value::as_str).unwrap_or("");
    let changes = row
        .get("changes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    let whole = changes.iter().find_map(|change| {
        if change.starts_with("upsert instance") {
            Some("upsert")
        } else if *change == "-instance" {
            Some("-")
        } else if *change == "replace instance" {
            Some("replace")
        } else if change.starts_with("reconcile subtree") {
            Some(*change)
        } else {
            None
        }
    });
    match whole {
        Some(kind) => format!("{kind} {path} {class}"),
        None => format!("{path}: {}", changes.join(", ")),
    }
}

/// The digest as a text-mode result prints it: the first rows, one line
/// each, and the count of rows left out.
fn compact_review_digest(digest: &[Value], more_rows: usize) -> (Vec<Value>, usize) {
    let rows = digest
        .iter()
        .take(COMPACT_REVIEW_ROWS)
        .map(|row| Value::String(review_row_text(row)))
        .collect::<Vec<_>>();
    let cut = digest.len().saturating_sub(COMPACT_REVIEW_ROWS);
    (rows, more_rows + cut)
}

/// Shortens the review rows of a held result where it is printed as text.
/// The daemon builds the rows and does not know its caller's output mode, so
/// the result travels with the full rows and json mode prints them as they
/// are. A held push nested under `push` is shortened the same way.
pub(crate) fn compact_held_review(result: &mut Value) {
    let Some(map) = result.as_object_mut() else {
        return;
    };
    if let Some(push) = map.get_mut("push") {
        compact_held_review(push);
    }
    if map.get("heldForReview") != Some(&Value::Bool(true)) {
        return;
    }
    let Some(digest) = map.get("review").and_then(Value::as_array) else {
        return;
    };
    if !digest.iter().all(Value::is_object) {
        return;
    }
    let more = map
        .get("moreReviewRows")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let (rows, more) = compact_review_digest(digest, more);
    map.insert("review".to_string(), Value::Array(rows));
    if more > 0 {
        map.insert("moreReviewRows".to_string(), json!(more));
    }
}

fn held_editor_summary(
    change_count: u64,
    digest: Vec<Value>,
    more_rows: usize,
    response: &Value,
) -> Map<String, Value> {
    let mut summary = Map::new();
    summary.insert("ok".to_string(), Value::Bool(true));
    summary.insert("heldForReview".to_string(), Value::Bool(true));
    summary.insert("reviewChanges".to_string(), json!(change_count));
    for (key, field) in [
        ("effectiveChanges", "effectiveCount"),
        ("reviewInstances", "instanceCount"),
        ("reviewThreshold", "threshold"),
    ] {
        if let Some(value) = response.get(field).filter(|value| value.is_number()) {
            summary.insert(key.to_string(), value.clone());
        }
    }
    summary.insert("review".to_string(), Value::Array(digest));
    if more_rows > 0 {
        summary.insert("moreReviewRows".to_string(), json!(more_rows));
    }
    summary.insert(
        "next".to_string(),
        Value::String(
            "nothing was applied; check `review`, then rerun with --yes to apply, or change the files"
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
    request_editor_push_review_payload(bridge, editor_review_payload(changes), project_root, report)
        .map(|(outcome, _)| outcome)
}

/// Return the decision and whether Studio required an interactive review.
pub(crate) fn request_editor_push_review_payload(
    bridge: &BridgeServer,
    (change_count, rows): (u64, Vec<Value>),
    project_root: Option<&Path>,
    report: bool,
) -> Result<(EditorReviewOutcome, bool)> {
    if change_count == 0 {
        return Ok((EditorReviewOutcome::Proceed, false));
    }
    let row_count = rows.len();
    let changes_threshold = configured_changes_threshold(project_root);
    if global_log_enabled(5) {
        println!(
            "[renium] review rows: {}",
            serde_json::to_string(&rows).unwrap_or_default()
        );
    }
    let digest = report.then(|| editor_review_digest(&rows, 60));
    let chunks = editor_review_chunks(rows, 1024 * 1024)?;
    let response = match if chunks.len() == 1 {
        bridge.call(
            "requestEditorPushReview",
            json!({
                "changeCount": change_count,
                "changesThreshold": changes_threshold,
                "report": report,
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
            rayon::ThreadPoolBuilder::new()
                .num_threads(transfer_threads)
                .build()
                .context("Failed to initialize editor review transfer workers")?
                .install(|| {
                    chunks
                        .par_iter()
                        .enumerate()
                        .try_for_each(|(index, rows)| -> Result<()> {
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
    if let Some((digest, more_rows)) = digest {
        if response.get("required").and_then(Value::as_bool) != Some(true) {
            return Ok((EditorReviewOutcome::Proceed, false));
        }
        return Ok((
            EditorReviewOutcome::Held(held_editor_summary(
                change_count,
                digest,
                more_rows,
                &response,
            )),
            false,
        ));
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
            let serialized_name = descriptor.map_or(name.as_str(), |value| value.name);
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
            let mut value = find_value(serialized_name);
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

#[cfg(any(windows, target_os = "macos", test))]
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

#[cfg(any(windows, target_os = "macos", test))]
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

#[cfg(any(windows, target_os = "macos"))]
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

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn protected_root_write_rows_with_live_values(
    _bridge: &BridgeServer,
    rows: Vec<Value>,
) -> std::result::Result<Vec<Value>, Vec<Value>> {
    Err(rows)
}

pub(crate) fn studio_pid_for_bridge(bridge: &BridgeServer) -> Result<u32> {
    #[cfg(windows)]
    let target = BridgeTarget::Main;
    #[cfg(not(windows))]
    let target = BridgeTarget::Edit;
    bridge.studio_pid_for_selector(target, None)
}

#[cfg(windows)]
pub(crate) fn studio_title_for_bridge(_bridge: &BridgeServer, pid: u32) -> Result<String> {
    input_inject::studio_window_title(pid)
}

#[cfg(target_os = "macos")]
pub(crate) fn studio_title_for_bridge(bridge: &BridgeServer, _pid: u32) -> Result<String> {
    Ok(bridge
        .cached_bridge_info_for_target(BridgeTarget::Edit)?
        .place_name)
}

#[cfg(any(windows, test))]
fn local_place_path_from_studio_title(title: &str) -> Option<PathBuf> {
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

#[cfg(test)]
mod studio_title_tests {
    use super::local_place_path_from_studio_title;
    use std::path::PathBuf;

    #[test]
    fn an_open_script_tab_does_not_hide_the_place_path() {
        let plain = if cfg!(windows) {
            r"E:\work\Scenario.rbxl - Roblox Studio"
        } else {
            "/work/Scenario.rbxl - Roblox Studio"
        };
        let expected = PathBuf::from(plain.strip_suffix(" - Roblox Studio").unwrap());
        assert_eq!(
            local_place_path_from_studio_title(plain),
            Some(expected.clone())
        );
        let with_tab = format!("{} - Main - Roblox Studio", expected.display());
        assert_eq!(
            local_place_path_from_studio_title(&with_tab),
            Some(expected.clone())
        );
        let dashed = if cfg!(windows) {
            r"E:\work\My Game - Copy.rbxl - Main - Roblox Studio"
        } else {
            "/work/My Game - Copy.rbxl - Main - Roblox Studio"
        };
        assert_eq!(
            local_place_path_from_studio_title(dashed).map(|path| path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()),
            Some("My Game - Copy.rbxl".to_string())
        );
        assert_eq!(
            local_place_path_from_studio_title("DTE - Main - Roblox Studio"),
            None
        );
        assert_eq!(local_place_path_from_studio_title("Roblox Studio"), None);
    }
}

#[cfg(windows)]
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
pub(crate) fn local_place_path_for_bridge(bridge: &BridgeServer) -> Option<PathBuf> {
    let pid = studio_pid_for_bridge(bridge).ok()?;
    local_place_path_for_pid(pid)
}

#[cfg(target_os = "macos")]
pub(crate) fn local_place_path_for_pid(pid: u32) -> Option<PathBuf> {
    input_inject::studio_document_path(pid).ok().filter(|path| {
        path.extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "rbxl" | "rbxlx"))
    })
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn local_place_path_for_bridge(_bridge: &BridgeServer) -> Option<PathBuf> {
    None
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn local_place_path_for_runtime(
    bridge: &BridgeServer,
    runtime_id: &str,
) -> Option<PathBuf> {
    let pid = bridge
        .studio_pid_for_runtime(BridgeTarget::Edit, runtime_id)
        .ok()?;
    local_place_path_for_pid(pid)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn local_place_path_for_runtime(
    _bridge: &BridgeServer,
    _runtime_id: &str,
) -> Option<PathBuf> {
    None
}

#[cfg(any(windows, target_os = "macos", test))]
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

#[cfg(windows)]
fn protected_write_studio_target(pid: u32) -> Result<PathBuf> {
    input_inject::process_executable_path(pid)
}

#[cfg(target_os = "macos")]
fn protected_write_studio_target(_pid: u32) -> Result<PathBuf> {
    crate::studio::native::serializer::patched_studio_path()
}

#[cfg(any(windows, target_os = "macos"))]
fn reopen_protected_write_studio(target: &Path, place: &Path) -> Result<()> {
    let name = place.file_stem().and_then(|name| name.to_str());
    crate::project::workflows::spawn_studio(target, &[place.as_os_str()], name)
        .with_context(|| format!("Failed to reopen Studio with {}", place.display()))?;
    Ok(())
}

#[cfg(any(windows, target_os = "macos"))]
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

#[cfg(windows)]
fn protected_write_place_path(_bridge: &BridgeServer, pid: u32, rows: &[Value]) -> Result<PathBuf> {
    let title = input_inject::studio_window_title(pid)?;
    local_place_path_from_studio_title(&title).with_context(|| {
        format!(
            "Protected property writes require a local place file; the published Studio place was not changed: {}",
            serde_json::to_string(rows).unwrap_or_default()
        )
    })
}

#[cfg(target_os = "macos")]
fn protected_write_place_path(_bridge: &BridgeServer, pid: u32, rows: &[Value]) -> Result<PathBuf> {
    local_place_path_for_pid(pid).with_context(|| {
        format!(
            "Protected property writes require a local place file; the published Studio place was not changed: {}",
            serde_json::to_string(rows).unwrap_or_default()
        )
    })
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn apply_protected_writes_offline(
    bridge: &BridgeServer,
    args: &PushEditorChangesArgs,
    rows: &[Value],
    finish_transaction: impl FnOnce() -> Result<()>,
) -> Result<Value> {
    let previous_runtime_id = bridge
        .cached_bridge_info_for_target(BridgeTarget::Edit)?
        .runtime_id;
    let pid = studio_pid_for_bridge(bridge)?;
    let target = protected_write_studio_target(pid)?;
    let original_path = protected_write_place_path(bridge, pid, rows)?;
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
    let snapshot = original_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map_or_else(
            || std::env::temp_dir().join(&snapshot_name),
            |parent| parent.join(&snapshot_name),
        );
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
    let backup = original_path.with_file_name(format!(
        ".{file_name}.renium-backup-{}-{}",
        pid,
        current_millis()
    ));
    let mut receipt = json!({
        "ok": true, "committed": true, "applied": 0, "preparedWrites": applied,
        "exportedInstances": exported_instances, "reopenedPath": original_path,
        "previousRuntimeId": previous_runtime_id, "localFile": true,
        "cloudSaved": false, "nativeSnapshot": true, "snapshotPath": snapshot,
        "backupPath": backup, "published": false,
    });
    let result = (|| -> Result<()> {
        receipt["phase"] = json!("closing Studio");
        input_inject::terminate_studio_process(pid)?;
        receipt["phase"] = json!("preserving the previous place file");
        fs::rename(&original_path, &backup)?;
        receipt["phase"] = json!("publishing the committed snapshot");
        if let Err(error) = fs::rename(&snapshot, &original_path) {
            let restore = fs::rename(&backup, &original_path);
            return Err(error).with_context(|| {
                format!(
                    "Original file restoration: {}",
                    restore.map_or_else(|error| error.to_string(), |_| "complete".into())
                )
            });
        }
        receipt["published"] = json!(true);
        receipt["applied"] = json!(applied);
        receipt["phase"] = json!("reopening Studio");
        reopen_protected_write_studio(&target, &original_path)?;
        receipt["phase"] = json!("waiting for the replacement Studio connection");
        receipt["reopenedRuntimeId"] = json!(wait_for_reopened_local_studio(
            bridge,
            &original_path,
            &previous_runtime_id,
            args.bridge.wait_seconds.max(90.0),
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

#[cfg(any(windows, target_os = "macos", test))]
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

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn apply_protected_writes_offline(
    _bridge: &BridgeServer,
    _args: &PushEditorChangesArgs,
    _rows: &[Value],
    _finish_transaction: impl FnOnce() -> Result<()>,
) -> Result<Value> {
    bail!("Protected offline place writes currently require Windows")
}

#[cfg(test)]
mod root_write_evidence_tests {
    use super::*;

    #[test]
    fn committed_recovery_advice_keeps_paths_readable_and_closes_the_old_studio_first() {
        let path = Path::new(r"C:\scratch place\import.rbxl");
        let backup = Path::new(r"C:\scratch place\backup.rbxl");
        let advice = offline_recovery_advice("closing Studio", 42, path, backup);
        assert!(advice.contains("Studio process 42 could not be closed"));
        assert!(advice.contains("Close that selected Studio before reopening"));
        assert!(advice.contains(r#"rbx so "C:\scratch place\import.rbxl""#));
        assert!(!advice.contains(r"C:\\scratch"));
        let waiting = offline_recovery_advice(
            "waiting for the replacement Studio connection",
            42,
            path,
            backup,
        );
        assert!(!waiting.contains("could not be closed"));
        assert!(waiting.contains(r#"rbx so "C:\scratch place\import.rbxl""#));
    }

    #[test]
    fn terrain_voxels_are_authored_data_despite_hidden_property_tags() {
        let database = rbx_reflection_database::get().unwrap();
        for property in ["SmoothGrid", "PhysicsGrid", "MaterialColors"] {
            assert!(!is_engine_managed_editor_property(
                "Terrain", property, database
            ));
        }
    }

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
mod review_threshold_tests {

    use super::*;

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
        let (count, rows) = editor_review_payload(&changes);
        assert_eq!(count, 6000);
        assert!(serde_json::to_vec(&rows)?.len() > 1024 * 1024);
        let chunks = editor_review_chunks(rows, 1024 * 1024)?;
        assert!(chunks.len() > 1);
        assert_eq!(chunks.iter().map(Vec::len).sum::<usize>(), 6000);
        Ok(())
    }

    #[test]
    fn a_review_digest_names_each_instance_and_its_changes() {
        let rows = vec![
            json!({
                "service": "Workspace",
                "pathSegments": ["Lobby", "CheckpointPad"],
                "className": "Part",
                "entries": [
                    {"kind": "instanceAdd", "allowDeletes": false},
                    {"kind": "property", "name": "Size", "value": {}},
                    {"kind": "property", "name": "Reflectance", "reset": true},
                    {"kind": "attribute", "name": "Owner", "deleted": true},
                ],
            }),
            json!({
                "service": "ServerScriptService",
                "pathSegments": ["Main"],
                "className": "Script",
                "entries": [{"kind": "source", "deleted": false}],
            }),
        ];
        let (digest, more) = editor_review_digest(&rows, 1);
        assert_eq!(more, 1);
        assert_eq!(digest.len(), 1);
        assert_eq!(digest[0]["path"], json!("Workspace.Lobby.CheckpointPad"));
        let rooted = json!({
            "service": "Workspace",
            "pathSegments": ["Workspace", "Lobby"],
            "className": "Folder",
            "entries": [{"kind": "instanceAdd"}],
        });
        assert_eq!(
            editor_review_digest(&[rooted], 1).0[0]["path"],
            json!("Workspace.Lobby"),
            "a path that starts at its service is not given the service twice"
        );
        assert_eq!(digest[0]["class"], json!("Part"));
        assert_eq!(
            digest[0]["changes"],
            json!([
                "upsert instance (created only where Studio lacks it)",
                "Size",
                "Reflectance (reset)",
                "-@Owner"
            ])
        );
        let (digest, more) = editor_review_digest(&rows, 10);
        assert_eq!(more, 0);
        assert_eq!(digest[1]["changes"], json!(["Source"]));
        let summary = held_editor_summary(
            5,
            digest,
            0,
            &json!({"required": true, "effectiveCount": 4, "instanceCount": 2, "threshold": 3}),
        );
        assert_eq!(summary["heldForReview"], json!(true));
        assert_eq!(summary["reviewChanges"], json!(5));
        assert_eq!(summary["effectiveChanges"], json!(4));
        assert_eq!(summary["reviewThreshold"], json!(3));
        assert!(summary.get("moreReviewRows").is_none());
        assert!(summary["next"].as_str().unwrap().contains("--yes"));
    }

    #[test]
    fn a_text_review_prints_one_short_line_per_instance() {
        let row = |path: &str, class: &str, changes: Value| json!({ "path": path, "class": class, "changes": changes });
        let mut digest = vec![
            row(
                "Workspace.Lobby.Pad",
                "Part",
                json!([
                    "upsert instance (created only where Studio lacks it)",
                    "Size",
                    "@Owner"
                ]),
            ),
            row("Workspace.Old", "Model", json!(["-instance"])),
            row(
                "Workspace.Map",
                "Folder",
                json!(["reconcile subtree (deletes allowed)"]),
            ),
            row(
                "Workspace.Door",
                "Part",
                json!(["Size", "Reflectance (reset)", "-@Owner"]),
            ),
            row("ServerScriptService.Main", "Script", json!(["Source"])),
        ];
        let (rows, more) = compact_review_digest(&digest, 0);
        assert_eq!(more, 0);
        assert_eq!(
            Value::Array(rows),
            json!([
                "upsert Workspace.Lobby.Pad Part",
                "- Workspace.Old Model",
                "reconcile subtree (deletes allowed) Workspace.Map Folder",
                "Workspace.Door: Size, Reflectance (reset), -@Owner",
                "ServerScriptService.Main: Source",
            ])
        );
        digest.extend(
            (0..30).map(|index| row(&format!("Workspace.P{index}"), "Part", json!(["Size"]))),
        );
        let (rows, more) = compact_review_digest(&digest, 7);
        assert_eq!(rows.len(), COMPACT_REVIEW_ROWS);
        assert_eq!(more, 7 + 35 - COMPACT_REVIEW_ROWS);
        let mut held = json!({
            "ok": true, "heldForReview": true, "moreReviewRows": 7, "review": digest,
            "push": {"heldForReview": true, "review": [row("Workspace.Door", "Part", json!(["Size"]))]}
        });
        compact_held_review(&mut held);
        assert_eq!(
            held["review"].as_array().unwrap().len(),
            COMPACT_REVIEW_ROWS
        );
        assert_eq!(held["review"][0], json!("upsert Workspace.Lobby.Pad Part"));
        assert_eq!(held["moreReviewRows"], json!(7 + 35 - COMPACT_REVIEW_ROWS));
        assert_eq!(held["push"]["review"], json!(["Workspace.Door: Size"]));
        let mut applied = json!({"ok": true, "review": [{"path": "Workspace.Door", "class": "Part", "changes": ["Size"]}]});
        let before = applied.clone();
        compact_held_review(&mut applied);
        assert_eq!(applied, before);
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
            ("Workspace", "StreamingMinRadius"),
            ("Workspace", "PhysicsSteppingMethod"),
            ("SoundService", "VolumetricAudio"),
            ("Players", "BanningEnabled"),
            ("ServerScriptService", "LoadStringEnabled"),
            ("Terrain", "GrassLength"),
            ("Path2D", "Transparency"),
        ] {
            assert!(
                plugin_cannot_write_property(database, class_name, name),
                "{class_name}.{name}"
            );
        }
        for (class_name, name) in [
            ("Workspace", "StreamingTargetRadius"),
            ("Workspace", "CollisionGroupData"),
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
    }
}
