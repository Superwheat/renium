use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, OnceLock};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use rbx_dom_weak::types::{
    Attributes as RbxAttributes, CFrame as RbxCFrame, Color3 as RbxColor3, Content as RbxContent,
    ContentType as RbxContentType, Font as RbxFont, FontStyle as RbxFontStyle,
    FontWeight as RbxFontWeight, PhysicalProperties as RbxPhysicalProperties, Ref as RbxRef,
    Variant as RbxVariant, VariantType as RbxVariantType,
};
use rbx_reflection::{
    DataType as RbxDataType, PropertyDescriptor as RbxPropertyDescriptor,
    PropertyKind as RbxPropertyKind, PropertySerialization as RbxPropertySerialization,
    PropertyTag as RbxPropertyTag, ReflectionDatabase, Scriptability as RbxScriptability,
};
use serde_json::{Map, Number, Value, json};

use crate::app::timing::elapsed_ms;
use crate::editor::sync::is_lua_source_class;
use crate::rbx::encode::{
    binary_payload_json, enum_item_name_by_value, model_property_name_is_skipped,
    rbx_model_property_descriptor, rbx_property_descriptor, strip_enum_prefix,
};
use crate::rbx::model::{BytecodeModelImportRefs, imported_instance_index};
use crate::roblox::schema::{
    AXIS_NAMES, EnumValueNameMap, FACE_NAMES, PropertySchemaMap, TYPE_ID_REF,
};
use crate::settings::EXTERNAL_SOURCE_MARKER;
use crate::snapshot::codec::{
    bitmask_names, decode_batch_settings_ids, decode_native_overlay_debug_ids,
    parse_native_overlay_class_groups,
};
use crate::snapshot::export::{
    bridge_text_payload_known, fetch_typed_payload_with_size_cached, is_supported_bridge_codec,
    parse_bridge_chunk,
};
use crate::snapshot::types::{
    NativeOverlayFetch, NativeOverlayItem, NativeOverlayPayload, NativeSettingsProperty,
    NativeSettingsValue, PropertyName, SnapshotInstance,
};
use crate::studio::bridge::{BridgeChunk, BridgeServer, DEFAULT_EXPORT_CHUNK_SIZE};
use crate::studio::native::editor::rbx_variant_referent;

const NATIVE_OVERLAY_PROTOCOL_VERSION: &str = "native-overlay-v3";

pub(crate) struct NativePropertyFilter {
    pub(crate) allowed: HashSet<String>,
    pub(crate) renamed: HashMap<String, String>,
    pub(crate) output_names: HashSet<String>,
    pub(crate) reconstruct_decal_color_map: bool,
    pub(crate) reconstruct_weld_enabled: bool,
}

fn native_property_data_type_supported(data_type: &RbxDataType<'_>) -> bool {
    match data_type {
        RbxDataType::Enum(_) => true,
        RbxDataType::Value(value_type) => matches!(
            value_type,
            RbxVariantType::Bool
                | RbxVariantType::Int32
                | RbxVariantType::Int64
                | RbxVariantType::Float32
                | RbxVariantType::Float64
                | RbxVariantType::String
                | RbxVariantType::BinaryString
                | RbxVariantType::ContentId
                | RbxVariantType::Content
                | RbxVariantType::Ref
                | RbxVariantType::Vector2
                | RbxVariantType::Vector3
                | RbxVariantType::UDim
                | RbxVariantType::UDim2
                | RbxVariantType::Color3
                | RbxVariantType::Color3uint8
                | RbxVariantType::ColorSequence
                | RbxVariantType::NumberSequence
                | RbxVariantType::NumberRange
                | RbxVariantType::CFrame
                | RbxVariantType::OptionalCFrame
                | RbxVariantType::Rect
                | RbxVariantType::Font
                | RbxVariantType::BrickColor
                | RbxVariantType::PhysicalProperties
                | RbxVariantType::Axes
                | RbxVariantType::Faces
                | RbxVariantType::Ray
                | RbxVariantType::MaterialColors
        ),
        _ => false,
    }
}

/// Whether Studio saves this property as a field of its own. Properties
/// without a serialized form only exist through live reads.
pub(crate) fn is_unexposed_service_property(
    database: &ReflectionDatabase<'_>,
    class_name: &str,
    name: &str,
) -> bool {
    if !database
        .classes
        .get(class_name)
        .is_some_and(|class| class.tags.contains(&rbx_reflection::ClassTag::Service))
    {
        return false;
    }
    if matches!(
        name,
        "Capabilities" | "HistoryId" | "SourceAssetId" | "UniqueId"
    ) {
        return true;
    }
    if crate::editor::native_roots::is_property(class_name, name) {
        return false;
    }
    match crate::rbx::encode::rbx_property_descriptor(database, class_name, name) {
        Some(descriptor) => matches!(descriptor.scriptability, RbxScriptability::None),
        None => true,
    }
}

/// Whether a field of a service is its own and no plugin reads it.
fn is_hidden_service_field(
    database: &ReflectionDatabase<'_>,
    class_name: &str,
    name: &str,
) -> bool {
    !matches!(name, "UniqueId" | "HistoryId")
        && is_unexposed_service_property(database, class_name, name)
}

/// The saved ones of these fields that the database knows.
fn hidden_service_fields(
    database: &'static ReflectionDatabase<'static>,
    class_name: &str,
) -> impl Iterator<Item = &'static str> {
    let class = database.classes.get(class_name).into_iter();
    class
        .flat_map(|class| database.superclasses_iter(class))
        .flat_map(|class| class.properties.values())
        .filter(|property| {
            matches!(
                &property.kind,
                RbxPropertyKind::Canonical { serialization }
                    if !matches!(serialization, RbxPropertySerialization::DoesNotSerialize)
            )
        })
        .map(|property| property.name)
        .filter(move |name| is_hidden_service_field(database, class_name, name))
}

/// The hidden fields that a capture leaves open, where `root` is what it gives
/// of the service. The plugin gives none of them, and a reference out of the
/// captured services comes as one to nothing unless these are the `whole` place.
pub(crate) fn open_service_fields(
    class_name: &str,
    root: &[(rbx_dom_weak::Ustr, RbxVariant)],
    whole: bool,
) -> Vec<&'static str> {
    let Ok(database) = rbx_reflection_database::get() else {
        return Vec::new();
    };
    let given = |name: &str| root.iter().find(|(given, _)| given.as_str() == name);
    let mut fields = hidden_service_fields(database, class_name).collect::<Vec<_>>();
    let native = fields.iter().any(|name| given(name).is_some());
    fields.retain(|name| match given(name) {
        Some((_, RbxVariant::Ref(to))) => !whole && to.is_none(),
        Some(_) => false,
        None => !native,
    });
    fields
}

/// What a native capture alone gives of a service. Every service has most of
/// its hidden fields only to say that it has none.
pub(crate) fn capture_gives_service_value(
    database: &ReflectionDatabase<'_>,
    class_name: &str,
    name: &str,
    value: &RbxVariant,
) -> bool {
    matches!(name, "Attributes" | "Tags")
        || is_hidden_service_field(database, class_name, name)
            && !is_class_default(database, class_name, name, value)
}

pub(crate) fn is_class_default(
    database: &ReflectionDatabase<'_>,
    class_name: &str,
    name: &str,
    value: &RbxVariant,
) -> bool {
    let class = database.classes.get(class_name);
    class.and_then(|class| database.find_default_property(class, name)) == Some(value)
}

/// Whether this is the switch of a script, which a place saves as its Disabled
/// flag, or of a weld, whose State of 0 says that it is off. Every capture and
/// store names it Enabled and carries it only where it is off, and reflection
/// alone would call it not saved.
pub(crate) fn is_switch(
    database: &ReflectionDatabase<'_>,
    class_name: &str,
    property_name: &str,
) -> bool {
    property_name == "Enabled"
        && (class_name == "WeldConstraint"
            || rbx_reflection_class_is_a(database, class_name, "BaseScript"))
}

pub(crate) fn property_has_serialized_form(
    database: &ReflectionDatabase<'_>,
    class_name: &str,
    property_name: &str,
) -> bool {
    if is_switch(database, class_name, property_name) {
        return true;
    }
    match crate::rbx::encode::rbx_property_descriptor(database, class_name, property_name) {
        Some(descriptor) => !matches!(
            descriptor.kind,
            RbxPropertyKind::Canonical {
                serialization: RbxPropertySerialization::DoesNotSerialize
            }
        ),
        None => true,
    }
}

fn native_property_descriptor_supported(descriptor: &RbxPropertyDescriptor<'_>) -> bool {
    let RbxPropertyKind::Canonical { serialization } = &descriptor.kind else {
        return false;
    };
    if matches!(serialization, RbxPropertySerialization::DoesNotSerialize) {
        return false;
    }
    let serializes_as = matches!(serialization, RbxPropertySerialization::SerializesAs(_));
    if descriptor.tags.iter().any(|tag| {
        matches!(
            tag,
            RbxPropertyTag::Deprecated
                | RbxPropertyTag::Hidden
                | RbxPropertyTag::NotBrowsable
                | RbxPropertyTag::WriteOnly
        ) || (*tag == RbxPropertyTag::ReadOnly && !serializes_as)
    }) {
        return false;
    }
    if !matches!(
        descriptor.scriptability,
        RbxScriptability::ReadWrite | RbxScriptability::Read | RbxScriptability::Custom
    ) {
        return false;
    }
    native_property_data_type_supported(&descriptor.data_type)
}

// A service root's saved fields without any plugin API (Lighting.Technology,
// Workspace.PhysicsSteppingMethod, ...) are known only through a native capture,
// so the capture keeps them; rollout flags stay engine-managed.
fn native_unscriptable_root_descriptor_supported(descriptor: &RbxPropertyDescriptor<'_>) -> bool {
    let RbxPropertyKind::Canonical { serialization } = &descriptor.kind else {
        return false;
    };
    if matches!(serialization, RbxPropertySerialization::DoesNotSerialize)
        || !matches!(descriptor.scriptability, RbxScriptability::None)
        || matches!(&descriptor.data_type, RbxDataType::Enum(name) if *name == "RolloutState")
    {
        return false;
    }
    if descriptor.tags.iter().any(|tag| {
        matches!(
            tag,
            RbxPropertyTag::Deprecated
                | RbxPropertyTag::Hidden
                | RbxPropertyTag::NotBrowsable
                | RbxPropertyTag::WriteOnly
                | RbxPropertyTag::ReadOnly
        )
    }) {
        return false;
    }
    native_property_data_type_supported(&descriptor.data_type)
}

/// The saved fields of a class that no setter takes and Studio does not work
/// out by itself, such as the mesh of a union or the keys of a curve: an
/// instance that holds one is loaded, not made.
pub(crate) fn loaded_fields(class_name: &str) -> &'static [&'static str] {
    type Fields = OnceLock<Vec<&'static str>>;
    static FIELDS: LazyLock<HashMap<&'static str, Fields>> = LazyLock::new(|| {
        let database = rbx_reflection_database::get().ok();
        let classes = database.into_iter().flat_map(|it| it.classes.keys());
        classes.map(|name| (*name, Fields::new())).collect()
    });
    use crate::settings::equivalence::{
        reconciliation_property_is_derived, reconciliation_property_is_unreadable,
    };
    let (Ok(database), Some((name, fields))) = (
        rbx_reflection_database::get(),
        FIELDS.get_key_value(class_name),
    ) else {
        return &[];
    };
    fields.get_or_init(|| {
        (database.superclasses_iter(&database.classes[name]))
            .flat_map(|class| class.properties.values())
            .filter(|field| {
                let identity = matches!(
                    field.data_type,
                    RbxDataType::Value(
                        RbxVariantType::UniqueId | RbxVariantType::SecurityCapabilities
                    )
                );
                !identity
                    && field.name != "ScriptGuid"
                    && property_has_serialized_form(database, name, field.name)
                    && reconciliation_property_is_unreadable(database, name, field.name)
                    && !reconciliation_property_is_derived(field.name)
                    && !crate::editor::native_roots::is_property(name, field.name)
            })
            .map(|field| field.name)
            .collect()
    })
}

/// The fields of a service that `native_unscriptable_root_fields` keeps.
pub(crate) fn unscriptable_root_fields(
    database: &'static ReflectionDatabase<'static>,
    class_name: &str,
) -> impl Iterator<Item = &'static RbxPropertyDescriptor<'static>> {
    let class = database.classes.get(class_name).into_iter();
    class
        .flat_map(|class| database.superclasses_iter(class))
        .flat_map(|class| class.properties.values())
        .filter(|property| native_unscriptable_root_descriptor_supported(property))
}

/// Those of `unscriptable_root_fields` that a native read gives as text.
pub(crate) fn unscriptable_root_names(
    database: &'static ReflectionDatabase<'static>,
    class_name: &str,
) -> std::collections::BTreeSet<&'static str> {
    unscriptable_root_fields(database, class_name)
        .filter(|property| {
            matches!(
                property.data_type,
                RbxDataType::Enum(_)
                    | RbxDataType::Value(RbxVariantType::Bool | RbxVariantType::Int32)
            )
        })
        .map(|property| property.name)
        .collect()
}

// The service root's record comes from the plugin, which cannot read these
// fields, so a native capture supplies them explicitly, defaults included.
pub(crate) fn native_unscriptable_root_fields<'a>(
    class_name: &str,
    property_entries: impl IntoIterator<Item = (&'a rbx_dom_weak::Ustr, &'a RbxVariant)>,
    database: &ReflectionDatabase<'_>,
    refs: &BytecodeModelImportRefs,
) -> Map<String, Value> {
    let mut fields = Map::new();
    if !native_capture_keeps_unscriptable_fields(database, class_name) {
        return fields;
    }
    for (property_name, variant) in property_entries {
        let name = property_name.as_str();
        let logical = crate::rbx::encode::rbx_logical_property_name(database, class_name, name)
            .unwrap_or(name);
        let Some(descriptor) = rbx_property_descriptor(database, class_name, logical) else {
            continue;
        };
        if !native_unscriptable_root_descriptor_supported(descriptor)
            || super::super::editor::native_roots::is_property(class_name, logical)
        {
            continue;
        }
        if let Some(value) = rbx_variant_to_settings_json(variant, Some(descriptor), database, refs)
        {
            fields.insert(logical.to_string(), value);
        }
    }
    fields
}

fn native_capture_keeps_unscriptable_fields(
    database: &ReflectionDatabase<'_>,
    class_name: &str,
) -> bool {
    class_name == "Terrain"
        || database
            .classes
            .get(class_name)
            .is_some_and(|class| class.tags.contains(&rbx_reflection::ClassTag::Service))
}

pub(crate) fn rbx_reflection_class_is_a(
    database: &ReflectionDatabase<'_>,
    class_name: &str,
    target: &str,
) -> bool {
    let Some(class) = database.classes.get(class_name) else {
        return false;
    };
    database
        .superclasses_iter(class)
        .any(|descriptor| descriptor.name == target)
}

pub(crate) fn is_deprecated_class(class: &rbx_reflection::ClassDescriptor<'_>) -> bool {
    class.tags.contains(&rbx_reflection::ClassTag::Deprecated)
}

pub(crate) fn native_property_filter(
    database: &ReflectionDatabase<'_>,
    class_name: &str,
) -> NativePropertyFilter {
    let mut allowed = HashSet::new();
    let mut renamed = HashMap::new();
    let keeps_unscriptable = native_capture_keeps_unscriptable_fields(database, class_name);
    if let Some(class) = database.classes.get(class_name) {
        for descriptor in database.superclasses_iter(class) {
            for property in descriptor.properties.values() {
                let supported = native_property_descriptor_supported(property)
                    || keeps_unscriptable
                        && native_unscriptable_root_descriptor_supported(property);
                if !supported {
                    continue;
                }
                match &property.kind {
                    RbxPropertyKind::Canonical {
                        serialization: RbxPropertySerialization::Migrate(migration),
                    } => {
                        allowed.extend(
                            migration
                                .new_property_names()
                                .iter()
                                .map(|name| (*name).to_string()),
                        );
                    }
                    RbxPropertyKind::Canonical {
                        serialization: RbxPropertySerialization::SerializesAs(serialized_name),
                    } => {
                        allowed.insert(property.name.to_string());
                        allowed.insert((*serialized_name).to_string());
                        renamed.insert((*serialized_name).to_string(), property.name.to_string());
                    }
                    RbxPropertyKind::Canonical { .. } => {
                        allowed.insert(property.name.to_string());
                    }
                    _ => {}
                }
            }
        }
    }
    allowed.insert("Tags".to_string());
    if rbx_reflection_class_is_a(database, class_name, "TriangleMeshPart") {
        allowed.insert("InitialSize".to_string());
        renamed.insert("InitialSize".to_string(), "MeshSize".to_string());
    }
    if rbx_reflection_class_is_a(database, class_name, "Model") {
        allowed.insert("WorldPivotData".to_string());
        renamed.insert("WorldPivotData".to_string(), "WorldPivot".to_string());
    }
    let reconstruct_decal_color_map = rbx_reflection_class_is_a(database, class_name, "Decal");
    let reconstruct_weld_enabled = class_name == "WeldConstraint";
    let output_names = allowed
        .iter()
        .map(|name| renamed.get(name).unwrap_or(name).clone())
        .collect();
    NativePropertyFilter {
        allowed,
        renamed,
        output_names,
        reconstruct_decal_color_map,
        reconstruct_weld_enabled,
    }
}

fn native_overlay_property_is_reconstructed(
    database: &ReflectionDatabase<'_>,
    class_name: &str,
    property_name: &str,
) -> bool {
    if rbx_reflection_class_is_a(database, class_name, "BasePart")
        && matches!(property_name, "Position" | "Orientation" | "Rotation")
    {
        return true;
    }
    if rbx_reflection_class_is_a(database, class_name, "TriangleMeshPart")
        && property_name == "MeshSize"
    {
        return true;
    }
    if rbx_reflection_class_is_a(database, class_name, "Attachment")
        && matches!(
            property_name,
            "Position"
                | "Orientation"
                | "Axis"
                | "SecondaryAxis"
                | "WorldPosition"
                | "WorldOrientation"
                | "WorldAxis"
                | "WorldSecondaryAxis"
                | "WorldCFrame"
        )
    {
        return true;
    }
    if class_name == "DragDetector"
        && matches!(
            property_name,
            "Axis" | "SecondaryAxis" | "WorldAxis" | "WorldSecondaryAxis"
        )
        || class_name == "AlignOrientation"
            && matches!(
                property_name,
                "PrimaryAxis" | "SecondaryAxis" | "LookAtPosition"
            )
    {
        return true;
    }
    if rbx_reflection_class_is_a(database, class_name, "BaseScript") && property_name == "Enabled" {
        return true;
    }
    if class_name == "BodyColors"
        && matches!(
            property_name,
            "HeadColor"
                | "LeftArmColor"
                | "LeftLegColor"
                | "RightArmColor"
                | "RightLegColor"
                | "TorsoColor"
        )
    {
        return true;
    }
    if class_name == "Camera"
        && matches!(property_name, "DiagonalFieldOfView" | "MaxAxisFieldOfView")
    {
        return true;
    }
    if rbx_reflection_class_is_a(database, class_name, "PVInstance") && property_name == "Origin" {
        return true;
    }
    if rbx_reflection_class_is_a(database, class_name, "Decal")
        && property_name == "ColorMapContent"
    {
        return true;
    }
    if class_name == "WeldConstraint" && property_name == "Enabled" {
        return true;
    }
    false
}

/// Whether a native capture takes a property's value from the plugin's
/// reading of it and not from the bytes Studio serialized: a property those
/// bytes do not carry, and every reference. The plugin leaves a value out of
/// an instance that holds what a new instance of its class holds.
pub(crate) fn plugin_reads_captured_property(
    database: &ReflectionDatabase<'_>,
    class_name: &str,
    name: &str,
    reference: bool,
    native_outputs: Option<&HashSet<String>>,
) -> bool {
    let Some(descriptor) = rbx_property_descriptor(database, class_name, name) else {
        return true;
    };
    match &descriptor.kind {
        RbxPropertyKind::Alias { .. }
        | RbxPropertyKind::Canonical {
            serialization: RbxPropertySerialization::Migrate(_),
        } => false,
        RbxPropertyKind::Canonical {
            serialization: RbxPropertySerialization::DoesNotSerialize,
        } => !native_overlay_property_is_reconstructed(database, class_name, name),
        RbxPropertyKind::Canonical { .. } => {
            reference || native_outputs.is_none_or(|outputs| !outputs.contains(name))
        }
        _ => true,
    }
}

pub(crate) fn native_overlay_property_schemas(
    database: &ReflectionDatabase<'_>,
    property_schema_by_class: &PropertySchemaMap,
    native_filters: &HashMap<String, NativePropertyFilter>,
) -> (PropertySchemaMap, PropertySchemaMap, PropertySchemaMap) {
    let combined = property_schema_by_class
        .iter()
        .filter_map(|(class_name, entries)| {
            let native_outputs = native_filters
                .get(class_name)
                .map(|filter| &filter.output_names);
            let overlay = entries
                .iter()
                .filter(|entry| {
                    plugin_reads_captured_property(
                        database,
                        class_name,
                        &entry.name,
                        entry.type_id == TYPE_ID_REF,
                        native_outputs,
                    )
                })
                .cloned()
                .collect::<Vec<_>>();
            (!overlay.is_empty()).then(|| (class_name.clone(), overlay))
        })
        .collect::<PropertySchemaMap>();
    let mut direct = PropertySchemaMap::new();
    let mut conditional_refs = PropertySchemaMap::new();
    for (class_name, entries) in &combined {
        let native_outputs = native_filters
            .get(class_name)
            .map(|filter| &filter.output_names);
        for entry in entries {
            let target = if entry.type_id == TYPE_ID_REF
                && native_outputs.is_some_and(|outputs| outputs.contains(&entry.name))
            {
                &mut conditional_refs
            } else {
                &mut direct
            };
            target
                .entry(class_name.clone())
                .or_default()
                .push(entry.clone());
        }
    }
    (combined, direct, conditional_refs)
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
    use tungstenite::{Message, WebSocket, protocol::Role};

    #[test]
    fn overlays_come_together_and_only_what_is_missing_is_asked_alone() {
        let bridge = fixture();
        let stream = connect(&bridge, 0, edit_info("overlays", 31));
        let studio = std::thread::spawn(move || {
            let mut socket = WebSocket::from_raw_socket(stream, Role::Client, None);
            let payload = |service: &str| {
                let string = service.repeat(20);
                json!({"format": NATIVE_OVERLAY_PROTOCOL_VERSION, "codecVersion": "compact-v5-schema-9", "total": 2, "strings": [string], "items": []}).to_string()
            };
            let chunk = |asked: &Value| {
                let service = asked["service"].as_str().unwrap();
                let text = payload(service);
                json!({"start": 1, "nextStart": text.len() + 1, "total": text.len(), "chunk": text, "payloadHash": format!("overlay-of-{service}")})
            };
            let mut seen = Vec::new();
            while let Ok(Message::Text(text)) = socket.read() {
                let request: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(request["method"], OVERLAY_METHOD);
                let params = &request["params"];
                let known = |asked: &Value| {
                    let hash = asked["knownPayloadHash"].as_str().unwrap_or("-");
                    format!("{} {hash}", asked["service"].as_str().unwrap())
                };
                let result = if let Some(services) = params["services"].as_array() {
                    seen.push(services.iter().map(known).collect::<Vec<_>>().join(", "));
                    let chunks = services.iter().map(|asked| match asked["service"].as_str() {
                        Some("OverlayLarge") => json!(false),
                        Some("OverlayOther") => {
                            json!({"start": 1, "nextStart": 1, "total": 9, "chunk": "", "payloadHash": "of-another", "payloadCacheHit": true})
                        }
                        _ => chunk(asked),
                    });
                    json!({"ok": true, "overlays": chunks.collect::<Vec<_>>()})
                } else {
                    seen.push(known(params));
                    chunk(params)
                };
                let answer = json!({"id": request["id"], "ok": true, "result": result});
                socket
                    .send(Message::Text(answer.to_string().into()))
                    .unwrap();
            }
            seen
        });
        let (names, schema, enums) = (json!({}), HashMap::new(), HashMap::new());
        let requests =
            ["OverlayWhole", "OverlayLarge", "OverlayOther"].map(|service| NativeOverlayRequest {
                service,
                instance_count: 2,
                overlay_id: "export",
                overlay_variant: "combined",
                include_debug_ids: false,
                overlay_names: &names,
                overlay_schema: &schema,
                enum_value_names_by_type: &enums,
                class_names: &[],
            });
        for _ in 0..2 {
            let mut given = overlays_together(&bridge, &requests).unwrap();
            for request in requests {
                let given = given.remove(request.service);
                fetch_native_overlay(&bridge, request, given).unwrap();
            }
        }
        drop(bridge);
        assert_eq!(
            studio.join().unwrap(),
            [
                "OverlayWhole -, OverlayLarge -, OverlayOther -",
                "OverlayLarge -",
                "OverlayOther -",
                "OverlayWhole overlay-of-OverlayWhole, OverlayLarge overlay-of-OverlayLarge, OverlayOther overlay-of-OverlayOther",
                "OverlayLarge overlay-of-OverlayLarge",
                "OverlayOther overlay-of-OverlayOther",
            ]
        );
    }

    #[test]
    fn native_capture_keeps_file_identities_without_json_objects() {
        let id = rbx_dom_weak::types::UniqueId::new(23, 17, 11);
        let properties = [("UniqueId".into(), RbxVariant::UniqueId(id))];
        let (native, json, _, _) = rbx_properties_to_native_settings_records(
            "Folder",
            properties.iter().map(|(name, value)| (name, value)),
            rbx_reflection_database::get().unwrap(),
            &BytecodeModelImportRefs::default(),
            None,
        );
        assert!(!json.contains_key("UniqueId"));
        assert_eq!(native.len(), 1);
        assert_eq!(native[0].name.as_str(), "UniqueId");
        assert!(
            matches!(&native[0].value, NativeSettingsValue::UniqueId(value) if value == &id.to_string())
        );
    }

    #[test]
    fn a_capture_takes_no_axis_of_a_turn_that_is_saved() {
        let database = rbx_reflection_database::get().unwrap();
        for (class, name, read) in [
            ("Attachment", "WorldAxis", false),
            ("DragDetector", "Axis", false),
            ("DragDetector", "WorldSecondaryAxis", false),
            ("DragDetector", "ReferenceInstance", true),
            ("AlignOrientation", "PrimaryAxis", false),
            ("AlignOrientation", "LookAtPosition", false),
            ("Sound", "TimePosition", true),
        ] {
            let is_read = plugin_reads_captured_property(database, class, name, false, None);
            assert_eq!(is_read, read, "{class}.{name}");
        }
    }

    #[test]
    fn native_records_keep_the_engine_type_of_content_the_database_does_not_know() {
        let database = rbx_reflection_database::get().unwrap();
        let refs = BytecodeModelImportRefs::default();
        let properties = [
            (
                rbx_dom_weak::Ustr::from("FutureContent"),
                RbxVariant::Content(RbxContent::none()),
            ),
            (
                rbx_dom_weak::Ustr::from("FutureContentId"),
                RbxVariant::ContentId("rbxassetid://7".into()),
            ),
        ];
        let (native, json, _, _) = rbx_properties_to_native_settings_records(
            "Folder",
            properties.iter().map(|(name, value)| (name, value)),
            database,
            &refs,
            None,
        );
        assert!(native.is_empty());
        let export_refs = crate::rbx::model::BytecodeModelExportRefs::default();
        for (name, variant) in &properties {
            assert_eq!(
                crate::rbx::encode::json_to_rbx_property_variant(
                    &json[name.as_str()],
                    None,
                    database,
                    &export_refs,
                )
                .as_ref(),
                Some(variant),
                "{name}"
            );
        }
    }
}

pub(crate) fn overlay_property_names_value(
    schema: &PropertySchemaMap,
    native_filters: &HashMap<String, NativePropertyFilter>,
) -> Value {
    Value::Object(
        schema
            .iter()
            .map(|(class_name, entries)| {
                (
                    class_name.clone(),
                    Value::Array(
                        entries
                            .iter()
                            .map(|entry| {
                                if entry.type_id == TYPE_ID_REF
                                    && native_filters.get(class_name).is_some_and(|filter| {
                                        filter.output_names.contains(&entry.name)
                                    })
                                {
                                    Value::Array(vec![
                                        Value::String(entry.name.clone()),
                                        Value::Bool(true),
                                    ])
                                } else {
                                    Value::String(entry.name.clone())
                                }
                            })
                            .collect(),
                    ),
                )
            })
            .collect(),
    )
}

pub(crate) fn conditional_ref_overlay_request(
    instances: &[rbx_binary::FlatInstance],
    schema: &PropertySchemaMap,
    native_index_by_overlay_index: &[usize],
) -> (PropertySchemaMap, Value, usize) {
    let mut overlay_index_by_native_index = vec![0; native_index_by_overlay_index.len()];
    for (overlay_index, &native_index) in native_index_by_overlay_index.iter().enumerate() {
        overlay_index_by_native_index[native_index] = overlay_index;
    }
    let mut candidates = HashMap::<(&str, &str), Vec<usize>>::new();
    for (index, instance) in instances.iter().enumerate() {
        let class_name = instance.class.as_str();
        let Some(entries) = schema.get(class_name) else {
            continue;
        };
        for entry in entries {
            let has_native_ref = instance
                .properties
                .iter()
                .find(|(name, _)| name.as_str() == entry.name)
                .map(|(_, value)| value)
                .and_then(rbx_variant_referent)
                .and_then(RbxRef::as_u128)
                .is_some();
            if !has_native_ref {
                candidates
                    .entry((class_name, entry.name.as_str()))
                    .or_default()
                    .push(overlay_index_by_native_index[index] + 1);
            }
        }
    }

    let mut request_schema = PropertySchemaMap::new();
    let mut request_names = Map::new();
    let mut candidate_count = 0;
    for (class_name, entries) in schema {
        let mut class_schema = Vec::new();
        let mut class_names = Vec::new();
        for entry in entries {
            let Some(indices) = candidates.remove(&(class_name.as_str(), entry.name.as_str()))
            else {
                continue;
            };
            candidate_count += indices.len();
            let mut packed = Vec::with_capacity(indices.len() * 3);
            for index in &indices {
                let index = *index as u32;
                packed.push(index as u8);
                packed.push((index >> 8) as u8);
                packed.push((index >> 16) as u8);
            }
            class_schema.push(entry.clone());
            class_names.push(Value::Array(vec![
                Value::String(entry.name.clone()),
                json!({
                    "packed": base64::encode(packed),
                    "count": indices.len(),
                }),
            ]));
        }
        if !class_schema.is_empty() {
            request_schema.insert(class_name.clone(), class_schema);
            request_names.insert(class_name.clone(), Value::Array(class_names));
        }
    }
    (
        request_schema,
        Value::Object(request_names),
        candidate_count,
    )
}

#[derive(Clone, Copy)]
pub(crate) struct NativeOverlayRequest<'a> {
    pub service: &'a str,
    pub instance_count: usize,
    pub overlay_id: &'a str,
    pub overlay_variant: &'a str,
    pub include_debug_ids: bool,
    pub overlay_names: &'a Value,
    pub overlay_schema: &'a PropertySchemaMap,
    pub enum_value_names_by_type: &'a EnumValueNameMap,
    pub class_names: &'a [String],
}

impl NativeOverlayRequest<'_> {
    /// What each request for these properties holds, whatever the service.
    fn question(&self, max_len: usize) -> Result<Value> {
        let names = serde_json::to_vec(self.overlay_names)?;
        Ok(json!({
            "maxLen": max_len,
            "overlayId": self.overlay_id,
            "overlayVariant": self.overlay_variant,
            "overlayCacheKey": crate::system::files::sha256_hex(&names),
            "overlayPropertiesByClass": self.overlay_names,
            "supportsStableInstanceIds": self.include_debug_ids,
            "supportsCompressedPayload": true,
            "supportsPayloadCache": true,
        }))
    }

    fn of_service(&self, chunk_start: usize, known_payload_hash: Option<&str>) -> Value {
        json!({
            "service": self.service,
            "startIndex": 1,
            "maxCount": self.instance_count,
            "chunkStart": chunk_start,
            "knownPayloadHash": known_payload_hash,
        })
    }

    fn cache_slot(&self, question: &Value) -> String {
        format!(
            "native-overlay:{}:{}:{}:{}:{}",
            self.service,
            self.instance_count,
            self.overlay_variant,
            self.include_debug_ids,
            question["overlayCacheKey"].as_str().unwrap_or_default(),
        )
    }
}

const OVERLAY_METHOD: &str = "getEditorBinaryOverlayChunk";

/// A service with more than this is asked for by itself.
const OVERLAY_BESIDE_OTHERS: usize = 256 * 1024;

/// The overlays of `requests` by their services, in one request, for each is a
/// frame of Studio. They ask for the same properties. One that is too large to
/// come beside others is missing.
pub(crate) fn overlays_together(
    bridge: &BridgeServer,
    requests: &[NativeOverlayRequest<'_>],
) -> Result<HashMap<String, BridgeChunk>> {
    let Some(first) = requests.first() else {
        return Ok(HashMap::new());
    };
    let mut question = first.question(OVERLAY_BESIDE_OTHERS)?;
    let services = requests.iter().map(|request| {
        let known = bridge_text_payload_known(&request.cache_slot(&question));
        request.of_service(1, known.as_ref().map(|(hash, _)| hash.as_str()))
    });
    question["services"] = services.collect();
    let mut answer = bridge.call(OVERLAY_METHOD, question)?;
    let chunks = serde_json::from_value::<Vec<Value>>(answer["overlays"].take())
        .context("Studio returned invalid native overlays")?;
    if chunks.len() != requests.len() {
        bail!("Studio returned native overlays of other services than asked");
    }
    (requests.iter().zip(chunks))
        .filter(|(_, chunk)| chunk.is_object())
        .map(|(request, chunk)| Ok((request.service.to_string(), parse_bridge_chunk(chunk)?)))
        .collect()
}

/// `given` is the overlay where Studio has given it already.
pub(crate) fn fetch_native_overlay(
    bridge: &BridgeServer,
    request: NativeOverlayRequest<'_>,
    mut given: Option<BridgeChunk>,
) -> Result<NativeOverlayFetch> {
    let service = request.service;
    let started = Instant::now();
    let question = request.question(DEFAULT_EXPORT_CHUNK_SIZE)?;
    let (batch, metrics) = fetch_typed_payload_with_size_cached::<NativeOverlayPayload, _>(
        DEFAULT_EXPORT_CHUNK_SIZE,
        &request.cache_slot(&question),
        |chunk_start, _, known_payload_hash| {
            let held = |chunk: &BridgeChunk| {
                !chunk.payload_cache_hit || chunk.payload_hash.as_deref() == known_payload_hash
            };
            if let Some(chunk) = given.take().filter(held) {
                return Ok(chunk);
            }
            let mut params = question.clone();
            if let (Some(params), Value::Object(of_service)) = (
                params.as_object_mut(),
                request.of_service(chunk_start, known_payload_hash),
            ) {
                params.extend(of_service);
            }
            bridge.call_chunk(OVERLAY_METHOD, params)
        },
    )?;
    if batch.format != NATIVE_OVERLAY_PROTOCOL_VERSION
        || !is_supported_bridge_codec(&batch.codec_version)
    {
        bail!(
            "Invalid native overlay format {} with codec {} for {}",
            batch.format,
            batch.codec_version,
            service
        );
    }
    if !request.include_debug_ids
        && (!batch.debug_id_buffer.is_null()
            || !batch.debug_id_encoding.is_empty()
            || batch.debug_id_buffer_bytes != 0
            || !batch.settings_ids.is_empty())
    {
        bail!("Native overlay for {service} returned unexpected debug id data");
    }
    let compact_expand_started = Instant::now();
    let debug_ids = if request.include_debug_ids {
        decode_native_overlay_debug_ids(
            &batch.debug_id_buffer,
            &batch.debug_id_encoding,
            batch.debug_id_buffer_bytes,
            request.instance_count,
        )
        .with_context(|| format!("Invalid native debug ids for {service}"))?
    } else {
        Vec::new()
    };
    drop(batch.debug_id_buffer);
    let settings_ids = if request.include_debug_ids {
        let mut ids = decode_batch_settings_ids(
            batch.settings_ids,
            request.instance_count,
            "Native overlay settings id",
        )
        .with_context(|| format!("Invalid native settings ids for {service}"))?;
        // A repeated id would make the store undecodable; the later object
        // keeps its positional id instead.
        let mut seen = HashSet::new();
        ids.retain(|(_, settings_id)| seen.insert(settings_id.clone()));
        ids
    } else {
        Vec::new()
    };
    let items = parse_native_overlay_class_groups(
        Value::Array(batch.items),
        &batch.strings,
        1,
        request.instance_count,
        request.overlay_schema,
        request.enum_value_names_by_type,
        request.class_names,
    )
    .with_context(|| format!("Invalid native overlay items for {service}"))?;
    if batch.total != request.instance_count {
        bail!(
            "Native overlay range for {service} returned total={}; expected total={}",
            batch.total,
            request.instance_count,
        );
    }
    Ok(NativeOverlayFetch {
        metrics,
        compact_expand_ms: elapsed_ms(compact_expand_started),
        request_ms: elapsed_ms(started),
        debug_ids,
        settings_ids,
        items,
    })
}

pub(crate) fn merge_native_overlay_items(
    target: &mut [SnapshotInstance],
    additional: Vec<NativeOverlayItem>,
    class_names: &[String],
) -> Result<()> {
    for additional in additional {
        let target_instance = additional
            .instance_index
            .checked_sub(1)
            .and_then(|index| target.get_mut(index))
            .context("Native overlay instance index is out of range")?;
        let class_name = class_names
            .get(additional.class_index)
            .context("Native overlay class index is out of range")?;
        if target_instance.instance_index != Some(additional.instance_index)
            || class_name.as_str() != target_instance.class_name.as_str()
        {
            bail!(
                "Native overlay passes disagree at instance {}",
                additional.instance_index
            );
        }
        target_instance.properties.extend(additional.properties);
        target_instance.attributes.extend(additional.attributes);
    }
    Ok(())
}

pub(crate) fn rbx_instance_to_settings_records(
    instance: &rbx_dom_weak::Instance,
    database: &ReflectionDatabase<'_>,
    refs: &BytecodeModelImportRefs,
    native_filter: Option<&NativePropertyFilter>,
) -> (Map<String, Value>, Map<String, Value>, Option<String>) {
    rbx_properties_to_settings_records(
        instance.class.as_str(),
        instance.properties.iter(),
        database,
        refs,
        RbxSettingsConversionOptions {
            elide_defaults: true,
            defaults_already_elided: false,
            native_properties_pre_filtered: false,
            native_filter,
        },
    )
}

fn native_settings_enum_name(
    enum_name: Option<&str>,
    enum_value: u32,
    database: &ReflectionDatabase<'_>,
) -> String {
    enum_name
        .map(strip_enum_prefix)
        .and_then(|name| enum_item_name_by_value(database, name, enum_value))
        .unwrap_or_else(|| enum_value.to_string())
}

fn rbx_cframe_components(value: RbxCFrame) -> [f32; 12] {
    [
        value.position.x,
        value.position.y,
        value.position.z,
        value.orientation.x.x,
        value.orientation.x.y,
        value.orientation.x.z,
        value.orientation.y.x,
        value.orientation.y.y,
        value.orientation.y.z,
        value.orientation.z.x,
        value.orientation.z.y,
        value.orientation.z.z,
    ]
}

fn rbx_variant_to_native_settings_value(
    value: &RbxVariant,
    descriptor: Option<&RbxPropertyDescriptor<'_>>,
    database: &ReflectionDatabase<'_>,
    refs: &BytecodeModelImportRefs,
) -> Option<NativeSettingsValue> {
    match value {
        RbxVariant::Bool(value) => Some(NativeSettingsValue::Bool(*value)),
        RbxVariant::Int32(value) => Some(NativeSettingsValue::Int(i64::from(*value))),
        RbxVariant::Int64(value) => Some(NativeSettingsValue::Int(*value)),
        RbxVariant::Float32(value) if value.is_finite() => {
            Some(NativeSettingsValue::Float32(*value))
        }
        RbxVariant::Float64(value) if value.is_finite() => {
            Some(NativeSettingsValue::Float64(*value))
        }
        RbxVariant::String(value) => Some(NativeSettingsValue::String(value.clone())),
        RbxVariant::UniqueId(value) => Some(NativeSettingsValue::UniqueId(value.to_string())),
        RbxVariant::ContentId(value) => {
            Some(NativeSettingsValue::String(value.as_str().to_string()))
        }
        RbxVariant::Content(value) => match value.value() {
            RbxContentType::None => Some(NativeSettingsValue::String(String::new())),
            RbxContentType::Uri(value) => Some(NativeSettingsValue::String(value.clone())),
            RbxContentType::Object(value) => {
                imported_instance_index(refs, *value).map(NativeSettingsValue::Ref)
            }
            _ => None,
        },
        RbxVariant::Ref(value) => {
            imported_instance_index(refs, *value).map(NativeSettingsValue::Ref)
        }
        RbxVariant::Vector2(value) => Some(NativeSettingsValue::Vector2([value.x, value.y])),
        RbxVariant::Vector3(value) => {
            Some(NativeSettingsValue::Vector3([value.x, value.y, value.z]))
        }
        RbxVariant::UDim(value) => Some(NativeSettingsValue::UDim([
            value.scale,
            value.offset as f32,
        ])),
        RbxVariant::UDim2(value) => Some(NativeSettingsValue::UDim2([
            value.x.scale,
            value.x.offset as f32,
            value.y.scale,
            value.y.offset as f32,
        ])),
        RbxVariant::Color3(value) => Some(NativeSettingsValue::Color3([value.r, value.g, value.b])),
        RbxVariant::Color3uint8(value) => {
            let value = RbxColor3::from(*value);
            Some(NativeSettingsValue::Color3([value.r, value.g, value.b]))
        }
        RbxVariant::CFrame(value) | RbxVariant::OptionalCFrame(Some(value)) => Some(
            NativeSettingsValue::CFrame(Box::new(rbx_cframe_components(*value))),
        ),
        RbxVariant::Rect(value) => Some(NativeSettingsValue::Rect([
            value.min.x,
            value.min.y,
            value.max.x,
            value.max.y,
        ])),
        RbxVariant::Enum(value) => {
            let enum_name = descriptor.and_then(|descriptor| match &descriptor.data_type {
                RbxDataType::Enum(enum_name) => Some(*enum_name),
                _ => None,
            });
            Some(NativeSettingsValue::Enum(native_settings_enum_name(
                enum_name,
                value.to_u32(),
                database,
            )))
        }
        RbxVariant::EnumItem(value) => Some(NativeSettingsValue::Enum(native_settings_enum_name(
            Some(&value.ty),
            value.value,
            database,
        ))),
        _ => None,
    }
}

type NativeSettingsRecords = (
    Vec<NativeSettingsProperty>,
    Map<String, Value>,
    Map<String, Value>,
    Option<String>,
);

fn enum_property_descriptor<'db>(
    value: &RbxVariant,
    database: &'db ReflectionDatabase<'db>,
    class_name: &str,
    property_name: &str,
) -> Option<&'db RbxPropertyDescriptor<'db>> {
    if matches!(value, RbxVariant::Enum(_)) {
        rbx_model_property_descriptor(database, class_name, property_name)
            .or_else(|| rbx_property_descriptor(database, class_name, property_name))
    } else {
        None
    }
}

#[derive(Clone, Copy)]
pub(crate) struct RbxSettingsConversionOptions<'a> {
    pub(crate) elide_defaults: bool,
    pub(crate) defaults_already_elided: bool,
    pub(crate) native_properties_pre_filtered: bool,
    pub(crate) native_filter: Option<&'a NativePropertyFilter>,
}

/// The typed and JSON records of one captured instance. A shared string of
/// some size comes as one value for every instance that holds it.
pub(crate) fn rbx_properties_to_native_settings_records<'a>(
    class_name: &str,
    property_entries: impl IntoIterator<Item = (&'a rbx_dom_weak::Ustr, &'a RbxVariant)>,
    database: &ReflectionDatabase<'_>,
    refs: &BytecodeModelImportRefs,
    native_filter: Option<&NativePropertyFilter>,
) -> NativeSettingsRecords {
    native_settings_records(
        class_name,
        property_entries,
        database,
        refs,
        native_filter,
        (true, true),
    )
}

/// The same records with UniqueIds as editable JSON, for callers that filter
/// or rewrite those envelopes after conversion. Shared strings are editable
/// JSON too unless `share_payloads`, for a caller that keeps them as they are.
pub(crate) fn rbx_properties_to_unshared_native_settings_records<'a>(
    class_name: &str,
    property_entries: impl IntoIterator<Item = (&'a rbx_dom_weak::Ustr, &'a RbxVariant)>,
    database: &ReflectionDatabase<'_>,
    refs: &BytecodeModelImportRefs,
    native_filter: Option<&NativePropertyFilter>,
    share_payloads: bool,
) -> NativeSettingsRecords {
    native_settings_records(
        class_name,
        property_entries,
        database,
        refs,
        native_filter,
        (false, share_payloads),
    )
}

/// From this size on a shared string is held once for all its instances.
const SHARED_PAYLOAD_MIN_BYTES: usize = 256;

/// The JSON form of a shared string, one value for every instance that holds
/// it, kept for as long as a captured state uses it.
fn shared_payload_value(
    shared: &rbx_dom_weak::types::SharedString,
    json: impl FnOnce() -> Option<Value>,
) -> Option<std::sync::Arc<Value>> {
    /// The values in use by their content hash, and the size at which the
    /// ones no state holds any more are next dropped.
    static PAYLOADS: std::sync::Mutex<(Option<SharedPayloads>, usize)> =
        std::sync::Mutex::new((None, 4_096));
    type SharedPayloads = HashMap<[u8; 32], std::sync::Weak<Value>>;
    let key = <[u8; 32]>::try_from(shared.hash().as_bytes()).ok()?;
    let held = |payloads: &Option<SharedPayloads>| {
        payloads
            .as_ref()?
            .get(&key)
            .and_then(std::sync::Weak::upgrade)
    };
    if let Some(value) = held(&crate::system::LockRecover::lock_recover(&PAYLOADS).0) {
        return Some(value);
    }
    // Built outside the lock: other threads convert other instances meanwhile.
    let value = std::sync::Arc::new(json()?);
    let mut guard = crate::system::LockRecover::lock_recover(&PAYLOADS);
    if let Some(value) = held(&guard.0) {
        return Some(value);
    }
    let (payloads, prune_at) = &mut *guard;
    let payloads = payloads.get_or_insert_with(HashMap::new);
    if payloads.len() >= *prune_at {
        payloads.retain(|_, held| held.strong_count() > 0);
        *prune_at = (payloads.len() * 2).max(4_096);
    }
    payloads.insert(key, std::sync::Arc::downgrade(&value));
    Some(value)
}

pub(crate) fn native_property_keeps_json(
    class_name: &str,
    name: &str,
    native_filter: Option<&NativePropertyFilter>,
) -> bool {
    // Attributes is also the store's envelope name, not an ordinary typed row.
    name == "Attributes"
        || class_name == "Script" && name == "RunContext"
        || native_filter.is_some_and(|filter| {
            filter.reconstruct_decal_color_map && name == "TextureContent"
                || filter.reconstruct_weld_enabled && name == "State"
        })
}

fn native_settings_records<'a>(
    class_name: &str,
    property_entries: impl IntoIterator<Item = (&'a rbx_dom_weak::Ustr, &'a RbxVariant)>,
    database: &ReflectionDatabase<'_>,
    refs: &BytecodeModelImportRefs,
    native_filter: Option<&NativePropertyFilter>,
    (compact_values, share_payloads): (bool, bool),
) -> NativeSettingsRecords {
    let mut native_properties = Vec::new();
    let mut properties = Map::new();
    let mut attributes = Map::new();
    let mut source = None;

    for (property_name, variant) in property_entries {
        let property_name = property_name.as_str();
        if let RbxVariant::Attributes(rbx_attributes) = variant
            && property_name == "Attributes"
        {
            attributes.extend(rbx_attributes_to_settings_map(
                rbx_attributes,
                database,
                refs,
                false,
            ));
            continue;
        }
        if model_property_name_is_skipped(property_name) {
            continue;
        }
        if property_name.eq_ignore_ascii_case("Source") && is_lua_source_class(class_name) {
            source = rbx_variant_to_source_string(variant);
            continue;
        }
        if property_name == "Disabled"
            && rbx_reflection_class_is_a(database, class_name, "BaseScript")
        {
            if matches!(variant, RbxVariant::Bool(true)) {
                properties.insert("Enabled".to_string(), Value::Bool(false));
            }
            continue;
        }
        if rbx_variant_referent(variant).is_some_and(|referent| {
            imported_instance_index(refs, referent).is_none()
                && !refs.path_segments_by_ref.contains_key(&referent)
        }) {
            continue;
        }
        if matches!(variant, RbxVariant::OptionalCFrame(None)) {
            continue;
        }
        let descriptor = enum_property_descriptor(variant, database, class_name, property_name);
        let renamed = native_filter.and_then(|filter| filter.renamed.get(property_name));
        let output_name = renamed.map_or(property_name, String::as_str);
        // The name rbx-dom gave is held for good; only another name is looked
        // up among the names held.
        let native_name = || match renamed {
            Some(renamed) => PropertyName::from(renamed.as_str()),
            None => PropertyName::held(property_name),
        };
        // Offline import applies its engine-managed-property policy to JSON.
        // Only capture may move identity envelopes into the typed sidecar.
        let keep_json = native_property_keeps_json(class_name, output_name, native_filter)
            || !compact_values && matches!(variant, RbxVariant::UniqueId(_));
        // A value for a member the reflection database does not know keeps its
        // engine type in the store where its JSON alone would not tell it, so
        // a later build writes it as the engine declared it: a number is not
        // left out and a content value is not written as a string, which
        // Studio refuses.
        if descriptor.is_none()
            && matches!(
                variant,
                RbxVariant::Int32(_)
                    | RbxVariant::Int64(_)
                    | RbxVariant::Float32(_)
                    | RbxVariant::Float64(_)
                    | RbxVariant::Content(_)
                    | RbxVariant::ContentId(_)
                    | RbxVariant::Color3uint8(_)
                    | RbxVariant::OptionalCFrame(_)
            )
            && rbx_property_descriptor(database, class_name, property_name).is_none()
            && let Some(value) =
                rbx_variant_to_settings_json_inner(variant, None, database, refs, true)
        {
            properties.insert(output_name.to_string(), value);
            continue;
        }
        if !keep_json
            && let Some(value) =
                rbx_variant_to_native_settings_value(variant, descriptor, database, refs)
        {
            native_properties.push(NativeSettingsProperty {
                name: native_name(),
                value,
            });
        } else if share_payloads
            && let RbxVariant::SharedString(shared) = variant
            && shared.data().len() >= SHARED_PAYLOAD_MIN_BYTES
            && let Some(value) = shared_payload_value(shared, || {
                rbx_variant_to_settings_json(variant, descriptor, database, refs)
            })
        {
            native_properties.push(NativeSettingsProperty {
                name: native_name(),
                value: NativeSettingsValue::Shared(value),
            });
        } else if let Some(value) =
            rbx_variant_to_settings_json(variant, descriptor, database, refs)
        {
            properties.insert(output_name.to_string(), value);
        }
    }

    if is_lua_source_class(class_name) {
        properties.insert(
            "Source".to_string(),
            Value::String(EXTERNAL_SOURCE_MARKER.to_string()),
        );
        source = Some(source.unwrap_or_default());
    }

    (native_properties, properties, attributes, source)
}

pub(crate) fn rbx_properties_to_settings_records<'a>(
    class_name: &str,
    property_entries: impl IntoIterator<Item = (&'a rbx_dom_weak::Ustr, &'a RbxVariant)>,
    database: &ReflectionDatabase<'_>,
    refs: &BytecodeModelImportRefs,
    options: RbxSettingsConversionOptions<'_>,
) -> (Map<String, Value>, Map<String, Value>, Option<String>) {
    let mut properties = Map::new();
    let mut attributes = Map::new();
    let mut source = None;

    for (property_name, variant) in property_entries {
        let property_name = property_name.as_str();
        if let RbxVariant::Attributes(rbx_attributes) = variant
            && property_name == "Attributes"
        {
            attributes.extend(rbx_attributes_to_settings_map(
                rbx_attributes,
                database,
                refs,
                false,
            ));
            continue;
        }
        if model_property_name_is_skipped(property_name) {
            continue;
        }
        if property_name.eq_ignore_ascii_case("Source") && is_lua_source_class(class_name) {
            source = rbx_variant_to_source_string(variant);
            continue;
        }
        if property_name == "Disabled"
            && rbx_reflection_class_is_a(database, class_name, "BaseScript")
        {
            if matches!(variant, RbxVariant::Bool(true)) {
                properties.insert("Enabled".to_string(), Value::Bool(false));
            }
            continue;
        }
        if !options.native_properties_pre_filtered
            && options
                .native_filter
                .is_some_and(|filter| !filter.allowed.contains(property_name))
        {
            continue;
        }
        if options.elide_defaults
            && rbx_variant_referent(variant).is_some_and(|referent| {
                imported_instance_index(refs, referent).is_none()
                    && !refs.path_segments_by_ref.contains_key(&referent)
            })
        {
            continue;
        }
        let descriptor = enum_property_descriptor(variant, database, class_name, property_name);
        if options.elide_defaults
            && !options.defaults_already_elided
            && !crate::rbx::encode::RETAINED_DEFAULT_PROPERTIES.contains(&property_name)
        {
            let default = database
                .classes
                .get(class_name)
                .and_then(|class| database.find_default_property(class, property_name));
            let matches_default = default == Some(variant)
                || default.is_some_and(|default| {
                    let default_descriptor =
                        enum_property_descriptor(default, database, class_name, property_name);
                    match (
                        rbx_variant_to_settings_json(default, default_descriptor, database, refs),
                        rbx_variant_to_settings_json(variant, descriptor, database, refs),
                    ) {
                        (Some(default), Some(value)) => default == value,
                        _ => false,
                    }
                });
            if matches_default {
                continue;
            }
        }
        let known = descriptor.is_some()
            || rbx_model_property_descriptor(database, class_name, property_name).is_some()
            || rbx_property_descriptor(database, class_name, property_name).is_some();
        let value = if known {
            rbx_variant_to_settings_json(variant, descriptor, database, refs)
        } else {
            rbx_variant_to_persisted_settings_json(variant, None, database, refs)
        };
        if let Some(value) = value {
            let output_name = options
                .native_filter
                .and_then(|filter| filter.renamed.get(property_name))
                .map_or(property_name, String::as_str);
            properties.insert(output_name.to_string(), value);
        }
    }

    if is_lua_source_class(class_name) {
        properties.insert(
            "Source".to_string(),
            Value::String(EXTERNAL_SOURCE_MARKER.to_string()),
        );
        source = Some(source.unwrap_or_default());
    }

    (properties, attributes, source)
}

pub(crate) fn rbx_variant_to_source_string(value: &RbxVariant) -> Option<String> {
    match value {
        RbxVariant::String(value) => Some(value.clone()),
        RbxVariant::BinaryString(value) => {
            Some(String::from_utf8_lossy(value.as_ref()).to_string())
        }
        _ => None,
    }
}

pub(crate) fn rbx_attributes_to_settings_map(
    attributes: &RbxAttributes,
    database: &ReflectionDatabase<'_>,
    refs: &BytecodeModelImportRefs,
    preserve_type: bool,
) -> Map<String, Value> {
    let mut out = Map::new();
    for (name, value) in attributes {
        let value = match value {
            RbxVariant::BinaryString(value) => Some(match std::str::from_utf8(value.as_ref()) {
                Ok(text) => Value::String(text.to_string()),
                Err(_) => binary_payload_json("BinaryString", value.as_ref()),
            }),
            RbxVariant::EnumItem(value) => {
                let mut encoded = rbx_enum_to_settings_json(Some(&value.ty), value.value, database);
                if let Some(enum_type) = encoded
                    .as_object_mut()
                    .and_then(|object| object.get_mut("enumType"))
                    .and_then(|value| value.as_str())
                    .map(strip_enum_prefix)
                    .map(ToString::to_string)
                {
                    encoded["enumType"] = Value::String(enum_type);
                }
                Some(encoded)
            }
            _ => rbx_variant_to_settings_json_inner(value, None, database, refs, preserve_type),
        };
        if let Some(value) = value {
            out.insert(name.clone(), value);
        }
    }
    out
}

pub(crate) fn rbx_variant_to_settings_json(
    value: &RbxVariant,
    descriptor: Option<&RbxPropertyDescriptor<'_>>,
    database: &ReflectionDatabase<'_>,
    refs: &BytecodeModelImportRefs,
) -> Option<Value> {
    rbx_variant_to_settings_json_inner(value, descriptor, database, refs, false)
}

pub(crate) fn rbx_variant_to_persisted_settings_json(
    value: &RbxVariant,
    descriptor: Option<&RbxPropertyDescriptor<'_>>,
    database: &ReflectionDatabase<'_>,
    refs: &BytecodeModelImportRefs,
) -> Option<Value> {
    rbx_variant_to_settings_json_inner(value, descriptor, database, refs, descriptor.is_none())
}

fn rbx_variant_to_settings_json_inner(
    value: &RbxVariant,
    descriptor: Option<&RbxPropertyDescriptor<'_>>,
    database: &ReflectionDatabase<'_>,
    refs: &BytecodeModelImportRefs,
    preserve_type: bool,
) -> Option<Value> {
    match value {
        RbxVariant::Bool(value) => Some(Value::Bool(*value)),
        RbxVariant::Int32(value) if preserve_type => {
            Some(json!({"_type":"Int32","value":value}))
        }
        RbxVariant::Int32(value) => Some(json!(*value)),
        RbxVariant::Int64(value) if preserve_type => {
            Some(json!({"_type":"Int64","value":value}))
        }
        RbxVariant::Int64(value) => Some(json!(*value)),
        RbxVariant::Float32(value) if preserve_type => {
            Some(json!({"_type":"Float32","value":json_number_f64(*value as f64)}))
        }
        RbxVariant::Float32(value) => Some(json_number_f64(*value as f64)),
        RbxVariant::Float64(value) if preserve_type => {
            Some(json!({"_type":"Float64","value":json_number_f64(*value)}))
        }
        RbxVariant::Float64(value) => Some(json_number_f64(*value)),
        RbxVariant::String(value) => Some(Value::String(value.clone())),
        RbxVariant::BinaryString(value) => {
            Some(binary_payload_json("BinaryString", value.as_ref()))
        }
        RbxVariant::ContentId(value) if preserve_type => {
            Some(json!({"_type":"ContentId","value":value.as_str()}))
        }
        RbxVariant::ContentId(value) => Some(Value::String(value.as_str().to_string())),
        RbxVariant::Content(value) if preserve_type => Some(json!({
            "_type":"Content",
            "value":rbx_content_to_settings_json(value, refs)?,
        })),
        RbxVariant::Content(value) => rbx_content_to_settings_json(value, refs),
        RbxVariant::Tags(value) => Some(Value::Array(
            value.iter().map(|tag| Value::String(tag.to_string())).collect(),
        )),
        RbxVariant::Ref(value) => Some(rbx_ref_to_settings_json(*value, refs)),
        RbxVariant::Vector2(value) => Some(json!({"_type":"Vector2","x":fnum(value.x),"y":fnum(value.y)})),
        RbxVariant::Vector3(value) => Some(json!({"_type":"Vector3","x":fnum(value.x),"y":fnum(value.y),"z":fnum(value.z)})),
        RbxVariant::Vector2int16(value) => Some(json!({"_type":"Vector2int16","x":value.x,"y":value.y})),
        RbxVariant::Vector3int16(value) => Some(json!({"_type":"Vector3int16","x":value.x,"y":value.y,"z":value.z})),
        RbxVariant::UDim(value) => Some(json!({"_type":"UDim","scale":fnum(value.scale),"offset":value.offset})),
        RbxVariant::UDim2(value) => Some(json!({
            "_type":"UDim2",
            "xScale": fnum(value.x.scale),
            "xOffset": value.x.offset,
            "yScale": fnum(value.y.scale),
            "yOffset": value.y.offset,
        })),
        RbxVariant::Color3(value) => Some(json!({"_type":"Color3","r":fnum(value.r),"g":fnum(value.g),"b":fnum(value.b)})),
        RbxVariant::Color3uint8(value) if preserve_type => {
            Some(json!({"_type":"Color3uint8","r":value.r,"g":value.g,"b":value.b}))
        }
        RbxVariant::Color3uint8(value) => {
            let color = RbxColor3::from(*value);
            Some(json!({"_type":"Color3","r":color.r,"g":color.g,"b":color.b}))
        }
        RbxVariant::BrickColor(value) => Some(json!({"_type":"BrickColor","number": *value as u16})),
        RbxVariant::CFrame(value) => Some(rbx_cframe_to_settings_json(*value)),
        RbxVariant::OptionalCFrame(Some(value)) if preserve_type => {
            let mut value = rbx_cframe_to_settings_json(*value);
            value["_type"] = json!("OptionalCFrame");
            Some(value)
        }
        RbxVariant::OptionalCFrame(value) => value.map(rbx_cframe_to_settings_json).or(Some(Value::Null)),
        RbxVariant::Rect(value) => Some(json!({
            "_type":"Rect",
            "minX": fnum(value.min.x),
            "minY": fnum(value.min.y),
            "maxX": fnum(value.max.x),
            "maxY": fnum(value.max.y),
        })),
        RbxVariant::NumberRange(value) => Some(json!({"_type":"NumberRange","min":fnum(value.min),"max":fnum(value.max)})),
        RbxVariant::NumberSequence(value) => Some(Value::Object(Map::from_iter([
            ("_type".to_string(), Value::String("NumberSequence".to_string())),
            ("keypoints".to_string(), Value::Array(value.keypoints.iter().map(|keypoint| json!({
                "time": fnum(keypoint.time),
                "value": fnum(keypoint.value),
                "envelope": fnum(keypoint.envelope),
            })).collect())),
        ]))),
        RbxVariant::ColorSequence(value) => Some(Value::Object(Map::from_iter([
            ("_type".to_string(), Value::String("ColorSequence".to_string())),
            ("keypoints".to_string(), Value::Array(value.keypoints.iter().map(|keypoint| json!({
                "time": fnum(keypoint.time),
                "value": {"r": fnum(keypoint.color.r), "g": fnum(keypoint.color.g), "b": fnum(keypoint.color.b)},
            })).collect())),
        ]))),
        RbxVariant::PhysicalProperties(value) => Some(rbx_physical_properties_to_settings_json(*value)),
        RbxVariant::Font(value) => Some(rbx_font_to_settings_json(value)),
        RbxVariant::Enum(value) => {
            let enum_name = descriptor.and_then(|descriptor| match &descriptor.data_type {
                RbxDataType::Enum(enum_name) => Some(*enum_name),
                _ => None,
            });
            Some(rbx_enum_to_settings_json(enum_name, value.to_u32(), database))
        }
        RbxVariant::EnumItem(value) => Some(rbx_enum_to_settings_json(Some(&value.ty), value.value, database)),
        RbxVariant::Attributes(attributes) => Some(Value::Object(rbx_attributes_to_settings_map(
            attributes,
            database,
            refs,
            preserve_type,
        ))),
        RbxVariant::Axes(value) => Some(json!({
            "_type": "Axes",
            "axes": Value::Array(bitmask_names(value.bits(), &AXIS_NAMES)),
        })),
        RbxVariant::Faces(value) => Some(json!({
            "_type": "Faces",
            "faces": Value::Array(bitmask_names(value.bits(), &FACE_NAMES)),
        })),
        RbxVariant::Ray(value) => Some(json!({
            "_type": "Ray",
            "origin": {"x": fnum(value.origin.x), "y": fnum(value.origin.y), "z": fnum(value.origin.z)},
            "direction": {"x": fnum(value.direction.x), "y": fnum(value.direction.y), "z": fnum(value.direction.z)},
        })),
        RbxVariant::MaterialColors(value) => {
            Some(binary_payload_json("MaterialColors", &value.encode()))
        }
        RbxVariant::SharedString(value) => {
            Some(binary_payload_json("SharedString", value.as_ref()))
        }
        RbxVariant::NetAssetRef(value) => {
            Some(binary_payload_json("NetAssetRef", value.data()))
        }
        RbxVariant::Region3(value) => Some(json!({
            "_type": "Region3",
            "min": {"x": fnum(value.min.x), "y": fnum(value.min.y), "z": fnum(value.min.z)},
            "max": {"x": fnum(value.max.x), "y": fnum(value.max.y), "z": fnum(value.max.z)},
        })),
        RbxVariant::Region3int16(value) => Some(json!({
            "_type": "Region3int16",
            "min": {"x": value.min.x, "y": value.min.y, "z": value.min.z},
            "max": {"x": value.max.x, "y": value.max.y, "z": value.max.z},
        })),
        RbxVariant::UniqueId(value) => {
            Some(json!({"_type":"UniqueId","value":value.to_string()}))
        }
        RbxVariant::SecurityCapabilities(value) => {
            Some(json!({"_type":"SecurityCapabilities","bits":value.bits().to_string()}))
        }
        _ => None,
    }
}

pub(crate) fn json_number_f64(value: f64) -> Value {
    if let Some(number) = Number::from_f64(value) {
        return Value::Number(number);
    }
    nonfinite_float_json(value)
}

pub(crate) fn nonfinite_float_json(value: f64) -> Value {
    let text = if value.is_nan() {
        "nan"
    } else if value > 0.0 {
        "inf"
    } else {
        "-inf"
    };
    json!({ "_type": "Float", "value": text })
}

pub(crate) fn nonfinite_float_from_json(value: &Value) -> Option<f64> {
    let object = value.as_object()?;
    let encoded = if object.get("_type").and_then(Value::as_str) == Some("Float") {
        object.get("value").and_then(Value::as_str)
    } else if object.get("t").and_then(Value::as_str) == Some("numeric") {
        object.get("v").and_then(Value::as_str)
    } else {
        None
    }?;
    match encoded {
        "nan" => Some(f64::NAN),
        "inf" => Some(f64::INFINITY),
        "-inf" => Some(f64::NEG_INFINITY),
        _ => None,
    }
}

pub(crate) fn canonicalize_nonfinite_float_json(value: Value) -> Value {
    nonfinite_float_from_json(&value)
        .map(nonfinite_float_json)
        .unwrap_or(value)
}

fn rbx_cframe_to_settings_json(value: RbxCFrame) -> Value {
    json!({
        "_type": "CFrame",
        "components": rbx_cframe_components(value).iter().map(|component| fnum(*component)).collect::<Vec<_>>(),
    })
}

/// Composite components go through the same non-finite marker as scalars;
/// `json!` would turn an infinite component into `null`.
fn fnum(value: impl Into<f64>) -> Value {
    json_number_f64(value.into())
}

fn rbx_content_to_settings_json(
    value: &RbxContent,
    refs: &BytecodeModelImportRefs,
) -> Option<Value> {
    match value.value() {
        RbxContentType::None => Some(Value::String(String::new())),
        RbxContentType::Uri(uri) => Some(Value::String(uri.clone())),
        RbxContentType::Object(referent) => Some(rbx_ref_to_settings_json(*referent, refs)),
        _ => None,
    }
}

fn rbx_ref_to_settings_json(referent: RbxRef, refs: &BytecodeModelImportRefs) -> Value {
    let mut out = Map::new();
    out.insert("_type".to_string(), Value::String("Ref".to_string()));
    if let Some(new_index) = imported_instance_index(refs, referent) {
        out.insert("instanceIndex".to_string(), json!((new_index + 1) as u64));
        if let Some(settings_id) = refs.settings_id_by_ref.get(&referent) {
            out.insert("settingsId".to_string(), Value::String(settings_id.clone()));
        }
    }
    if let Some(path_segments) = refs.path_segments_by_ref.get(&referent) {
        out.insert(
            "pathSegments".to_string(),
            Value::Array(path_segments.iter().cloned().map(Value::String).collect()),
        );
    }
    if let Some(path_ordinals) = refs.path_ordinals_by_ref.get(&referent) {
        out.insert(
            "pathOrdinals".to_string(),
            Value::Array(
                path_ordinals
                    .iter()
                    .map(|ordinal| json!(*ordinal as u64))
                    .collect(),
            ),
        );
    }
    Value::Object(out)
}

fn rbx_enum_to_settings_json(
    enum_name: Option<&str>,
    enum_value: u32,
    database: &ReflectionDatabase<'_>,
) -> Value {
    let mut out = Map::new();
    out.insert("_type".to_string(), Value::String("EnumItem".to_string()));
    if let Some(enum_name) = enum_name.map(strip_enum_prefix) {
        out.insert(
            "enumType".to_string(),
            Value::String(format!("Enum.{enum_name}")),
        );
        if let Some(name) = enum_item_name_by_value(database, enum_name, enum_value) {
            out.insert("name".to_string(), Value::String(name));
        }
    }
    out.entry("name".to_string())
        .or_insert_with(|| Value::String(enum_value.to_string()));
    out.insert("value".to_string(), json!(enum_value));
    Value::Object(out)
}

pub(crate) fn rbx_font_to_settings_json(value: &RbxFont) -> Value {
    let mut out = Map::new();
    out.insert("_type".to_string(), Value::String("Font".to_string()));
    out.insert("family".to_string(), Value::String(value.family.clone()));
    out.insert(
        "weight".to_string(),
        Value::String(rbx_font_weight_name(value.weight).to_string()),
    );
    out.insert(
        "style".to_string(),
        Value::String(rbx_font_style_name(value.style).to_string()),
    );
    if let Some(cached_face_id) = value.cached_face_id.as_ref()
        && !cached_face_id.is_empty()
    {
        out.insert(
            "cachedFaceId".to_string(),
            Value::String(cached_face_id.clone()),
        );
    }
    Value::Object(out)
}

fn rbx_physical_properties_to_settings_json(value: RbxPhysicalProperties) -> Value {
    match value {
        RbxPhysicalProperties::Default => json!({
            "_type": "PhysicalProperties",
            "customPhysics": false,
        }),
        RbxPhysicalProperties::Custom(value) => json!({
            "_type": "PhysicalProperties",
            "density": value.density(),
            "friction": value.friction(),
            "elasticity": value.elasticity(),
            "frictionWeight": value.friction_weight(),
            "elasticityWeight": value.elasticity_weight(),
            "acousticAbsorption": value.acoustic_absorption(),
        }),
    }
}

fn rbx_font_weight_name(value: RbxFontWeight) -> &'static str {
    match value {
        RbxFontWeight::Thin => "Thin",
        RbxFontWeight::ExtraLight => "ExtraLight",
        RbxFontWeight::Light => "Light",
        RbxFontWeight::Medium => "Medium",
        RbxFontWeight::SemiBold => "SemiBold",
        RbxFontWeight::Bold => "Bold",
        RbxFontWeight::ExtraBold => "ExtraBold",
        RbxFontWeight::Heavy => "Heavy",
        _ => "Regular",
    }
}

fn rbx_font_style_name(value: RbxFontStyle) -> &'static str {
    match value {
        RbxFontStyle::Italic => "Italic",
        _ => "Normal",
    }
}
