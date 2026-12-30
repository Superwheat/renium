//! What the tests of `rbx test --offline` ask Renium for beside the place:
//! what Roblox's classes have, JSON, hashes, random numbers and model files.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::OnceLock;

use base64_fast::Engine as _;
use base64_fast::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD};
use mlua::{Lua, Table, Value};
use rbx_dom_weak::types::{BrickColor, Variant, VariantType};
use rbx_dom_weak::{InstanceBuilder, Ustr};
use rbx_reflection::{
    ClassDescriptor, ClassTag, DataType, PropertyDescriptor, PropertyKind, PropertySerialization,
    ReflectionDatabase, Scriptability,
};

use super::unit_tests::{Place, on_place};
use super::unit_world::World;
use crate::rbx::encode::rbx_serialized_property_name_for_logical;

/// The events, methods and callbacks of each class, a class a line, written by
/// `tools/generate-type-checker.mjs`.
const MEMBERS: &str = include_str!("unit_members.txt");

/// The names new instances get where that is not their class.
const NAMES: &str = "BinaryStringValue Value; BindableEvent Event; BindableFunction Function; BlockMesh Mesh; BloomEffect Bloom; BlurEffect Blur; BodyColors Body Colors; BoolValue Value; BrickColorValue Value; CFrameValue Value; Color3Value Value; ColorCorrectionEffect ColorCorrection; ColorGradingEffect ColorGrading; CornerWedgePart CornerWedge; CylinderMesh Mesh; DepthOfFieldEffect DepthOfField; DoubleConstrainedValue Value; FileMesh Mesh; GeneratedFolder Folder; Hint Message; IntConstrainedValue Value; IntValue Value; IntersectOperation Intersection; NegateOperation NegativePart; NumberPose Pose; NumberValue Value; ObjectValue Value; Pants Clothing; Plane PlaneConstraint; RayValue Value; Shirt Clothing; ShirtGraphic Shirt Graphic; SpecialMesh Mesh; StringValue Value; SunRaysEffect SunRays; TrussPart Truss; UnionOperation Union; Vector3Value Value; WedgePart Wedge; AnimationGraphDefinition Instance; AnimationNodeDefinition Instance; AudioSearchParams Instance; CurveAnimation Instance; DataStoreGetOptions Instance; DataStoreIncrementOptions Instance; DataStoreOptions Instance; DataStoreSetOptions Instance; EulerRotationCurve Instance; ExperienceInviteOptions Instance; FloatCurve Instance; GetTextBoundsParams Instance; HumanoidController Instance; MarkerCurve Instance; RotationCurve Instance; TeleportOptions Instance; TextChatMessageProperties Instance; BubbleChatMessageProperties Instance; ValueCurve Instance; Vector3Curve Instance; VehicleController Instance; UserGameSettings GameSettings";

/// The kind of a member, and its proper name, type, enum, access and the other
/// name of its value where it is a property.
type Member = (
    &'static str,
    Option<&'static str>,
    Option<String>,
    Option<&'static str>,
    Option<&'static str>,
    Option<&'static str>,
);

/// Which list of `MEMBERS` a class has a name in.
fn listed(class: &str, name: &str) -> Option<&'static str> {
    static LISTS: OnceLock<HashMap<&str, &str>> = OnceLock::new();
    let lists = LISTS.get_or_init(|| {
        let lines = MEMBERS.lines();
        lines.filter_map(|line| line.split_once('/')).collect()
    });
    let mut lists = lists.get(class)?.split(':');
    ["event", "method", "callback"].into_iter().find(|_| {
        let list = lists.next().unwrap_or_default();
        list.split(' ').any(|held| held == name)
    })
}

fn bases<'db>(
    database: &'db ReflectionDatabase<'db>,
    class: &str,
) -> impl Iterator<Item = &'db ClassDescriptor<'db>> {
    let class = database.classes.get(class);
    class
        .into_iter()
        .flat_map(|class| database.superclasses_iter(class))
}

/// The property that has the same value as another kind: a `Content` for an
/// address, a `Font` for one of Enum.Font.
fn twin(
    database: &'static ReflectionDatabase<'static>,
    class: &'static ClassDescriptor<'static>,
    property: &PropertyDescriptor<'static>,
) -> Option<&'static str> {
    let saved = |name: &str| rbx_serialized_property_name_for_logical(database, class.name, name);
    let is_new = |property: &PropertyDescriptor<'_>| {
        matches!(
            property.data_type,
            DataType::Value(VariantType::Content | VariantType::Font)
        )
    };
    if is_new(property) {
        let mut others = class.properties.values().filter(|other| {
            !is_new(other)
                && matches!(other.kind, PropertyKind::Canonical { .. })
                && saved(other.name) == Some(property.name)
        });
        return others.next().map(|other| other.name);
    }
    let other = class.properties.get(saved(property.name)?)?;
    is_new(other).then_some(other.name)
}

fn member(
    database: &'static ReflectionDatabase<'static>,
    class: &str,
    name: &str,
) -> Option<Member> {
    for class in bases(database, class) {
        if let Some(property) = class.properties.get(name) {
            let proper = match &property.kind {
                PropertyKind::Alias { alias_for } => alias_for,
                _ => property.name,
            };
            let saved = match &property.kind {
                PropertyKind::Canonical {
                    serialization: PropertySerialization::SerializesAs(name),
                } => class.properties.get(name),
                _ => None,
            };
            let kept = saved.map(|saved| saved.data_type.ty());
            let (kind, enum_name) = match &property.data_type {
                DataType::Enum(name) => ("Enum".to_string(), Some(*name)),
                _ if kept == Some(VariantType::Color3uint8) => ("Color3uint8".to_string(), None),
                DataType::Value(kind) => (format!("{kind:?}"), None),
                _ => return None,
            };
            let access = match property.scriptability {
                Scriptability::ReadWrite => "rw",
                Scriptability::Read => "r",
                Scriptability::Write => "w",
                _ => "none",
            };
            return Some((
                "property",
                Some(proper),
                Some(kind),
                enum_name,
                Some(access),
                twin(database, class, property),
            ));
        }
        if let Some(kind) = listed(class.name, name) {
            return Some((kind, None, None, None, None, None));
        }
    }
    listed("Object", name).map(|kind| (kind, None, None, None, None, None))
}

fn write_number(text: &mut String, number: f64) {
    if !number.is_finite() {
        let value = match number {
            number if number.is_nan() => "nan",
            number if number > 0.0 => "inf",
            _ => "-inf",
        };
        let _ = write!(text, r#"{{"m":null,"t":"numeric","v":"{value}"}}"#);
        return;
    }
    let size = number.abs();
    let _ = match size == 0.0 || (1e-6..1e21).contains(&size) {
        true => write!(text, "{number}"),
        false => write!(text, "{number:e}"),
    };
}

fn write_text(text: &mut String, held: &mlua::String) {
    let held = held.to_string_lossy();
    text.push_str(&serde_json::Value::String(held).to_string());
}

/// A value as HttpService writes it: of a table with both a list and names
/// only the list, and null for what is no data.
fn write_json(text: &mut String, value: &Value, above: &mut Vec<Table>) -> anyhow::Result<()> {
    match value {
        Value::Boolean(value) => drop(write!(text, "{value}")),
        Value::Integer(value) => drop(write!(text, "{value}")),
        Value::Number(value) => write_number(text, *value),
        Value::String(value) => write_text(text, value),
        Value::Table(table)
            if table
                .metatable()
                .is_none_or(|meta| !meta.contains_key("__type").unwrap_or(false)) =>
        {
            if above.contains(table) {
                anyhow::bail!("tables cannot be cyclic");
            }
            above.push(table.clone());
            let length = table.raw_len();
            if length > 0 || table.is_empty() {
                text.push('[');
                for index in 1..=length {
                    if index > 1 {
                        text.push(',');
                    }
                    write_json(text, &table.raw_get::<Value>(index)?, above)?;
                }
                text.push(']');
            } else {
                text.push('{');
                let mut is_first = true;
                for pair in table.pairs::<Value, Value>() {
                    let (key, value) = pair?;
                    if !std::mem::take(&mut is_first) {
                        text.push(',');
                    }
                    match &key {
                        Value::String(key) => write_text(text, key),
                        key => {
                            text.push('"');
                            write_json(text, key, above)?;
                            text.push('"');
                        }
                    }
                    text.push(':');
                    write_json(text, &value, above)?;
                }
                text.push('}');
            }
            above.pop();
        }
        _ => text.push_str("null"),
    }
    Ok(())
}

/// JSON as HttpService reads it, null as nil.
fn read_json(lua: &Lua, value: serde_json::Value) -> mlua::Result<Value> {
    use serde_json::Value as Json;
    Ok(match value {
        Json::Null => Value::Nil,
        Json::Bool(value) => Value::Boolean(value),
        Json::Number(value) => Value::Number(value.as_f64().unwrap_or_default()),
        Json::String(value) => Value::String(lua.create_string(value)?),
        Json::Array(items) => {
            let table = lua.create_table_with_capacity(items.len(), 0)?;
            for (index, item) in items.into_iter().enumerate() {
                table.raw_set(index + 1, read_json(lua, item)?)?;
            }
            Value::Table(table)
        }
        Json::Object(items) => {
            let table = lua.create_table_with_capacity(0, items.len())?;
            for (key, item) in items {
                table.raw_set(key, read_json(lua, item)?)?;
            }
            Value::Table(table)
        }
    })
}

fn hash(name: &str, bytes: &[u8]) -> Option<Vec<u8>> {
    use md5::Digest as _;
    use sha2::Digest as _;
    Some(match name {
        "Md5" => md5::Md5::digest(bytes).to_vec(),
        "Sha1" => sha1::Sha1::digest(bytes).to_vec(),
        "Sha256" => sha2::Sha256::digest(bytes).to_vec(),
        "Blake3" => blake3::hash(bytes).as_bytes().to_vec(),
        _ => return None,
    })
}

/// Fills a buffer with the next numbers of Luau's own generator, whose state
/// stands in its first eight bytes.
fn draw(numbers: &mlua::Buffer) {
    let mut state = u64::from_le_bytes(numbers.read_bytes(0));
    for at in (8..numbers.len()).step_by(4) {
        let old = state;
        state = next(old);
        let mixed = (((old >> 18) ^ old) >> 27) as u32;
        numbers.write_bytes(at, &mixed.rotate_right((old >> 59) as u32).to_le_bytes());
    }
    numbers.write_bytes(0, &state.to_le_bytes());
}

fn next(state: u64) -> u64 {
    state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(105)
}

fn bricks() -> String {
    // This one has another name in Studio.
    let name = |brick: BrickColor| brick.to_string().replace("Dirt brown", "Medium brown");
    let colors = (1..=1032).filter_map(|number| Some((number, BrickColor::from_number(number)?)));
    colors.fold(String::new(), |mut text, (number, brick)| {
        let color = brick.to_color3uint8();
        let (color, name) = ([color.r, color.g, color.b], name(brick));
        let _ = writeln!(
            text,
            "{number} {} {} {} {name}",
            color[0], color[1], color[2]
        );
        text
    })
}

/// Puts the instances of a model file beside the place, and gives their rows.
fn add_model(place: &mut Place, world: &mut World, file: &str) -> anyhow::Result<Vec<usize>> {
    let named = [PathBuf::from(file), place.root.join(file)];
    let found = named.iter().find(|path| path.is_file());
    let found = found.ok_or_else(|| anyhow::anyhow!("There is no {file}"))?;
    let mut model = crate::rbx::model::read_model_to_import(found)?;
    let folder = InstanceBuilder::new("Folder");
    let folder = place.dom.insert(rbx_dom_weak::types::Ref::none(), folder);
    let first = place.count() + 1;
    let mut roots = Vec::new();
    for root in model.root().children().to_vec() {
        model.transfer(root, &mut place.dom, folder);
        let added = place.dom.descendants_of(root);
        let added = added.map(rbx_dom_weak::Instance::referent);
        let added = added.collect::<Vec<_>>();
        roots.push(place.count() + 1);
        added.into_iter().for_each(|one| place.add(one));
    }
    world.add_rows(place, first..place.count() + 1);
    Ok(roots)
}

pub(super) fn add_to(
    lua: &Lua,
    host: &Table,
    place: &Rc<RefCell<Place>>,
    world: &Rc<RefCell<World>>,
) -> mlua::Result<()> {
    let database = rbx_reflection_database::get().map_err(mlua::Error::external)?;
    host.set(
        "bases",
        lua.create_function(move |_, class: String| {
            let mut names = bases(database, &class)
                .map(|class| class.name)
                .collect::<Vec<_>>();
            if names.last() != Some(&"Object") {
                names.push("Object");
            }
            Ok(names)
        })?,
    )?;
    host.set(
        "member",
        lua.create_function(move |_, (class, name): (String, String)| {
            Ok(match member(database, &class, &name) {
                Some((kind, name, held, enum_name, access, twin)) => {
                    (Some(kind), name, held, enum_name, access, twin)
                }
                None => (None, None, None, None, None, None),
            })
        })?,
    )?;
    host.set(
        "creatable",
        lua.create_function(move |_, name: String| {
            let class = database.classes.get(name.as_str());
            Ok(class.is_some_and(|class| {
                !class.tags.contains(&ClassTag::NotCreatable)
                    && !class.tags.contains(&ClassTag::Service)
            }))
        })?,
    )?;
    host.set(
        "name",
        lua.create_function(|_, class: String| {
            let mut names = NAMES.split("; ").filter_map(|one| one.split_once(' '));
            let own = names.find(|(named, _)| *named == class);
            Ok(own.map_or(class.clone(), |(_, name)| name.to_string()))
        })?,
    )?;
    host.set(
        "refs",
        lua.create_function(move |_, class: String| {
            let held = bases(database, &class).flat_map(|class| class.properties.values());
            let held = held.filter(|property| {
                matches!(property.data_type, DataType::Value(VariantType::Ref))
                    && matches!(property.kind, PropertyKind::Canonical { .. })
                    && property.name != "Parent"
            });
            Ok(held.map(|property| property.name).collect::<Vec<_>>())
        })?,
    )?;
    on_place(
        lua,
        host,
        place,
        "raw",
        |lua, place, (row, name): (usize, String)| {
            let held = place.at(row)?.properties.get(&Ustr::from(&name));
            let bytes = match held {
                Some(Variant::BinaryString(bytes)) => bytes.as_ref(),
                Some(Variant::SharedString(bytes)) => bytes.data(),
                _ => return Ok(None),
            };
            lua.create_string(bytes).map(Some)
        },
    )?;
    on_place(lua, host, place, "joints", move |_, place, (): ()| {
        let is_joint = |row: &usize| {
            place.at(*row).is_ok_and(|instance| {
                bases(database, &instance.class)
                    .any(|class| ["WeldConstraint", "JointInstance"].contains(&class.name))
            })
        };
        Ok((1..=place.count()).filter(is_joint).collect::<Vec<_>>())
    })?;
    on_place(lua, host, place, "has_terrain", |_, place, (): ()| {
        let terrain = (1..=place.count()).filter_map(|row| place.at(row).ok());
        let mut terrain = terrain.filter(|instance| instance.class == "Terrain");
        // An empty one still has a header.
        Ok(terrain.any(|terrain| {
            matches!(terrain.properties.get(&Ustr::from("SmoothGrid")),
                Some(Variant::BinaryString(voxels)) if AsRef::<[u8]>::as_ref(voxels).len() > 8)
        }))
    })?;
    let (place, world) = (place.clone(), world.clone());
    host.set(
        "model",
        lua.create_function(move |_, file: String| {
            let model = add_model(&mut place.borrow_mut(), &mut world.borrow_mut(), &file);
            Ok(answered(model))
        })?,
    )?;
    add_plain(lua, host)
}

/// A result as the tests take it: the answer, or nil and what went wrong.
fn answered<Made>(result: anyhow::Result<Made>) -> (Option<Made>, Option<String>) {
    match result {
        Ok(made) => (Some(made), None),
        Err(error) => (None, Some(format!("{error:#}"))),
    }
}

fn add_plain(lua: &Lua, host: &Table) -> mlua::Result<()> {
    host.set("bricks", lua.create_function(|_, ()| Ok(bricks()))?)?;
    host.set(
        "encode",
        lua.create_function(|_, value: Value| {
            let mut text = String::new();
            let written = write_json(&mut text, &value, &mut Vec::new());
            Ok(answered(written.map(|()| text)))
        })?,
    )?;
    host.set(
        "decode",
        lua.create_function(|lua, text: String| {
            let value = serde_json::from_str(&text).ok();
            let problem = value.is_none().then_some("Can't parse JSON");
            let value = value.map(|value| read_json(lua, value)).transpose()?;
            Ok((value, problem))
        })?,
    )?;
    host.set(
        "hash",
        lua.create_function(|lua, (name, bytes): (String, mlua::String)| {
            let hash = hash(&name, &bytes.as_bytes());
            hash.map(|hash| lua.create_string(hash)).transpose()
        })?,
    )?;
    host.set(
        "base64",
        lua.create_function(|_, bytes: mlua::String| Ok(STANDARD.encode(bytes.as_bytes())))?,
    )?;
    host.set(
        "unbase64",
        lua.create_function(|lua, text: mlua::String| {
            // Studio does not mind the bits the last character has left over.
            let config = GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true);
            let engine = GeneralPurpose::new(&base64_fast::alphabet::STANDARD, config);
            let bytes = engine.decode(text.as_bytes()).ok();
            bytes.map(|bytes| lua.create_string(bytes)).transpose()
        })?,
    )?;
    host.set(
        "compress",
        lua.create_function(|lua, (bytes, level): (mlua::String, i32)| {
            lua.create_string(zstd::encode_all(&*bytes.as_bytes(), level)?)
        })?,
    )?;
    host.set(
        "decompress",
        lua.create_function(|lua, bytes: mlua::String| {
            let bytes = zstd::decode_all(&*bytes.as_bytes()).ok();
            bytes.map(|bytes| lua.create_string(bytes)).transpose()
        })?,
    )?;
    host.set(
        "seeded",
        lua.create_function(|lua, seed: f64| {
            let numbers = lua.create_buffer([0; 8 + 4 * 64])?;
            let state = next(next(0).wrapping_add(seed as i64 as u64));
            numbers.write_bytes(0, &state.to_le_bytes());
            draw(&numbers);
            Ok(numbers)
        })?,
    )?;
    host.set(
        "wide",
        lua.create_function(|_, (low, high, range): (u32, u32, f64)| {
            let number = u128::from(low) | u128::from(high) << 32;
            Ok(((number * range as u128) >> 64) as f64)
        })?,
    )?;
    host.set(
        "draw",
        lua.create_function(|_, numbers: mlua::Buffer| {
            draw(&numbers);
            Ok(())
        })?,
    )?;
    Ok(())
}
