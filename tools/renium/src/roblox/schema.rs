use std::collections::HashMap;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const MATERIAL_SERVICE_CLASS: &str = "MaterialService";
pub(crate) const MATERIAL_VARIANT_CLASS: &str = "MaterialVariant";
pub(crate) const TEXTURE_PACK_PROPERTY: &str = "TexturePack";
pub(crate) const USE_2022_MATERIALS_PROPERTY: &str = "Use2022Materials";
pub(crate) const MESH_INITIAL_SIZE_PROPERTY: &str = "InitialSize";
pub(crate) const MESH_SIZE_TRANSPORT_PROPERTY: &str = "MeshSize";

pub(crate) fn has_protected_texture_pack(class_name: &str) -> bool {
    matches!(
        class_name,
        "Decal" | MATERIAL_VARIANT_CLASS | "SurfaceAppearance" | "TerrainDetail"
    )
}

pub(crate) type PropertySchemaMap = HashMap<String, Vec<PropertySchemaEntry>>;
pub(crate) type EnumValueNameMap = HashMap<String, HashMap<i64, String>>;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PropertySchemaEntry {
    pub(crate) name: String,
    pub(crate) type_id: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) enum_type: Option<String>,
}

pub(crate) const TYPE_ID_BOOL: u8 = 1;
pub(crate) const TYPE_ID_NUMBER: u8 = 2;
pub(crate) const TYPE_ID_STRING: u8 = 3;
pub(crate) const TYPE_ID_VECTOR2: u8 = 4;
pub(crate) const TYPE_ID_VECTOR3: u8 = 5;
pub(crate) const TYPE_ID_UDIM: u8 = 6;
pub(crate) const TYPE_ID_UDIM2: u8 = 7;
pub(crate) const TYPE_ID_COLOR3: u8 = 8;
pub(crate) const TYPE_ID_BRICK_COLOR: u8 = 9;
pub(crate) const TYPE_ID_ENUM_ITEM: u8 = 10;
pub(crate) const TYPE_ID_CFRAME: u8 = 11;
pub(crate) const TYPE_ID_RECT: u8 = 12;
pub(crate) const TYPE_ID_FONT: u8 = 13;
pub(crate) const TYPE_ID_COLOR_SEQUENCE: u8 = 14;
pub(crate) const TYPE_ID_NUMBER_SEQUENCE: u8 = 15;
pub(crate) const TYPE_ID_REF: u8 = 16;
pub(crate) const TYPE_ID_CONTENT_ID: u8 = 17;
pub(crate) const TYPE_ID_BINARY_STRING: u8 = 18;
pub(crate) const TYPE_ID_NUMBER_RANGE: u8 = 19;
pub(crate) const TYPE_ID_PHYSICAL_PROPERTIES: u8 = 20;
pub(crate) const TYPE_ID_AXES: u8 = 21;
pub(crate) const TYPE_ID_FACES: u8 = 22;
pub(crate) const TYPE_ID_RAY: u8 = 23;

pub(crate) const AXIS_NAMES: [(u8, &str); 3] = [(1, "X"), (2, "Y"), (4, "Z")];
pub(crate) const FACE_NAMES: [(u8, &str); 6] = [
    (1, "Right"),
    (2, "Top"),
    (4, "Back"),
    (8, "Left"),
    (16, "Bottom"),
    (32, "Front"),
];

pub(crate) fn parse_property_schema_map(value: Option<&Value>) -> Result<PropertySchemaMap> {
    let Some(value) = value else {
        return Ok(HashMap::new());
    };
    let Some(classes) = value.as_object() else {
        bail!("propertySchemaByClass must be an object");
    };

    let mut out = HashMap::with_capacity(classes.len());
    for (class_name, property_entries_value) in classes {
        let entries = property_entries_value
            .as_array()
            .with_context(|| format!("propertySchemaByClass.{class_name} must be an array"))?
            .iter()
            .filter_map(|value| {
                let fields = value.as_array()?;
                let name = fields.first()?.as_str()?.to_string();
                let type_id = fields.get(1)?.as_u64()? as u8;
                let enum_type = fields
                    .get(2)
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                Some(PropertySchemaEntry {
                    name,
                    type_id,
                    enum_type,
                })
            })
            .collect::<Vec<_>>();
        if !entries.is_empty() {
            out.insert(class_name.clone(), entries);
        }
    }
    Ok(out)
}

pub(crate) fn parse_enum_value_name_map(value: Option<&Value>) -> Result<EnumValueNameMap> {
    let Some(value) = value else {
        return Ok(HashMap::new());
    };
    if let Some(items) = value.as_array()
        && items.is_empty()
    {
        return Ok(HashMap::new());
    }
    let Some(enum_types) = value.as_object() else {
        bail!("enumValueNamesByType must be an object");
    };

    let mut out = HashMap::with_capacity(enum_types.len());
    for (enum_type, value_names_value) in enum_types {
        let value_names = value_names_value
            .as_object()
            .with_context(|| format!("enumValueNamesByType.{enum_type} must be an object"))?;
        let mut by_value = HashMap::with_capacity(value_names.len());
        for (raw_value, name_value) in value_names {
            let Ok(enum_value) = raw_value.parse::<i64>() else {
                continue;
            };
            let Some(name) = name_value.as_str().filter(|name| !name.is_empty()) else {
                continue;
            };
            by_value.insert(enum_value, name.to_string());
        }
        if !by_value.is_empty() {
            out.insert(enum_type.clone(), by_value);
        }
    }
    Ok(out)
}
