//! Reads the list of classes that Roblox publishes for each version of Studio,
//! `https://setup.rbxcdn.com/VERSION-Full-API-Dump.json`.

use std::{borrow::Cow, fmt::Write};

use rbx_reflection::{
    ClassDescriptor, DataType, EnumDescriptor, PropertyDescriptor, PropertyKind,
    PropertySerialization, PropertyTag, ReflectionDatabase, Scriptability,
};
use rbx_types::{
    CFrame, ContentId, Enum, Matrix3, NumberRange, NumberSequence, NumberSequenceKeypoint, UDim,
    UDim2, Variant, VariantType, Vector2, Vector3,
};
use serde::{de::IgnoredAny, Deserialize};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Dump<'a> {
    #[serde(borrow)]
    pub classes: Vec<DumpClass<'a>>,
    #[serde(borrow)]
    pub enums: Vec<DumpEnum<'a>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DumpClass<'a> {
    pub name: &'a str,
    pub superclass: &'a str,
    #[serde(borrow, default)]
    pub tags: Vec<Tag<'a>>,
    #[serde(borrow)]
    pub members: Vec<DumpMember<'a>>,
}

/// A property, function, event or callback. Only a property has a type.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DumpMember<'a> {
    pub member_type: &'a str,
    /// A few have quotes in them, which JSON escapes.
    #[serde(borrow)]
    pub name: Cow<'a, str>,
    #[serde(borrow)]
    pub security: Security<'a>,
    #[serde(borrow)]
    pub value_type: Option<ValueType<'a>>,
    pub serialization: Option<Serialization>,
    /// As text, where a new instance of the very class has one.
    #[serde(borrow)]
    pub default: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    pub tags: Vec<Tag<'a>>,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ValueType<'a> {
    pub name: &'a str,
    pub category: &'a str,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum Security<'a> {
    Same(&'a str),
    #[serde(rename_all = "PascalCase")]
    Property {
        read: &'a str,
        write: &'a str,
    },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Serialization {
    pub can_save: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DumpEnum<'a> {
    pub name: &'a str,
    #[serde(borrow)]
    pub items: Vec<DumpEnumItem<'a>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DumpEnumItem<'a> {
    pub name: &'a str,
    pub value: u32,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum Tag<'a> {
    Regular(&'a str),
    Named(IgnoredAny),
}

fn has_tag(tags: &[Tag<'_>], name: &str) -> bool {
    tags.iter()
        .any(|tag| matches!(tag, Tag::Regular(tag) if *tag == name))
}

/// Those this crate has a name for.
fn known_tags<'a, Known: std::str::FromStr>(
    tags: &'a [Tag<'_>],
) -> impl Iterator<Item = Known> + 'a {
    tags.iter().filter_map(|tag| match tag {
        Tag::Regular(tag) => tag.parse().ok(),
        Tag::Named(_) => None,
    })
}

impl DumpMember<'_> {
    fn is_saved(&self) -> bool {
        !has_tag(&self.tags, "ReadOnly")
            && self.serialization.as_ref().is_some_and(|how| how.can_save)
    }

    fn scriptability(&self) -> Scriptability {
        let (read, write) = match &self.security {
            Security::Same(both) => (both, both),
            Security::Property { read, write } => (read, write),
        };
        let is_open = |security: &str| matches!(security, "None" | "PluginSecurity");
        if has_tag(&self.tags, "NotScriptable") {
            return Scriptability::None;
        }
        match (
            is_open(read),
            is_open(write) && !has_tag(&self.tags, "ReadOnly"),
        ) {
            (true, true) => Scriptability::ReadWrite,
            (true, false) => Scriptability::Read,
            (false, true) => Scriptability::Write,
            (false, false) => Scriptability::None,
        }
    }

    /// Whether this holds what scripts know as `other` in saved places: Studio
    /// saves `HeadOverride` as `HeadOverrideStorage`.
    fn holds(&self, other: &DumpMember<'_>) -> bool {
        let named = self.name.strip_prefix(&*other.name);
        matches!(
            named,
            Some("Storage" | "Serialize" | "Serialized" | "Internal" | "_XML")
        ) && self.is_saved()
            && !other.is_saved()
            && has_tag(&self.tags, "NotScriptable")
            && matches!(other.scriptability(), Scriptability::ReadWrite)
            && self.value_type == other.value_type
    }
}

/// The database of what a dump describes. A property whose type this crate does
/// not have is left out, and so is a default value that the dump does not write
/// exactly. A class that is only a base has none.
pub fn to_database<'db>(dump: &'db Dump<'_>) -> ReflectionDatabase<'db> {
    let mut database = ReflectionDatabase::new();
    for dumped in &dump.classes {
        let mut class = ClassDescriptor::new(dumped.name);
        class.superclass = Some(dumped.superclass).filter(|name| *name != "<<<ROOT>>>");
        class.tags = known_tags(&dumped.tags).collect();
        for member in &dumped.members {
            let Some(value_type) = &member.value_type else {
                continue;
            };
            let type_name = value_type.name;
            let data_type = match value_type.category {
                "Enum" => DataType::Enum(type_name),
                "Class" => DataType::Value(VariantType::Ref),
                _ => match variant_type_from_str(type_name) {
                    Some(known) => DataType::Value(known),
                    None => {
                        // Studio saves QDir and QFont only in its settings.
                        if member.is_saved() && type_name != "QDir" && type_name != "QFont" {
                            log::warn!(
                                "Property {}.{} serializes, but its data type ({}) is unimplemented",
                                dumped.name,
                                member.name,
                                type_name
                            );
                        }
                        continue;
                    }
                },
            };
            let mut others = dumped.members.iter();
            let kind = if let Some(other) = others.clone().find(|other| member.holds(other)) {
                PropertyKind::Alias {
                    alias_for: &other.name,
                }
            } else {
                let serialization = match others.find(|other| other.holds(member)) {
                    Some(other) => PropertySerialization::SerializesAs(&other.name),
                    None if member.is_saved() => PropertySerialization::Serializes,
                    None => PropertySerialization::DoesNotSerialize,
                };
                PropertyKind::Canonical { serialization }
            };
            let mut property = PropertyDescriptor::new(&member.name, data_type);
            property.scriptability = member.scriptability();
            property.tags = known_tags::<PropertyTag>(&member.tags).collect();
            property.kind = kind;
            let is_saved = !matches!(
                property.kind,
                PropertyKind::Alias { .. }
                    | PropertyKind::Canonical {
                        serialization: PropertySerialization::DoesNotSerialize
                    }
            );
            if let Some(value) = (member.default.as_deref())
                .filter(|text| is_saved && !text.starts_with("__api_dump_"))
                .and_then(|text| default_value(dump, &property.data_type, text))
            {
                class.default_properties.insert(&member.name, value);
            }
            class.properties.insert(&member.name, property);
        }
        database.classes.insert(dumped.name, class);
    }
    for dumped in &dump.enums {
        let mut known = EnumDescriptor::new(dumped.name);
        let items = dumped.items.iter();
        known.items = items.map(|item| (item.name, item.value)).collect();
        database.enums.insert(dumped.name, known);
    }
    database
}

/// The numbers of a text such as `{0, 5}, {0, 5}`, which has nothing else.
fn numbers(text: &str) -> Option<Vec<f32>> {
    let words = text.split(|sign: char| sign.is_whitespace() || ",{}".contains(sign));
    let words = words.filter(|word| !word.is_empty());
    words.map(|word| word.parse().ok()).collect()
}

fn default_value(dump: &Dump<'_>, data_type: &DataType<'_>, text: &str) -> Option<Variant> {
    let kind = match data_type {
        DataType::Enum(name) => {
            let known = dump.enums.iter().find(|known| known.name == *name)?;
            let item = known.items.iter().find(|item| item.name == text)?;
            return Some(Enum::from_u32(item.value).into());
        }
        DataType::Value(kind) => *kind,
        _ => return None,
    };
    match kind {
        VariantType::Bool => return text.parse::<bool>().ok().map(Variant::from),
        VariantType::Int32 => return text.parse::<i32>().ok().map(Variant::from),
        VariantType::Int64 => return text.parse::<i64>().ok().map(Variant::from),
        VariantType::Float32 => return text.parse::<f32>().ok().map(Variant::from),
        VariantType::Float64 => return text.parse::<f64>().ok().map(Variant::from),
        VariantType::String => return Some(text.to_string().into()),
        VariantType::ContentId => return Some(ContentId::from(text).into()),
        _ => {}
    }
    Some(match (kind, numbers(text)?.as_slice()) {
        (VariantType::Vector2, &[x, y]) => Vector2::new(x, y).into(),
        (VariantType::Vector3, &[x, y, z]) => Vector3::new(x, y, z).into(),
        (VariantType::UDim, &[scale, offset]) => UDim::new(scale, offset as i32).into(),
        (VariantType::UDim2, &[x_scale, x, y_scale, y]) => {
            UDim2::new(UDim::new(x_scale, x as i32), UDim::new(y_scale, y as i32)).into()
        }
        (VariantType::NumberRange, &[least, most]) => NumberRange::new(least, most).into(),
        (VariantType::NumberSequence, points) if points.len() % 3 == 0 => {
            let keypoints = points.chunks_exact(3);
            let keypoints = keypoints
                .map(|point| NumberSequenceKeypoint::new(point[0], point[1], point[2]))
                .collect();
            NumberSequence { keypoints }.into()
        }
        (VariantType::CFrame, &[x, y, z, a, b, c, d, e, f, g, h, i]) => CFrame::new(
            Vector3::new(x, y, z),
            Matrix3::new(
                Vector3::new(a, b, c),
                Vector3::new(d, e, f),
                Vector3::new(g, h, i),
            ),
        )
        .into(),
        _ => return None,
    })
}

/// A line for each class that has events, methods or callbacks:
/// `Class/events:methods:callbacks:methods and events of plugins:those of
/// Roblox's own scripts`, each list with spaces between its names.
pub fn members(dump: &Dump<'_>) -> String {
    let mut lines = Vec::new();
    for class in &dump.classes {
        let mut lists: [Vec<&str>; 5] = Default::default();
        for member in &class.members {
            let Security::Same(security) = &member.security else {
                continue;
            };
            let list = match (*security, member.member_type) {
                ("None", "Event") => 0,
                ("None", "Function") => 1,
                ("None", "Callback") => 2,
                ("PluginSecurity", _) => 3,
                _ => 4,
            };
            lists[list].push(&member.name);
        }
        let mut line = format!("{}/", class.name);
        for (index, list) in lists.iter_mut().enumerate() {
            list.sort_unstable();
            let _ = write!(
                line,
                "{}{}",
                if index > 0 { ":" } else { "" },
                list.join(" ")
            );
        }
        let line = line.trim_end_matches(':');
        if !line.ends_with('/') {
            lines.push(line.to_string());
        }
    }
    lines.sort_unstable();
    lines.push(String::new());
    lines.join("\n")
}

fn variant_type_from_str(type_name: &str) -> Option<VariantType> {
    Some(match type_name {
        "Axes" => VariantType::Axes,
        "BinaryString" => VariantType::BinaryString,
        "BrickColor" => VariantType::BrickColor,
        "CFrame" => VariantType::CFrame,
        "Color3" => VariantType::Color3,
        "Color3uint8" => VariantType::Color3uint8,
        "ColorSequence" => VariantType::ColorSequence,
        "Content" => VariantType::Content,
        "ContentId" => VariantType::ContentId,
        "Faces" => VariantType::Faces,
        "Font" => VariantType::Font,
        "Instance" => VariantType::Ref,
        "NetAssetRef" => VariantType::NetAssetRef,
        "NumberRange" => VariantType::NumberRange,
        "NumberSequence" => VariantType::NumberSequence,
        "OptionalCoordinateFrame" => VariantType::OptionalCFrame,
        "PhysicalProperties" => VariantType::PhysicalProperties,
        "Ray" => VariantType::Ray,
        "Rect" => VariantType::Rect,
        "Region3" => VariantType::Region3,
        "Region3int16" => VariantType::Region3int16,
        "SecurityCapabilities" => VariantType::SecurityCapabilities,
        "SharedString" => VariantType::SharedString,
        "UDim" => VariantType::UDim,
        "UDim2" => VariantType::UDim2,
        "UniqueId" => VariantType::UniqueId,
        "Vector2" => VariantType::Vector2,
        "Vector2int16" => VariantType::Vector2int16,
        "Vector3" => VariantType::Vector3,
        "Vector3int16" => VariantType::Vector3int16,
        "bool" => VariantType::Bool,
        "double" => VariantType::Float64,
        "float" => VariantType::Float32,
        "int" => VariantType::Int32,
        "int64" => VariantType::Int64,
        "string" => VariantType::String,

        // ProtectedString is handled as the same as string
        "ProtectedString" => VariantType::String,

        _ => return None,
    })
}
