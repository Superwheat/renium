//! `rbx test --offline`: the project's test scripts, run by rbx itself.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use mlua::{Lua, MultiValue, Table, Value};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{InstanceBuilder, Ustr, WeakDom};
use rbx_reflection::ReflectionDatabase;
use regex::Regex;
use serde_json::json;

use super::config::LoadedProject;
use super::sourcemap::{SourcemapNode, build_project_sourcemap_with_loaded};
use super::{config, unit_data, unit_engine, unit_kinds, unit_world};
use crate::app::output::{ReportedFailure, print_json_output, prints_text};
use crate::cli::syntax::is_luau_source;
use crate::rbx::encode::{rbx_property_descriptor, rbx_serialized_property_name_for_logical};
use crate::roblox::classes::newer_list;
use crate::studio::automation::trial::{self, Changed};
use crate::studio::automation::{nil_at, save_long_text, shown_luau_text};
use crate::system::files::{canonical_path, path_key};

/// How long the tests may work, whatever else the computer does meanwhile.
const LONGEST_RUN: Duration = Duration::from_secs(if cfg!(test) { 6 } else { 120 });
/// The lines of a failed run of all tests that are shown, the last ones.
const PRINTED: usize = 20;
/// The characters shown of what scripts asked for by name print and return.
const TOLD: usize = 12_000;

/// The project as a place, whose instances the tests know by their row and
/// one.
pub(super) struct Place {
    pub(super) dom: WeakDom,
    refs: Vec<Ref>,
    rows: HashMap<Ref, usize>,
    /// The files of the scripts, as an answer names them.
    files: HashMap<Ref, String>,
    scripts: HashMap<String, usize>,
    pub(super) root: PathBuf,
}

impl Place {
    fn read(root: &Path) -> Result<Self> {
        let loaded = config::load_project(Some(root), None)?;
        let dom = super::place_file::project_dom(root, None, None, None)?;
        let refs = (dom.descendants().map(rbx_dom_weak::Instance::referent)).collect::<Vec<_>>();
        let rows = (refs.iter().enumerate()).map(|(row, referent)| (*referent, row + 1));
        let mut place = Self {
            rows: rows.collect(),
            refs,
            files: HashMap::new(),
            scripts: HashMap::new(),
            root: root.to_path_buf(),
            dom,
        };
        let map = build_project_sourcemap_with_loaded(root, Some(&loaded))?;
        place.name_files(&map, place.dom.root_ref());
        Ok(place)
    }

    fn name_files(&mut self, node: &SourcemapNode, referent: Ref) {
        let file = node.file_paths.iter();
        if let Some(file) = file.clone().find(|file| is_luau_source(Path::new(file))) {
            let key = path_key(&self.root.join(file));
            self.scripts.insert(key, self.rows[&referent]);
            self.files.insert(referent, file.clone());
        }
        let mut left = Vec::from(
            self.dom
                .get_by_ref(referent)
                .map_or(&[][..], |i| i.children()),
        );
        for child in &node.children {
            let same = |referent: &Ref| {
                (self.dom.get_by_ref(*referent)).is_some_and(|instance| {
                    instance.name == child.name && instance.class == child.class_name.as_str()
                })
            };
            if let Some(at) = left.iter().position(same) {
                let referent = left.remove(at);
                self.name_files(child, referent);
            }
        }
    }

    pub(super) fn count(&self) -> usize {
        self.refs.len()
    }

    /// Gives an instance of the tree the next row.
    pub(super) fn add(&mut self, referent: Ref) {
        self.refs.push(referent);
        self.rows.insert(referent, self.refs.len());
    }

    pub(super) fn at(&self, row: usize) -> mlua::Result<&rbx_dom_weak::Instance> {
        let instance = row.checked_sub(1).and_then(|row| self.refs.get(row));
        let instance = instance.and_then(|referent| self.dom.get_by_ref(*referent));
        instance.ok_or_else(|| mlua::Error::runtime("this instance is gone"))
    }

    pub(super) fn row(&self, referent: Ref) -> Option<usize> {
        self.rows.get(&referent).copied()
    }

    fn service(&mut self, name: &str, database: &ReflectionDatabase<'_>) -> Option<usize> {
        let services = self.dom.root().children().iter();
        let found = services
            .filter_map(|referent| self.dom.get_by_ref(*referent))
            .find(|service| service.class == name);
        if let Some(found) = found {
            return self.row(found.referent());
        }
        let class = database.classes.get(name)?;
        if !class.tags.contains(&rbx_reflection::ClassTag::Service) {
            return None;
        }
        let root = self.dom.root_ref();
        let made = self.dom.insert(root, InstanceBuilder::new(name));
        self.add(made);
        self.row(made)
    }

    /// Has the scripts `changed` in place of the project's.
    fn take(&mut self, changed: &[Changed]) -> Result<()> {
        let mut left = HashMap::new();
        for script in changed.iter().filter(|script| script.now.is_none()) {
            let key = path_key(&self.root.join(&script.file));
            let row = self.scripts.remove(&key);
            let referents = self.of_file(&script.file);
            for referent in &referents {
                self.files.remove(referent);
            }
            left.insert(trial::without_form(&script.file), (row, referents));
        }
        let mut coming = (changed.iter())
            .filter_map(|script| Some((script, script.now.as_ref()?)))
            .collect::<Vec<_>>();
        // What a script stands in is there before it.
        coming.sort_by_key(|(script, _)| script.places.first().map(|(path, _)| path.len()));
        for (script, text) in coming {
            let mut referents = self.of_file(&script.file);
            if script.before.is_none() {
                referents = match left.remove(&trial::without_form(&script.file)) {
                    Some((_, referents)) => referents,
                    None => (script.places.iter())
                        .map(|(path, class)| self.arrive(path, class, is_init(&script.file)))
                        .collect::<Result<_>>()?,
                };
            }
            for referent in &referents {
                let instance = self.dom.get_by_ref_mut(*referent);
                let instance = instance.context("a script of the project is gone")?;
                (instance.properties).insert(Ustr::from("Source"), Variant::String(text.clone()));
                self.files.insert(*referent, script.file.clone());
            }
            if let Some(row) = referents.first().and_then(|first| self.row(*first)) {
                let key = path_key(&self.root.join(&script.file));
                self.scripts.insert(key, row);
            }
        }
        for referent in left.into_values().flat_map(|(_, referents)| referents) {
            let Some(instance) = self.dom.get_by_ref_mut(referent) else {
                continue;
            };
            if instance.children().is_empty() {
                self.dom.destroy(referent);
            } else {
                instance.class = Ustr::from("Folder");
                instance.properties.remove(&Ustr::from("Source"));
            }
        }
        Ok(())
    }

    fn of_file(&self, file: &str) -> Vec<Ref> {
        let files = self.files.iter().filter(|(_, known)| *known == file);
        files.map(|(referent, _)| *referent).collect()
    }

    /// A new script at `path`, in the folders it needs. One that `holds` what
    /// lies in its folder takes the place of that.
    fn arrive(&mut self, path: &[String], class: &str, holds: bool) -> Result<Ref> {
        let [service, folders @ .., name] = path else {
            bail!("a new script has no place");
        };
        let database = rbx_reflection_database::get()?;
        let row = self.service(service, database);
        let mut under = self.refs[row.with_context(|| format!("There is no {service}"))? - 1];
        for folder in folders {
            under = match self.child(under, |child| child.name == *folder) {
                Some(child) => child,
                None => self.make("Folder", folder, under),
            };
        }
        let folder = self.child(under, |child| {
            child.name == *name && child.class == "Folder"
        });
        Ok(match folder.filter(|_| holds) {
            Some(folder) => {
                let instance = self.dom.get_by_ref_mut(folder);
                instance.context("a folder of the project is gone")?.class = Ustr::from(class);
                folder
            }
            None => self.make(class, name, under),
        })
    }

    fn child(&self, of: Ref, is: impl Fn(&rbx_dom_weak::Instance) -> bool) -> Option<Ref> {
        let mut children = self.dom.get_by_ref(of)?.children().iter().copied();
        children.find(|child| self.dom.get_by_ref(*child).is_some_and(&is))
    }

    fn make(&mut self, class: &str, name: &str, under: Ref) -> Ref {
        let made = InstanceBuilder::new(class).with_name(name);
        let made = self.dom.insert(under, made);
        self.add(made);
        made
    }

    /// The script file `target` leads to from beside the file `from`.
    fn beside(&self, from: &str, target: &str) -> Option<usize> {
        let folder = self.root.join(from);
        let named = folder.parent()?.join(target);
        let tried = ["luau", "lua"].iter().flat_map(|extension| {
            let mut file = named.clone().into_os_string();
            file.push(format!(".{extension}"));
            [PathBuf::from(file), named.join(format!("init.{extension}"))]
        });
        // A script that is only tried has no file there.
        let tried = tried.map(|file| canonical_path(&file).unwrap_or_else(|_| straight(&file)));
        (tried.map(|file| path_key(&file))).find_map(|key| self.scripts.get(&key).copied())
    }
}

fn is_init(file: &str) -> bool {
    let name = file.rsplit('/').next().unwrap_or_default();
    name.to_lowercase().starts_with("init.")
}

/// A path without its `.` and `..`.
fn straight(path: &Path) -> PathBuf {
    path.components()
        .fold(PathBuf::new(), |mut made, part| match part {
            Component::CurDir => made,
            Component::ParentDir => {
                made.pop();
                made
            }
            part => {
                made.push(part);
                made
            }
        })
}

type Compiled = std::thread::JoinHandle<mlua::Result<Vec<u8>>>;

/// Compiles a part of Renium's own side of the tests on a thread of its own, as
/// it takes longer than most tests.
fn compiled(name: &str) -> Compiled {
    let name = name.to_string();
    std::thread::spawn(move || {
        let source = match &*name {
            "values" => include_str!("unit_values.luau"),
            "instances" => include_str!("unit_instances.luau"),
            "services" => include_str!("unit_services.luau"),
            "editables" => include_str!("unit_editables.luau"),
            _ => include_str!("unit_tests.luau"),
        };
        unit_engine::compiler().compile(source)
    })
}

fn chunk(
    lua: &Lua,
    name: &str,
    compiled: Compiled,
    is_native: bool,
) -> mlua::Result<mlua::Function> {
    let code = compiled.join().expect("the compiler ends")?;
    let name = format!("{}{name}", unit_engine::OWN);
    unit_engine::load_code(lua, &name, &code, &lua.globals(), is_native)
}

fn number(value: impl Into<f64>) -> Value {
    Value::Number(value.into())
}

/// What the files have for a property of an instance, or its class for new ones.
pub(super) fn saved_value<'held>(
    database: &'held ReflectionDatabase<'held>,
    class: &str,
    instance: Option<&'held rbx_dom_weak::Instance>,
    name: &str,
) -> Option<&'held Variant> {
    let saved = rbx_serialized_property_name_for_logical(database, class, name);
    let mut names = [Some(name), saved].into_iter().flatten();
    let held = instance.and_then(|instance| {
        let mut names = names.clone();
        names.find_map(|name| instance.properties.get(&Ustr::from(name)))
    });
    held.or_else(|| {
        let class = database.classes.get(class)?;
        names.find_map(|name| database.find_default_property(class, name))
    })
}

/// A saved value as the kind the tests make it of and what they make it from,
/// or the name of a kind they have none for.
fn told(
    lua: &Lua,
    place: &Place,
    value: &Variant,
    enum_name: Option<&str>,
) -> mlua::Result<std::result::Result<Vec<Value>, String>> {
    let text = |text: &str| lua.create_string(text).map(Value::String);
    let mut parts = Vec::new();
    let kind = match value {
        Variant::Bool(value) => {
            parts.push(Value::Boolean(*value));
            "value"
        }
        Variant::String(value) => {
            parts.push(text(value)?);
            "value"
        }
        Variant::ContentId(value) => {
            parts.push(text(value.as_str())?);
            "value"
        }
        Variant::Int32(value) => {
            parts.push(number(*value));
            "value"
        }
        Variant::Int64(value) => {
            parts.push(Value::Number(*value as f64));
            "value"
        }
        Variant::Float32(value) => {
            parts.push(number(*value));
            "value"
        }
        Variant::Float64(value) => {
            parts.push(number(*value));
            "value"
        }
        Variant::Vector3(value) => {
            parts.push(Value::Vector(mlua::Vector::new(value.x, value.y, value.z)));
            "value"
        }
        Variant::Vector2(value) => {
            parts.extend([value.x, value.y].map(number));
            "Vector2"
        }
        Variant::Color3(value) => {
            parts.extend([value.r, value.g, value.b].map(number));
            "Color3"
        }
        Variant::Color3uint8(value) => {
            let share = |part: u8| number(f64::from(part) / 255.0);
            parts.extend([value.r, value.g, value.b].map(share));
            "Color3"
        }
        Variant::UDim(value) => {
            parts.extend([number(value.scale), number(value.offset)]);
            "UDim"
        }
        Variant::UDim2(value) => {
            for side in [value.x, value.y] {
                parts.extend([number(side.scale), number(side.offset)]);
            }
            "UDim2"
        }
        Variant::CFrame(value) => {
            let (at, turn) = (value.position, value.orientation);
            parts.extend([at.x, at.y, at.z].map(number));
            for row in [turn.x, turn.y, turn.z] {
                parts.extend([row.x, row.y, row.z].map(number));
            }
            "CFrame"
        }
        Variant::Ref(target) => {
            parts.extend(place.row(*target).map(|row| Value::Integer(row as i64)));
            "Instance"
        }
        Variant::Enum(_) | Variant::EnumItem(_) => {
            let (name, number) = match value {
                Variant::EnumItem(item) => (Some(item.ty.as_str()), item.value),
                Variant::Enum(item) => (enum_name, item.to_u32()),
                _ => (None, 0),
            };
            let Some((name, item)) = name.and_then(|name| {
                let items = &rbx_reflection_database::get().ok()?.enums.get(name)?.items;
                let item = items.iter().find(|(_, value)| **value == number)?;
                Some((name, item.0.to_string()))
            }) else {
                return Ok(Err("Enum".into()));
            };
            parts.extend([text(name)?, text(&item)?]);
            "EnumItem"
        }
        other => match told_more(lua, place, other, &mut parts)? {
            Some(kind) => kind,
            None => return Ok(Err(format!("{:?}", other.ty()))),
        },
    };
    parts.insert(0, text(kind)?);
    Ok(Ok(parts))
}

/// The kinds of value that fewer properties have.
fn told_more(
    lua: &Lua,
    place: &Place,
    value: &Variant,
    parts: &mut Vec<Value>,
) -> mlua::Result<Option<&'static str>> {
    use rbx_dom_weak::types::{ContentType, PhysicalProperties};
    let vector = |v: rbx_dom_weak::types::Vector3| Value::Vector(mlua::Vector::new(v.x, v.y, v.z));
    Ok(Some(match value {
        Variant::OptionalCFrame(None)
        | Variant::PhysicalProperties(PhysicalProperties::Default) => "value",
        Variant::OptionalCFrame(Some(frame)) => {
            let Ok(frame) = told(lua, place, &Variant::CFrame(*frame), None)? else {
                return Ok(None);
            };
            parts.extend(frame.into_iter().skip(1));
            "CFrame"
        }
        Variant::PhysicalProperties(PhysicalProperties::Custom(held)) => {
            let first = [held.density(), held.friction(), held.elasticity()];
            parts.extend(first.map(number));
            parts.extend([held.friction_weight(), held.elasticity_weight()].map(number));
            parts.push(number(held.acoustic_absorption()));
            "PhysicalProperties"
        }
        Variant::BrickColor(color) => {
            parts.push(number(*color as u16));
            "BrickColor"
        }
        Variant::NumberRange(range) => {
            parts.extend([range.min, range.max].map(number));
            "NumberRange"
        }
        Variant::NumberSequence(held) => {
            for point in &held.keypoints {
                parts.extend([point.time, point.value, point.envelope].map(number));
            }
            "NumberSequence"
        }
        Variant::ColorSequence(held) => {
            for point in &held.keypoints {
                let color = point.color;
                parts.extend([point.time, color.r, color.g, color.b].map(number));
            }
            "ColorSequence"
        }
        Variant::Rect(held) => {
            parts.extend([held.min.x, held.min.y, held.max.x, held.max.y].map(number));
            "Rect"
        }
        Variant::Ray(held) => {
            parts.extend([held.origin, held.direction].map(vector));
            "Ray"
        }
        Variant::Font(font) => {
            parts.push(Value::String(lua.create_string(&font.family)?));
            parts.extend([number(font.weight.as_u16()), number(font.style.as_u8())]);
            "Font"
        }
        Variant::Content(content) => {
            match content.value() {
                ContentType::Uri(uri) => parts.push(Value::String(lua.create_string(uri)?)),
                ContentType::Object(target) => {
                    let row = place.row(*target).map_or(0, |row| row as i64);
                    parts.extend([Value::Nil, Value::Integer(row)]);
                }
                _ => {}
            }
            "Content"
        }
        Variant::Faces(held) => {
            parts.push(number(held.bits()));
            "Faces"
        }
        Variant::Axes(held) => {
            parts.push(number(held.bits()));
            "Axes"
        }
        _ => return Ok(None),
    }))
}

/// Gives the tests a function that reads the place.
pub(super) fn on_place<Given: mlua::FromLuaMulti, Made: mlua::IntoLuaMulti>(
    lua: &Lua,
    host: &Table,
    place: &Rc<RefCell<Place>>,
    name: &str,
    run: impl Fn(&Lua, &Place, Given) -> mlua::Result<Made> + 'static,
) -> mlua::Result<()> {
    let place = place.clone();
    let run = lua.create_function(move |lua, given| run(lua, &place.borrow(), given))?;
    host.set(name, run)
}

fn host(lua: &Lua, place: &Rc<RefCell<Place>>, warms: bool) -> mlua::Result<Table> {
    let database = rbx_reflection_database::get().map_err(mlua::Error::external)?;
    let host = lua.create_table()?;
    unit_kinds::add_to(lua, &host)?;
    host.set(
        "enum",
        lua.create_function(move |lua, name: String| {
            let known = |database: &'static ReflectionDatabase| database.enums.get(name.as_str());
            let Some(known) = known(database).or_else(|| known(newer_list()?)) else {
                return Ok(None);
            };
            let items = known
                .items
                .iter()
                .map(|(name, value)| (name.to_string(), *value));
            lua.create_table_from(items).map(Some)
        })?,
    )?;
    host.set(
        "compile",
        lua.create_function(
            move |lua, (name, source, env): (String, mlua::LuaString, Table)| {
                let source = source.as_bytes();
                let is_hot = !warms && unit_engine::is_native(&source);
                unit_engine::load(lua, &name, &source, &env, is_hot)
            },
        )?,
    )?;
    let services = place.clone();
    host.set(
        "service",
        lua.create_function(move |_, name: String| {
            Ok(services.borrow_mut().service(&name, database))
        })?,
    )?;
    on_place(lua, &host, place, "children", |_, place, row: usize| {
        let children = place.at(row)?.children().iter();
        Ok(children
            .filter_map(|child| place.row(*child))
            .collect::<Vec<_>>())
    })?;
    on_place(
        lua,
        &host,
        place,
        "child",
        |_, place, (row, name): (usize, String)| {
            let mut children = place.at(row)?.children().iter();
            Ok(children
                .find(|child| {
                    place
                        .dom
                        .get_by_ref(**child)
                        .is_some_and(|child| child.name == name)
                })
                .and_then(|child| place.row(*child)))
        },
    )?;
    on_place(lua, &host, place, "describe", |_, place, row: usize| {
        let instance = place.at(row)?;
        let class = instance.class.to_string();
        Ok((instance.name.clone(), class, place.row(instance.parent())))
    })?;
    on_place(lua, &host, place, "tags", |_, place, row: usize| {
        let tags = place.at(row)?.properties.get(&Ustr::from("Tags"));
        Ok(match tags {
            Some(Variant::Tags(tags)) => tags.iter().map(str::to_string).collect::<Vec<_>>(),
            _ => Vec::new(),
        })
    })?;
    on_place(lua, &host, place, "tagged", |_, place, tag: String| {
        let has = |row: &usize| {
            let tags = place
                .at(*row)
                .ok()
                .and_then(|one| one.properties.get(&Ustr::from("Tags")));
            matches!(tags, Some(Variant::Tags(tags)) if tags.iter().any(|one| one == tag))
        };
        Ok((1..=place.refs.len()).filter(has).collect::<Vec<_>>())
    })?;
    on_place(lua, &host, place, "attributes", |lua, place, row: usize| {
        let attributes = lua.create_table()?;
        let held = place.at(row)?.properties.get(&Ustr::from("Attributes"));
        if let Some(Variant::Attributes(held)) = held {
            for (name, value) in held.iter() {
                if let Ok(parts) = told(lua, place, value, None)? {
                    attributes.set(name.as_str(), parts)?;
                }
            }
        }
        Ok(attributes)
    })?;
    on_place(
        lua,
        &host,
        place,
        "property",
        |lua, place, (row, class, name): (Option<usize>, String, String)| {
            let instance = row.map(|row| place.at(row)).transpose()?;
            let descriptor = rbx_property_descriptor(database, &class, &name);
            let value = saved_value(database, &class, instance, &name);
            let enum_name = descriptor.and_then(|descriptor| match &descriptor.data_type {
                rbx_reflection::DataType::Enum(name) => Some(&**name),
                _ => None,
            });
            let unread = |kind: String| -> mlua::Result<MultiValue> {
                let words = ["unread".to_string(), kind].map(|word| lua.create_string(word));
                let words = words.into_iter().map(|word| word.map(Value::String));
                words.collect()
            };
            match (value, descriptor) {
                (Some(value), _) => match told(lua, place, value, enum_name)? {
                    Ok(parts) => Ok([vec![Value::Boolean(true)], parts]
                        .concat()
                        .into_iter()
                        .collect()),
                    Err(kind) => unread(kind),
                },
                (None, Some(descriptor)) => match &descriptor.data_type {
                    rbx_reflection::DataType::Value(rbx_dom_weak::types::VariantType::Ref) => {
                        Ok(MultiValue::from_iter([Value::Boolean(true)]))
                    }
                    _ => unread("value a running game has".into()),
                },
                (None, None) => Ok(MultiValue::new()),
            }
        },
    )?;
    on_place(lua, &host, place, "script", |lua, place, row: usize| {
        let instance = place.at(row)?;
        let name = place.files.get(&instance.referent());
        let source = match instance.properties.get(&Ustr::from("Source")) {
            Some(Variant::String(source)) => source.as_str(),
            _ => "",
        };
        let name = name.cloned().unwrap_or_else(|| instance.name.clone());
        Ok((name, lua.create_string(source)?))
    })?;
    on_place(
        lua,
        &host,
        place,
        "beside",
        |_, place, (from, target): (String, String)| Ok(place.beside(&from, &target)),
    )?;
    host.set(
        "part",
        // Without a look at what runs, they are as fast as Roblox's own from here.
        lua.create_function(move |lua, name: String| chunk(lua, &name, compiled(&name), !warms))?,
    )?;
    let world = Rc::default();
    unit_data::add_to(lua, &host, place, &world)?;
    unit_world::add_to(lua, &host, &(place.clone(), world))?;
    Ok(host)
}

pub(crate) fn is_test(path: &Path) -> bool {
    let name = path
        .file_stem()
        .map(|name| name.to_string_lossy().to_lowercase());
    is_luau_source(path)
        && name.is_some_and(|name| name.ends_with(".spec") || name.ends_with(".test"))
}

/// The test scripts under a folder, but those of the packages it holds.
fn tests_under(folder: &Path) -> Vec<PathBuf> {
    let left_out = [
        "node_modules",
        "Packages",
        "DevPackages",
        "ServerPackages",
        "build",
    ];
    let entries = walkdir::WalkDir::new(folder)
        .sort_by_file_name()
        .into_iter();
    entries
        .filter_entry(|entry| {
            let name = entry.file_name().to_string_lossy();
            entry.depth() == 0 || !name.starts_with('.') && !left_out.contains(&&*name)
        })
        .filter_map(Result::ok)
        .map(walkdir::DirEntry::into_path)
        .filter(|path| is_test(path))
        .collect()
}

/// The last `most` lines of what the scripts printed that fit an answer.
fn last_lines(printed: &[String], most: usize) -> &[String] {
    let mut room = TOLD;
    let fits = |line: &&String| {
        let left = room.checked_sub(line.len() + 1);
        room = left.unwrap_or_default();
        left.is_some()
    };
    let shown = printed.iter().rev().take(most).take_while(fits).count();
    &printed[printed.len() - shown..]
}

/// What scripts without tests returned: as it is for one, by file for several.
fn returned(report: &Table, cache: &Path) -> mlua::Result<Option<serde_json::Value>> {
    let mut texts = Vec::new();
    for one in report.get::<Vec<Table>>("returned")? {
        let text = one.get::<String>("text")?;
        let text = shown_luau_text(&text, &[], |text| save_long_text(cache, text));
        texts.push((one.get::<String>("file")?, text));
    }
    Ok(match texts.len() {
        0 => None,
        1 => texts.pop().map(|(_, text)| json!(text)),
        _ => Some(json!(texts.into_iter().collect::<BTreeMap<_, _>>())),
    })
}

/// Prints what the scripts printed and returned as `rbx l` does, so the result
/// is left with how they ended.
fn print_lines(result: &mut serde_json::Value) {
    let result = result.as_object_mut().expect("the result is an object");
    let printed = result.remove("printed");
    let printed = printed.as_ref().and_then(serde_json::Value::as_array);
    for line in printed.into_iter().flatten() {
        println!("{}", line.as_str().unwrap_or_default());
    }
    match result.remove("returned") {
        Some(serde_json::Value::String(text)) => println!("{text}"),
        Some(serde_json::Value::Object(files)) => {
            for (file, text) in &files {
                println!("{file}: {}", text.as_str().unwrap_or_default());
            }
        }
        _ => {}
    }
}

/// A failure with the expression that was nil where it happened.
fn with_the_nil(error: &str, source: impl Fn(&str) -> Option<String>) -> String {
    static PLACE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([^\n]+?):(\d+): attempt to [^\n;]*").expect("valid pattern of an error")
    });
    let nil = PLACE.captures(error).and_then(|place| {
        let end = place.get(0)?.end();
        Some((
            end,
            nil_at(&source(&place[1])?, &error[..end], place[2].parse().ok()?)?,
        ))
    });
    let Some((end, nil)) = nil else {
        return error.to_string();
    };
    let side = if nil.contains("LocalPlayer` is nil") {
        " in a test of the server; one named NAME.client.luau is a player's"
    } else {
        ""
    };
    format!("{}; {nil}{side}{}", &error[..end], &error[end..])
}

/// Whether a script compares ways to write something. Those run as in Roblox:
/// as machine code only where the script asks for it.
fn is_measuring(source: &[u8]) -> bool {
    source.windows(5).any(|part| part == b"took(")
}

/// What a run is asked for: the files to run, and the scripts it has in place
/// of the project's.
struct Asked {
    root: PathBuf,
    files: Vec<PathBuf>,
    reads_stdin: bool,
    changed: Vec<Changed>,
    said: String,
    /// The folders tried, whose files are those of the project they stand for.
    folders: Vec<PathBuf>,
    source: PathBuf,
}

impl Asked {
    fn of(asked: &[PathBuf], with: &[String], loaded: &LoadedProject) -> Result<Self> {
        let root = canonical_path(&loaded.root)?;
        let here = std::env::current_dir()?;
        let (changed, said) = match with.is_empty() {
            true => Default::default(),
            false => trial::changed_by(with, loaded, &here)?,
        };
        let folders = with.iter().map(|with| here.join(with));
        let folders = folders.filter(|with| with.is_dir());
        let mut run = Self {
            folders: (folders.map(|folder| canonical_path(&folder))).collect::<Result<_, _>>()?,
            source: root.join(&loaded.project.source_root),
            root,
            files: Vec::new(),
            reads_stdin: false,
            changed,
            said,
        };
        let mut files = Vec::new();
        for path in asked {
            if path == Path::new("-") {
                run.reads_stdin = true;
                continue;
            }
            let full = [std::path::absolute(path)?, run.root.join(path)];
            let found = full.iter().find(|path| path.exists() || run.brings(path));
            let found = found.with_context(|| format!("There is no {}", path.display()))?;
            ensure!(
                !run.takes_out(found),
                "{} is not there with these --with",
                path.display()
            );
            match found.is_dir() {
                true => files.extend(run.tests_under(found)),
                false => files.push(run.meant(found)),
            }
        }
        if asked.is_empty() {
            files = run.tests_under(&run.root);
        }
        ensure!(
            !files.is_empty() || run.reads_stdin,
            "No tests here: write NAME.spec.luau beside the module it tests, with describe, it and expect, or name any script, in `src` or not (`rbx test --offline tests/Shop.luau`)"
        );
        let mut seen = HashSet::new();
        files.retain(|file| seen.insert(path_key(file)));
        run.files = files;
        Ok(run)
    }

    fn changes(&self, file: &Path, is: impl Fn(&Changed) -> bool) -> bool {
        let mut changed = self.changed.iter().filter(|script| is(script));
        changed.any(|script| self.root.join(&script.file) == file)
    }

    fn brings(&self, file: &Path) -> bool {
        self.changes(file, |script| script.now.is_some())
    }

    fn takes_out(&self, file: &Path) -> bool {
        self.changes(file, |script| script.now.is_none())
    }

    /// The project's file that `file` is tried in place of, or `file`.
    fn meant(&self, file: &Path) -> PathBuf {
        let file = canonical_path(file).unwrap_or_else(|_| file.to_path_buf());
        let from = |script: &&Changed| {
            let from = script.from.as_deref().map(canonical_path);
            from.is_some_and(|from| from.is_ok_and(|from| from == file))
        };
        if let Some(script) = self.changed.iter().find(from) {
            return self.root.join(&script.file);
        }
        let mut below = self
            .folders
            .iter()
            .filter_map(|it| file.strip_prefix(it).ok());
        let stands = below.find_map(|below| {
            let both = [self.root.join(below), self.source.join(below)];
            both.into_iter().find(|file| file.is_file())
        });
        stands.unwrap_or(file)
    }

    /// The tests in a folder, as they are with the scripts tried.
    fn tests_under(&self, folder: &Path) -> Vec<PathBuf> {
        let folder = canonical_path(folder).unwrap_or_else(|_| folder.to_path_buf());
        let tried = |file: &Path| {
            (self.folders.iter()).any(|it| !folder.starts_with(it) && file.starts_with(it))
        };
        let standing = tests_under(&folder).into_iter().filter(|file| !tried(file));
        let mut files = standing
            .map(|file| self.meant(&file))
            .filter(|file| !self.takes_out(file))
            .collect::<Vec<_>>();
        let new = self.changed.iter().filter(|script| script.now.is_some());
        let new = new.map(|script| self.root.join(&script.file));
        files.extend(new.filter(|file| file.starts_with(&folder) && is_test(file)));
        files
    }
}

/// Whether `run` has what it is asked for.
pub(crate) fn check(asked: &[PathBuf], with: &[String], loaded: &LoadedProject) -> Result<()> {
    Asked::of(asked, with, loaded).map(drop)
}

pub(crate) fn run(asked: &[PathBuf], with: &[String], project: Option<&Path>) -> Result<()> {
    let own = ["tests", "instances", "services"].map(compiled);
    let (loaded, _taken) = config::load_project_or_files(project)?;
    let folder = loaded.root.clone();
    let wanted = Asked::of(asked, with, &loaded)?;
    let (root, files) = (&wanted.root, &wanted.files);
    let given = wanted
        .reads_stdin
        .then(crate::app::context::read_stdin_to_string);
    let given = given.transpose()?;
    let mut place = Place::read(root)?;
    place.take(&wanted.changed)?;
    let lua = Lua::new();
    // The engine decides what becomes machine code.
    lua.enable_jit(false);
    let mut measures = given
        .as_ref()
        .is_some_and(|text| is_measuring(text.as_bytes()));
    let mut tests = Vec::new();
    for file in files {
        let test = lua.create_table()?;
        let name = file.strip_prefix(root).unwrap_or(file);
        test.set("name", name.to_string_lossy().replace('\\', "/"))?;
        if let Some(row) = place.scripts.get(&path_key(file)) {
            test.set("id", *row)?;
            let source = place.at(*row)?.properties.get(&Ustr::from("Source"));
            measures |= matches!(source, Some(Variant::String(it)) if is_measuring(it.as_bytes()));
        } else {
            let source = std::fs::read(file)?;
            measures |= is_measuring(&source);
            test.set("source", lua.create_string(source)?)?;
        }
        tests.push(test);
    }
    if let Some(source) = &given {
        let test = lua.create_table()?;
        test.set("name", "stdin")?;
        test.set("source", source.as_str())?;
        tests.push(test);
    }
    let scripts = tests.len();
    let watch = unit_engine::Watch::over(&lua, LONGEST_RUN, !measures)?;
    let [tests_code, instances, services] = own;
    let host = host(&lua, &Rc::new(RefCell::new(place)), !measures)?;
    host.set("instances", chunk(&lua, "instances", instances, false)?)?;
    host.set("services", chunk(&lua, "services", services, false)?)?;
    host.set("globals", lua.globals())?;
    let code = chunk(&lua, "test", tests_code, false)?;
    let ended = code.call::<()>((&host, tests));
    drop(watch);
    let report = match (host.get::<Option<Table>>("report")?, ended) {
        (Some(report), Ok(())) => report,
        (Some(report), Err(error)) => {
            let failure = lua.create_table()?;
            failure.set("test", report.get::<String>("at")?)?;
            let why = unit_engine::ended().unwrap_or_else(|| error.to_string());
            failure.set("error", format!("{why}; no test after it ran"))?;
            report.get::<Table>("failures")?.push(failure)?;
            report
        }
        (None, ended) => return Err(ended.expect_err("a run that ends has a report").into()),
    };
    let source = |file: &str| {
        let mut changed = wanted.changed.iter();
        match changed.find(|script| script.file == file) {
            Some(script) => script.now.clone(),
            None if file == "stdin" => given.clone(),
            None => std::fs::read_to_string(root.join(file)).ok(),
        }
    };
    let failures = (report.get::<Vec<Table>>("failures")?.iter())
        .map(|failure| {
            let error = failure.get::<String>("error")?;
            let error = with_the_nil(&error, source);
            Ok([failure.get::<String>("test")?, error])
        })
        .collect::<mlua::Result<Vec<_>>>()?;
    let mut by_error = BTreeMap::<&str, Vec<&str>>::new();
    for [test, error] in &failures {
        by_error.entry(error).or_default().push(test);
    }
    let skipped = report.get::<usize>("skipped")?;
    let mut result = json!({
        "ok": failures.is_empty(),
        "passed": report.get::<usize>("passed")?,
        "files": scripts,
    });
    if !wanted.said.is_empty() {
        result["trial"] = json!(wanted.said);
    }
    if skipped > 0 {
        result["skipped"] = json!(skipped);
    }
    if !failures.is_empty() {
        let told = by_error.into_iter().map(|(error, tests)| match &tests[..] {
            [test] => format!("{test}: {error}"),
            [test, others @ ..] => format!("{test} and {} more: {error}", others.len()),
            [] => error.to_string(),
        });
        result["failed"] = json!(failures.len());
        result["failures"] = json!(told.collect::<Vec<_>>());
    }
    let cache = folder.join(".renium/cache");
    // A run of all tests that passes says no more than that.
    if !asked.is_empty() || !failures.is_empty() {
        let printed = report.get::<Vec<String>>("printed")?;
        let most = if asked.is_empty() {
            PRINTED
        } else {
            usize::MAX
        };
        let shown = last_lines(&printed, most);
        if !shown.is_empty() {
            result["printed"] = json!(shown);
        }
        if !asked.is_empty() && shown.len() < printed.len() {
            result["printedBefore"] = json!(printed.len() - shown.len());
            result["allPrintedIn"] = json!(save_long_text(&cache, &printed.join("\n")));
        }
    }
    let notes = report.get::<Vec<String>>("notes")?;
    if !notes.is_empty() {
        result["notes"] = json!(notes);
    }
    if !asked.is_empty()
        && let Some(returned) = returned(&report, &cache)?
    {
        result["returned"] = returned;
    }
    if prints_text() {
        print_lines(&mut result);
    }
    print_json_output(&result, false)?;
    match failures.is_empty() {
        true => Ok(()),
        false => Err(ReportedFailure.into()),
    }
}
