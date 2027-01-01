use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use ahash::AHashMap;
use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use rbx_dom_weak::types::{Ref as RbxRef, Variant as RbxVariant};
use rbx_dom_weak::{Instance as RbxInstance, InstanceBuilder, Ustr, WeakDom as RbxWeakDom};
use rbx_reflection::{PropertyDescriptor, ReflectionDatabase};
use serde_json::{Map, Value, json};

use crate::app::output::print_json_output;
use crate::bytecode::edit::{PLACED_BY, container_place, place_name};
use crate::bytecode::search::{
    self, ClassProperty, Counts, Search, Searched, Test, names_asset, part_at,
};
use crate::bytecode::target::{leading_service, path_of_file};
use crate::bytecode::tree_text::{MatchLine, match_lines};
use crate::bytecode::value_text::{Place, field_texts, value_text};
use crate::cli::syntax::is_luau_source;
use crate::cli::{ComparePlaceArgs, ProjectSourceArgs, QueryPlaceArgs};
use crate::editor::sync::is_lua_source_class;
use crate::project::config;
use crate::project::experience::resolve_experience_place;
use crate::project::stores_apart::{Stores, stores_apart};
use crate::rbx::decode::rbx_variant_to_settings_json;
use crate::rbx::encode::rbx_property_descriptor;
use crate::rbx::model::{
    BytecodeModelImportRefs, PlaceImportProperties, RbxDomPaths, RbxPlaceFormat, ServiceFolders,
    build_rbx_place, is_service_class, rbx_dom_instance_path_parts,
};
use crate::roblox::services::DEFAULT_SYNC_SERVICES;
use crate::settings::bytecode::{
    SETTINGS_BINARY_VERSION, SettingsBytecode, SettingsBytecodeInstance,
};
use crate::snapshot::export::is_store_path;
use crate::system::LockRecover;
use crate::system::files::{
    create_unique_directory, ensure_existing_ancestor_inside, service_settings_path,
};
use crate::system::listing::Listing;
use crate::system::text::normalized_source_bytes;

#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct ScriptRecord {
    class_name: String,
    source: Vec<u8>,
}

type ScriptGroups = BTreeMap<Vec<String>, Vec<ScriptRecord>>;

struct Descendants<'a> {
    dom: &'a RbxWeakDom,
    pending: Vec<RbxRef>,
}

impl Iterator for Descendants<'_> {
    type Item = RbxRef;

    fn next(&mut self) -> Option<Self::Item> {
        while let Some(referent) = self.pending.pop() {
            let Some(instance) = self.dom.get_by_ref(referent) else {
                continue;
            };
            self.pending.extend(instance.children().iter().rev());
            return Some(referent);
        }
        None
    }
}

fn missing_place_file_error(path: &Path) -> anyhow::Error {
    const SERVICES: [&str; 10] = [
        "Workspace",
        "ReplicatedStorage",
        "ReplicatedFirst",
        "ServerScriptService",
        "ServerStorage",
        "StarterGui",
        "StarterPack",
        "StarterPlayer",
        "Lighting",
        "SoundService",
    ];
    let display = path.display();
    if let Some(name) = path.to_str()
        && SERVICES
            .iter()
            .any(|service| service.eq_ignore_ascii_case(name))
    {
        return anyhow::anyhow!(
            "Place file does not exist: {display} (for a live Studio search, use `rbx f {name}`; `rbx q` queries a saved .rbxl/.rbxlx file)"
        );
    }
    anyhow::anyhow!("Place file does not exist: {display}")
}

pub(super) fn place_dom(path: &Path) -> Result<RbxWeakDom> {
    file_format(path)?.read(path)
}

/// The format of a place or model file that is there.
fn file_format(path: &Path) -> Result<RbxPlaceFormat> {
    if !path.is_file() {
        return Err(missing_place_file_error(path));
    }
    RbxPlaceFormat::of_file(path)
}

/// `place_dom` as `RbxPlaceFormat::read_sparse` reads it.
pub(super) fn sparse_place_dom(
    path: &Path,
    wanted: &dyn Fn(&str) -> Option<HashSet<String>>,
) -> Result<rbx_binary::SparseDom> {
    file_format(path)?.read_sparse(path, wanted)
}

fn is_model(path: &Path) -> bool {
    path.extension()
        .is_some_and(|kind| kind.eq_ignore_ascii_case("rbxm") || kind.eq_ignore_ascii_case("rbxmx"))
}

/// The names of a path from its service down, each with its number among its
/// namesakes.
fn one_path(path: &str) -> Result<Vec<(String, usize)>> {
    let (names, ordinals) = crate::bytecode::parse_path_segments(path)
        .map(crate::bytecode::split_inline_ordinals)
        .with_context(|| format!("Invalid path {path:?}. Run `rbx cmp --help`"))?;
    Ok(numbered(names, ordinals))
}

pub(crate) fn numbered(names: Vec<String>, ordinals: Vec<usize>) -> Vec<(String, usize)> {
    let ordinals = ordinals.into_iter().chain(std::iter::repeat(1));
    names.into_iter().zip(ordinals).collect()
}

/// The classes of what stands around the one instance a model is compared
/// with, in both places: the comparison pairs instances of one class.
const AROUND: &str = "Folder";
const NAMESAKE: &str = "Configuration";

/// Makes a model the place that holds its instance at `path`, and there alone.
fn stand_model_at(dom: &mut RbxWeakDom, path: &[(String, usize)]) -> Result<()> {
    let [root] = *dom.root().children() else {
        bail!(
            "The model holds {} instances at its top, and `rbx cmp` compares a model of one",
            dom.root().children().len()
        );
    };
    dom.transfer_within(root, RbxRef::none());
    let stand_in = stand_in_at(dom, path);
    let parent = dom.get_by_ref(stand_in).map(RbxInstance::parent);
    dom.destroy(stand_in);
    dom.transfer_within(root, parent.context("--path names no instance")?);
    let root = dom.get_by_ref_mut(root).context("The model is empty")?;
    root.name.clone_from(&path[path.len() - 1].0);
    Ok(())
}

/// The instance at `path`, which stands there from now on if none did.
pub(crate) fn stand_in_at(dom: &mut RbxWeakDom, path: &[(String, usize)]) -> RbxRef {
    let mut at = dom.root_ref();
    for (depth, (name, ordinal)) in path.iter().enumerate() {
        let mut namesakes = namesakes(dom, at, name);
        while namesakes.len() < *ordinal {
            let class = match namesakes.len() + 1 == *ordinal {
                false => NAMESAKE,
                true if depth == 0 => name,
                true => AROUND,
            };
            namesakes.push(dom.insert(at, InstanceBuilder::new(class).with_name(name)));
        }
        at = namesakes[ordinal - 1];
    }
    at
}

/// Gives what stands around the instance at `path` the classes
/// `stand_in_at` gives it. False where nothing stands there.
fn set_apart(dom: &mut RbxWeakDom, path: &[(String, usize)]) -> bool {
    let mut parent = dom.root_ref();
    for (depth, (name, ordinal)) in path.iter().enumerate() {
        let namesakes = namesakes(dom, parent, name);
        let Some(&chosen) = namesakes.get(ordinal - 1) else {
            return false;
        };
        for namesake in namesakes {
            let class = match namesake == chosen {
                false => NAMESAKE,
                true if depth == 0 || depth + 1 == path.len() => continue,
                true => AROUND,
            };
            if let Some(instance) = dom.get_by_ref_mut(namesake) {
                instance.class = class.into();
                instance.properties.clear();
            }
        }
        parent = chosen;
    }
    true
}

fn namesakes(dom: &RbxWeakDom, parent: RbxRef, name: &str) -> Vec<RbxRef> {
    let named = |child: &RbxRef| {
        dom.get_by_ref(*child)
            .is_some_and(|child| child.name == name)
    };
    (dom.get_by_ref(parent).into_iter())
        .flat_map(|parent| parent.children().iter().copied())
        .filter(named)
        .collect()
}

fn descendants(dom: &RbxWeakDom) -> Descendants<'_> {
    Descendants {
        dom,
        pending: dom.root().children().iter().rev().copied().collect(),
    }
}

fn script_source(dom: &RbxWeakDom, referent: RbxRef) -> Option<&str> {
    let instance = dom.get_by_ref(referent)?;
    if !is_lua_source_class(instance.class.as_str()) {
        return None;
    }
    match instance
        .properties
        .iter()
        .find(|(name, _)| name.as_str() == "Source")
        .map(|(_, value)| value)
    {
        Some(RbxVariant::String(source)) => Some(source),
        None => Some(""),
        _ => None,
    }
}

fn query_result(dom: &RbxWeakDom, paths: &mut RbxDomPaths<'_>, referent: RbxRef) -> Value {
    let instance = dom
        .get_by_ref(referent)
        .expect("query results contain live referents");
    let (path, ordinals) = paths.parts(referent);
    let mut result = Map::from_iter([
        ("path".to_string(), json!(path)),
        ("name".to_string(), json!(instance.name)),
        ("className".to_string(), json!(instance.class.as_str())),
    ]);
    if ordinals.iter().any(|ordinal| *ordinal != 1) {
        result.insert("ordinals".to_string(), json!(ordinals));
    }
    Value::Object(result)
}

enum PropertyRequest<'a> {
    All,
    Named(PropertyNames<'a>),
}

struct PropertyNames<'a> {
    names: Vec<&'a str>,
    classes: RefCell<AHashMap<(Ustr, &'a str), Rc<ClassProperty>>>,
}

impl<'a> PropertyNames<'a> {
    fn of_class(&self, class: Ustr, name: &'a str) -> Rc<ClassProperty> {
        let mut classes = self.classes.borrow_mut();
        let known = classes.entry((class, name));
        Rc::clone(known.or_insert_with(|| Rc::new(ClassProperty::of(&class, name))))
    }
}

impl<'a> PropertyRequest<'a> {
    fn parse(raw: &'a [String]) -> Result<Option<Self>> {
        if raw.is_empty() {
            return Ok(None);
        }
        let names = raw
            .iter()
            .map(|name| name.trim())
            .filter(|name| !name.is_empty())
            .collect::<Vec<_>>();
        if names.is_empty() {
            bail!("--props needs property names or all, for example --props Anchored,Size");
        }
        if names.iter().any(|name| name.eq_ignore_ascii_case("all")) {
            return Ok(Some(Self::All));
        }
        Ok(Some(Self::Named(PropertyNames {
            names,
            classes: RefCell::default(),
        })))
    }

    /// The properties of a class its names are answered from, in lower case.
    fn reads(&self, class_name: &str) -> Vec<String> {
        let Self::Named(asked) = self else {
            return Vec::new();
        };
        let mut names = vec!["attributes".to_string()];
        for name in &asked.names {
            let base = name.split('.').next().unwrap_or(name);
            names.extend(asked.of_class(class_name.into(), base).sources());
        }
        names
    }
}

/// A value as a record names it: an enum item as `Enum.Type.Item` and a
/// reference by the path of its target.
fn named_value(value: Value) -> Value {
    let text = || value_text(&value, Place::Line);
    match value["_type"].as_str() {
        Some("EnumItem") => {
            let kind = value["enumType"].as_str().unwrap_or("Enum");
            json!(format!("{kind}.{}", text()))
        }
        Some("Ref") => json!(text()),
        _ => value,
    }
}

/// What Roblox says of a property of a class.
#[derive(Clone, Copy)]
struct KnownProperty<'a> {
    descriptor: Option<&'a PropertyDescriptor<'a>>,
    default: Option<&'a RbxVariant>,
}

/// One instance of a place file as a search reads it.
struct PlaceInstance<'a> {
    dom: &'a RbxWeakDom,
    paths: &'a RefCell<RbxDomPaths<'a>>,
    referent: RbxRef,
    instance: &'a RbxInstance,
    /// The properties each instance holds the class default of.
    defaults: &'a HashMap<RbxRef, Vec<Ustr>>,
    database: &'a ReflectionDatabase<'a>,
    /// By class and name, those looked up so far.
    known: &'a RefCell<AHashMap<(Ustr, Ustr), KnownProperty<'a>>>,
}

impl<'a> PlaceInstance<'a> {
    fn known(&self, name: Ustr) -> KnownProperty<'a> {
        let (database, class) = (self.database, self.instance.class);
        let mut known = self.known.borrow_mut();
        *known.entry((class, name)).or_insert_with(|| {
            let classes = &database.classes;
            let held_by = classes.get(class.as_str());
            let held_by = held_by.or_else(|| classes.get("Instance"));
            KnownProperty {
                descriptor: rbx_property_descriptor(database, &class, &name),
                default: held_by.and_then(|class| database.find_default_property(class, &name)),
            }
        })
    }

    /// Those of its properties whose name `is` one looked for.
    fn saved(&self, is: impl Fn(&str) -> bool) -> impl Iterator<Item = (Ustr, &'a RbxVariant)> {
        let defaults = self.defaults.get(&self.referent).into_iter().flatten();
        let defaults = defaults.map(|name| (*name, None));
        let held = (self.instance.properties.iter()).map(|(name, value)| (*name, Some(value)));
        held.chain(defaults)
            .filter(move |(name, _)| is(name))
            .filter_map(|(name, value)| Some((name, value.or_else(|| self.known(name).default)?)))
    }

    fn saved_property(&self, name: &str) -> Option<(Ustr, &'a RbxVariant)> {
        let exact = self.instance.properties.get_key_value(&Ustr::from(name));
        let exact = exact.map(|(name, value)| (*name, value));
        exact.or_else(|| (self.saved(|held| held.eq_ignore_ascii_case(name))).next())
    }

    fn value(&self, name: Ustr, value: &RbxVariant) -> Value {
        if let RbxVariant::Ref(target) = value {
            if *target == self.dom.root_ref() || self.dom.get_by_ref(*target).is_none() {
                return Value::Null;
            }
            let (path, ordinals) = self.paths.borrow_mut().parts(*target);
            return search::reference_to(&path, &ordinals);
        }
        let descriptor = self.known(name).descriptor;
        let refs = BytecodeModelImportRefs::default();
        rbx_variant_to_settings_json(value, descriptor, self.database, &refs)
            .or_else(|| serde_json::to_value(value).ok())
            .unwrap_or(Value::Null)
    }

    /// The pivot of a Model, from where it and the rows below it are.
    fn pivot(&self) -> Option<Value> {
        let below = Descendants {
            dom: self.dom,
            pending: vec![self.referent],
        };
        let rows = below.collect::<Vec<_>>();
        let row_of = (rows.iter().enumerate())
            .map(|(row, referent)| (*referent, row + 1))
            .collect::<HashMap<_, _>>();
        let instances = rows.iter().map(|referent| {
            let instance = self.dom.get_by_ref(*referent)?;
            let (name, class) = (instance.name.clone(), instance.class.to_string());
            let mut row = SettingsBytecodeInstance::new(String::new(), name, class, None);
            let part = Self {
                referent: *referent,
                instance,
                ..*self
            };
            for name in PLACED_BY {
                let held = part.saved_property(name);
                let held = held.or_else(|| part.saved_property(&format!("{name}Data")));
                let value = match held {
                    Some((_, RbxVariant::Ref(part))) => {
                        json!({ "_type": "Ref", "instanceIndex": row_of.get(part) })
                    }
                    Some((_, value)) => self.value(name.into(), value),
                    None => continue,
                };
                row.properties.insert(name.to_string(), value);
            }
            Some(row)
        });
        let document = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: instances.collect::<Option<_>>()?,
        };
        let all = (0..rows.len()).collect::<Vec<_>>();
        Some(container_place(&document, &all).ok()??.pivot)
    }

    fn attributes(&self) -> impl Iterator<Item = (&String, &RbxVariant)> {
        let held = self.instance.properties.get(&Ustr::from("Attributes"));
        let attributes = held.and_then(|value| match value {
            RbxVariant::Attributes(attributes) => Some(attributes),
            _ => None,
        });
        attributes
            .into_iter()
            .flat_map(|attributes| attributes.iter())
    }
}

impl Searched for PlaceInstance<'_> {
    fn name(&self) -> &str {
        &self.instance.name
    }

    fn class_name(&self) -> &str {
        self.instance.class.as_str()
    }

    fn is_service(&self) -> bool {
        self.instance.parent() == self.dom.root_ref() && is_service_class(self.class_name())
    }

    fn path(&self) -> (Cow<'_, [String]>, Cow<'_, [usize]>) {
        let (path, ordinals) = self.paths.borrow_mut().parts(self.referent);
        (path.into(), ordinals.into())
    }

    fn property(&self, name: &str) -> Option<Cow<'_, Value>> {
        let Some((name, value)) = self.saved_property(name) else {
            let placed = place_name(name).is_some() && search::is_model(self.class_name());
            let pivot = placed.then(|| self.pivot()).flatten()?;
            return Some(Cow::Owned(search::place_of(&pivot, name)?.into_owned()));
        };
        Some(Cow::Owned(self.value(name, value)))
    }

    fn attribute(&self, name: &str) -> Option<Cow<'_, Value>> {
        let mut attributes = self.attributes();
        let (name, value) = attributes.find(|(held, _)| held.eq_ignore_ascii_case(name))?;
        let text = match value {
            RbxVariant::BinaryString(text) => std::str::from_utf8(text.as_ref()).ok(),
            _ => None,
        };
        Some(Cow::Owned(text.map_or_else(
            || self.value(name.as_str().into(), value),
            Value::from,
        )))
    }

    fn attribute_names(&self) -> Vec<String> {
        self.attributes().map(|(name, _)| name.clone()).collect()
    }

    fn uses(&self, id: &str) -> bool {
        let mut held = self.saved(|name| name != "Source").filter(|(_, value)| {
            matches!(
                value,
                RbxVariant::String(_)
                    | RbxVariant::Content(_)
                    | RbxVariant::ContentId(_)
                    | RbxVariant::Int64(_)
                    | RbxVariant::Float64(_)
                    | RbxVariant::Font(_)
            )
        });
        held.any(|(name, value)| names_asset(&self.value(name, value), id))
            || (self.attribute_names().iter())
                .filter_map(|name| self.attribute(name))
                .any(|value| names_asset(&value, id))
    }

    fn referred(&self, name: &str) -> Option<Self> {
        let referent = match name.eq_ignore_ascii_case("Parent") {
            true => self.instance.parent(),
            false => match self.saved_property(name)?.1 {
                RbxVariant::Ref(target) => *target,
                _ => return None,
            },
        };
        let instance = self.dom.get_by_ref(referent)?;
        (referent != self.dom.root_ref()).then_some(Self {
            referent,
            instance,
            ..*self
        })
    }

    fn source(&self) -> Option<&str> {
        script_source(self.dom, self.referent)
    }
}

/// A serialized property missing from the file loads as the class default
/// (`defaulted`, e.g. a place saved before the property existed). Properties
/// Roblox derives from others instead of saving (BrickColor) are `notSaved`;
/// names the class does not have are `unknown`.
fn insert_property_values<'a>(
    result: &mut Value,
    of: &PlaceInstance<'_>,
    request: &PropertyRequest<'a>,
) {
    let instance = of.instance;
    let class_name = of.class_name();
    let mut values = Map::new();
    let mut defaulted = Vec::new();
    let mut not_saved = Vec::new();
    let mut unknown = Vec::new();
    match request {
        PropertyRequest::All => {
            let mut properties = of.saved(|_| true).collect::<Vec<_>>();
            properties.sort_unstable_by(|(left, _), (right, _)| left.as_str().cmp(right.as_str()));
            for (name, value) in properties {
                values.insert(name.to_string(), of.value(name, value));
            }
        }
        PropertyRequest::Named(asked_for) => {
            let mut attributes = Map::new();
            for requested in &asked_for.names {
                let metadata = match requested.to_ascii_lowercase().as_str() {
                    "name" => Some(("Name", json!(instance.name))),
                    "classname" => Some(("ClassName", json!(class_name))),
                    "parent" => {
                        let parent = RbxVariant::Ref(instance.parent());
                        Some(("Parent", of.value("Parent".into(), &parent)))
                    }
                    _ => None,
                };
                if let Some((name, value)) = metadata {
                    values.insert(name.to_string(), value);
                    continue;
                }
                let without_at = |name: &'a str| name.strip_prefix('@').unwrap_or(name);
                let (asked, part) = match requested.split_once('.') {
                    Some((asked, part)) if of.attribute(without_at(requested)).is_none() => {
                        (asked, Some(part))
                    }
                    _ => (*requested, None),
                };
                let attribute = without_at(asked);
                let property = asked_for.of_class(instance.class, asked);
                let name = property.name.unwrap_or(asked);
                let named = |name: &str, value: Cow<'_, Value>| match part {
                    None => Some((name.to_string(), value.into_owned())),
                    Some(part) => {
                        part_at(&value, part).map(|(path, value)| (format!("{name}{path}"), value))
                    }
                };
                if let Some(value) = property.stated(|name| of.property(name)) {
                    values.extend(named(name, value));
                } else if let Some(value) = of.attribute(attribute) {
                    attributes.extend(named(attribute, value));
                } else if property.name.is_none() {
                    unknown.push(requested.to_string());
                } else if let Some(value) = property.read(|_| None) {
                    values.extend(named(name, value));
                    defaulted.push(name.to_string());
                } else {
                    not_saved.push(name.to_string());
                }
            }
            if !attributes.is_empty() {
                values.insert("Attributes".to_string(), Value::Object(attributes));
            }
        }
    }
    result["props"] = Value::Object(values);
    for (key, names) in [
        ("defaulted", defaulted),
        ("notSaved", not_saved),
        ("unknown", unknown),
    ] {
        if !names.is_empty() {
            result[key] = json!(names);
        }
    }
}

pub(crate) fn query_place(args: QueryPlaceArgs) -> Result<()> {
    // One decode of the place answers several lookups.
    let mut tests = Test::asked(&args.search)?;
    tests.extend(Test::any_of(&args.source, Test::in_source)?);
    let filtered = !tests.is_empty();
    let query = args.query.as_deref();
    let file = query.and_then(|query| path_of_file(Path::new("."), query));
    let query = file
        .as_deref()
        .or(query)
        .map(Test::query)
        .transpose()?
        .flatten();
    let is_words = !filtered && query.as_ref().is_some_and(Test::is_words);
    let counts = Counts::asked(&args.search)?;
    if query.is_none() && !filtered && counts.is_none() {
        let input = args.input.display();
        ensure!(
            args.input.exists(),
            "There is no place file {input}. `rbx q PLACE.rbxl '{input}'` searches a saved place, `rbx f --where '{input}'` the project files"
        );
        bail!("Provide a query, --name, --class, or --source");
    }
    let properties = PropertyRequest::parse(&args.props)?;
    let database = rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;

    let mut place = None;
    match query {
        Some(query)
            if filtered
                && (args.search.matching.is_some() && query.is_words()
                    || query.is_place(!args.search.name.is_empty())) =>
        {
            place = Some(Search::new(vec![query]));
        }
        query => tests.extend(query),
    }
    let search = Search::new(tests);
    let wanted = |class_name: &str| {
        if matches!(properties, Some(PropertyRequest::All))
            || !database.classes.contains_key(class_name)
        {
            return None;
        }
        let classes = HashSet::from([class_name]);
        let counted = counts.as_ref().map_or(&[][..], |counts| &counts.fields);
        let mut reads = search.reads_of(&classes, counted);
        if let Some(place) = &place {
            reads.extend(place.reads_of(&classes, &[]));
        }
        if let Some(properties) = &properties {
            reads.extend(properties.reads(class_name));
        }
        // The pivot of a Model is worked out from the parts in it.
        if reads.iter().any(|name| place_name(name).is_some()) {
            let placed_by = PLACED_BY.map(str::to_ascii_lowercase);
            reads.extend(placed_by.iter().map(|name| format!("{name}data")));
            reads.extend(placed_by);
        }
        Some(reads)
    };
    let read = sparse_place_dom(&args.input, &wanted)?;
    let (dom, defaults) = (read.dom, read.elided_defaults);
    let limit = match args.search.limit {
        limit if limit > 0 && !args.search.all => limit,
        _ => usize::MAX,
    };
    let paths = RefCell::new(RbxDomPaths::new(&dom));
    let known = RefCell::default();
    let instance_at = |referent| {
        Some(PlaceInstance {
            dom: &dom,
            paths: &paths,
            referent,
            instance: dom.get_by_ref(referent)?,
            defaults: &defaults,
            database,
            known: &known,
        })
    };
    let mut within = descendants(&dom);
    if let Some(place) = &place {
        let is_at = |at: &RbxRef| instance_at(*at).is_some_and(|at| place.matches(&at));
        let found = descendants(&dom).filter(is_at).collect::<Vec<_>>();
        let typed = args.query.as_deref().unwrap_or_default();
        if found.is_empty() {
            let hint = place
                .hint()
                .map_or_else(String::new, |hint| format!("; {hint}"));
            bail!("Nothing is at {typed}{hint}");
        }
        within.pending = topmost(&dom, found, typed);
    }
    let within = within.collect::<Vec<_>>();
    let searched = within.len();
    let mut matches = Vec::new();
    let mut shown = Vec::new();
    let mut matched = 0usize;
    loop {
        for candidate in within.iter().filter_map(|referent| instance_at(*referent)) {
            if !search.matches(&candidate) {
                continue;
            }
            matched += 1;
            if let Some(counts) = &counts {
                counts.add(&candidate);
                continue;
            }
            if matched > limit {
                continue;
            }
            let referent = candidate.referent;
            let mut result = query_result(&dom, &mut paths.borrow_mut(), referent);
            if let Some(properties) = &properties {
                insert_property_values(&mut result, &candidate, properties);
            }
            let names = paths.borrow_mut().names(referent);
            shown.push((names, candidate.instance.class.as_str()));
            matches.push(result);
        }
        if !search.widens(matched > 0) {
            break;
        }
    }

    search.check(matched > 0)?;
    let hint = (matched == 0).then(|| {
        let of_source = || "script source is searched with -s TEXT".to_string();
        let below = || args.search.service_hint();
        (search.hint().or_else(below)).or_else(|| is_words.then(of_source))
    });
    let hint = hint.flatten();
    let hint = hint.or_else(|| search.case_note().map(str::to_string));
    if let Some(counts) = &counts {
        counts.print(&args.search, args.pretty, matched > 0)?;
        hint.into_iter().for_each(|hint| eprintln!("{hint}"));
        return Ok(());
    }
    if crate::app::output::compact_text_output() {
        let left_out = format!("{limit} of {matched} shown; --all or -l N shows more");
        let mut lines = match (matched, hint) {
            (0, Some(hint)) => vec![format!("no matches; {hint}")],
            (0, None) => vec!["no matches".to_string()],
            (_, note) => {
                let mut lines = query_lines(&shown, &matches, properties.is_some());
                lines.extend(note);
                lines
            }
        };
        lines.extend((matched > limit).then_some(left_out));
        println!("{}", lines.join("\n"));
        return Ok(());
    }
    let props = matches
        .iter_mut()
        .filter_map(|found| found.get_mut("props"));
    for value in props
        .filter_map(Value::as_object_mut)
        .flat_map(Map::values_mut)
    {
        *value = named_value(value.take());
    }
    let mut result = json!({
        "ok": true,
        "input": args.input,
        "matches": matches,
        "searched": searched,
    });
    if matched > limit {
        result["truncated"] = json!(true);
        result["matched"] = json!(matched);
    }
    if let Some(hint) = hint {
        result["hint"] = json!(hint);
    }
    print_json_output(&result, args.pretty)
}

type NumberedNames = Vec<(String, Option<usize>)>;

/// The matches of a place file as `rbx f` prints those of a project, and what
/// the file does not hold of the properties asked for.
fn query_lines(
    shown: &[(NumberedNames, &str)],
    matches: &[Value],
    with_fields: bool,
) -> Vec<String> {
    let mut absent = BTreeMap::<&str, BTreeSet<&str>>::new();
    let fields = matches.iter().map(|found| {
        let mut properties = found["props"].clone();
        let record = properties.as_object_mut();
        let attributes = record.and_then(|record| record.remove("Attributes"));
        let names = |key: &str| {
            let names = found[key].as_array().into_iter().flatten();
            names.filter_map(Value::as_str)
        };
        let mut fields = field_texts(Some(&properties), attributes.as_ref(), Place::Row);
        for field in &mut fields {
            let is_default = |name| field.split('=').next() == Some(name);
            if names("defaulted").any(is_default) {
                field.push_str(" (class default)");
            }
        }
        for key in ["notSaved", "unknown"] {
            absent.entry(key).or_default().extend(names(key));
        }
        fields.join(" ")
    });
    let fields = fields.collect::<Vec<_>>();
    let lines = shown
        .iter()
        .zip(&fields)
        .map(|((names, class_name), fields)| {
            let names = names.iter().map(|(name, number)| (name.as_str(), *number));
            let fields = Some(fields).filter(|fields| !fields.is_empty());
            MatchLine::new(names.collect(), class_name, fields, with_fields)
        });
    let mut texts = vec![match_lines(&lines.collect::<Vec<_>>())];
    for (key, said) in [
        ("notSaved", "never saved in a place file"),
        ("unknown", "no property of a class shown"),
    ] {
        let names = absent.remove(key).unwrap_or_default();
        if !names.is_empty() {
            let names = names.into_iter().collect::<Vec<_>>().join(", ");
            texts.push(format!("{names}: {said}"));
        }
    }
    texts
}

/// Of the instances `found` for something typed as a place those it is the
/// whole name of, where it is one, without those below another; last first.
fn topmost(dom: &RbxWeakDom, mut found: Vec<RbxRef>, typed: &str) -> Vec<RbxRef> {
    let at = |referent: &RbxRef| dom.get_by_ref(*referent);
    let named =
        |referent: &RbxRef| at(referent).is_some_and(|at| at.name.eq_ignore_ascii_case(typed));
    if found.iter().any(named) {
        found.retain(named);
    }
    let all = found.iter().copied().collect::<HashSet<_>>();
    found.retain(|referent| {
        let above = std::iter::successors(at(referent), |below| at(&below.parent()));
        !above.skip(1).any(|above| all.contains(&above.referent()))
    });
    found.reverse();
    found
}

fn projected_services(projection: &config::ProjectionStage) -> Result<Vec<String>> {
    let mut services = Vec::new();
    for entry in projection.service_folders()? {
        if let Some(name) = entry.file_name().and_then(|name| name.to_str())
            && !name.starts_with('.')
        {
            services.push(name.to_string());
        }
    }
    services.sort();
    Ok(services)
}

/// The scripts of a place, each under the names from its service down to it,
/// and the names of the place's services.
pub(super) struct PlaceScripts {
    pub(super) services: Vec<String>,
    pub(super) scripts: Vec<(Vec<String>, ScriptRecord)>,
}

impl PlaceScripts {
    fn record(class_name: &str, source: &str) -> ScriptRecord {
        ScriptRecord {
            class_name: class_name.to_string(),
            source: normalized_source_bytes(source.as_bytes()).collect(),
        }
    }

    pub(super) fn of_dom(dom: &RbxWeakDom) -> Self {
        let services = (dom.root().children().iter())
            .filter_map(|id| dom.get_by_ref(*id).map(|node| node.name.clone()))
            .collect();
        let scripts = descendants(dom)
            .filter_map(|referent| {
                let source = script_source(dom, referent)?;
                let class_name = dom.get_by_ref(referent)?.class.as_str();
                let (path, _) = rbx_dom_instance_path_parts(dom, referent);
                Some((path, Self::record(class_name, source)))
            })
            .collect();
        Self { services, scripts }
    }

    /// Of a place file, as `of_dom` gives them of its DOM. A binary file is
    /// read for them alone: every instance by its name and class, and each
    /// script with its Source.
    pub(super) fn of_file(path: &Path) -> Result<Self> {
        if path.is_dir() {
            return Ok(Self::of_dom(&project_dom(path, None, None, None)?));
        }
        let format = file_format(path)?;
        let database =
            rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
        let kept = (database.classes.keys())
            .map(|class| {
                let kept = is_lua_source_class(class).then(|| "Source".to_string());
                (class.to_string(), kept.into_iter().collect())
            })
            .collect();
        let Some(flat) = format.read_flat(path, kept)? else {
            return Ok(Self::of_dom(&place_dom(path)?));
        };
        let segment = |index: usize| {
            let instance = &flat.instances[index];
            if instance.parent_index.is_none() && is_service_class(instance.class.as_str()) {
                instance.class.to_string()
            } else {
                instance.name.clone()
            }
        };
        let script = |(index, instance): (usize, &rbx_binary::FlatInstance)| {
            if !is_lua_source_class(instance.class.as_str()) {
                return None;
            }
            let mut saved = instance.properties.iter().rev();
            let saved = saved.find(|(name, _)| name.as_str() == "Source");
            let source = match saved {
                Some((_, RbxVariant::String(source))) => source.as_str(),
                None => "",
                _ => return None,
            };
            let mut path = vec![segment(index)];
            let mut parent = instance.parent_index;
            while let Some(index) = parent {
                path.push(segment(index));
                parent = flat.instances[index].parent_index;
            }
            path.reverse();
            Some((path, Self::record(instance.class.as_str(), source)))
        };
        Ok(Self {
            services: (flat.root_indices.iter())
                .map(|root| flat.instances[*root].name.clone())
                .collect(),
            scripts: (flat.instances.iter().enumerate())
                .filter_map(script)
                .collect(),
        })
    }

    /// The scripts under the services `services` names, by their paths.
    fn groups(self, services: &BTreeSet<String>) -> ScriptGroups {
        let mut groups = ScriptGroups::new();
        for (path, script) in self.scripts {
            if path.first().is_some_and(|name| services.contains(name)) {
                groups.entry(path).or_default().push(script);
            }
        }
        for scripts in groups.values_mut() {
            scripts.sort();
        }
        groups
    }
}

fn remove_exact_matches(project: &mut Vec<ScriptRecord>, place: &mut Vec<ScriptRecord>) -> usize {
    let mut matched = 0;
    let mut index = 0;
    while index < project.len() {
        if let Ok(place_index) = place.binary_search(&project[index]) {
            project.remove(index);
            place.remove(place_index);
            matched += 1;
        } else {
            index += 1;
        }
    }
    matched
}

fn take_same_class(scripts: &mut Vec<ScriptRecord>, class_name: &str) -> Option<ScriptRecord> {
    let index = scripts
        .iter()
        .position(|script| script.class_name == class_name)?;
    Some(scripts.remove(index))
}

fn difference_value(
    kind: &str,
    path: &[String],
    project: Option<&ScriptRecord>,
    place: Option<&ScriptRecord>,
) -> Value {
    let mut value = Map::from_iter([
        ("kind".to_string(), json!(kind)),
        ("path".to_string(), json!(path)),
    ]);
    match (project, place) {
        (Some(project), Some(place)) if project.class_name == place.class_name => {
            value.insert("class".to_string(), json!(project.class_name));
        }
        _ => {
            if let Some(project) = project {
                value.insert("projectClass".to_string(), json!(project.class_name));
            }
            if let Some(place) = place {
                value.insert("placeClass".to_string(), json!(place.class_name));
            }
        }
    }
    Value::Object(value)
}

pub(super) fn project_dom(
    root: &Path,
    only: Option<&BTreeSet<String>>,
    instead: Option<String>,
    beside: Option<&Stores>,
) -> Result<RbxWeakDom> {
    let loaded = config::load_project(Some(root), None)?;
    let projection = config::stage_to_read(&loaded, only)?;
    let mut services = projected_services(&projection)?;
    services.retain(|service| only.is_none_or(|only| only.contains(service)));
    stores_dom(projection.stores(), services, instead, beside)
}

pub(super) fn asked_service(path: &str) -> Option<&str> {
    leading_service(path, |name| DEFAULT_SYNC_SERVICES.contains(&name))
}

/// Whether two folders, or two files, hold the same.
fn same_files(one: &Path, other: &Path) -> Result<bool> {
    let files = |root: &Path| -> Result<Vec<PathBuf>> {
        if !root.is_dir() {
            return Ok(root.exists().then(PathBuf::new).into_iter().collect());
        }
        let listing = Listing::of(root);
        let files = listing.all_under(root)?.iter();
        files
            .map(|file| Ok(file.strip_prefix(root)?.to_path_buf()))
            .collect()
    };
    let (ours, theirs) = rayon::join(|| files(one), || files(other));
    let ours = ours?;
    if ours != theirs? {
        return Ok(false);
    }
    let read = |root: &Path, file: &Path| match file.as_os_str().is_empty() {
        true => std::fs::read(root),
        false => std::fs::read(root.join(file)),
    };
    let same = |file: &PathBuf| Ok(read(one, file)? == read(other, file)?);
    let same = ours.par_iter().map(same);
    let other_or_failed = same.find_any(|same| !matches!(same, Ok(true)));
    other_or_failed.unwrap_or(Ok(true))
}

/// The services the paths asked for start with. A path that names none may
/// lead into any of them.
fn asked_services(paths: &[String]) -> Option<BTreeSet<String>> {
    let services = paths.iter().map(|path| asked_service(path));
    services
        .map(|service| service.map(str::to_string))
        .collect()
}

/// The services of which two projects hold other files, and those the paths
/// asked for start with: the others need no reading.
fn services_to_read(roots: [&Path; 2], paths: &[String]) -> Result<Option<BTreeSet<String>>> {
    let Some(mut read) = asked_services(paths) else {
        return Ok(None);
    };
    let stage = |root: &Path| -> Result<_> {
        let project = config::stage_to_read(&config::load_project(Some(root), None)?, None)?;
        let services = projected_services(&project)?;
        Ok((project, services))
    };
    let (one, other) = rayon::join(|| stage(roots[0]), || stage(roots[1]));
    let ((one, ours), (other, theirs)) = (one?, other?);
    let differs = |service: String| -> Result<Option<String>> {
        let [folder, beside] = [&one, &other].map(|project| project.stores().folder(&service));
        let [store, store_beside] = [&folder, &beside].map(|at| service_settings_path(at));
        let same = same_files(&folder, &beside)? && same_files(&store, &store_beside)?;
        Ok((!same).then_some(service))
    };
    let services = ours.into_iter().chain(theirs).collect::<BTreeSet<_>>();
    let differing = services.into_par_iter().map(differs);
    let differing = differing.collect::<Result<Vec<_>>>()?;
    read.extend(differing.into_iter().flatten());
    Ok(Some(read))
}

/// The stores of a project as a place. Those of some services still refer to
/// what the others hold: something stands there for it, which a comparison of
/// the services of the project alone does not see. For another one, `instead`
/// is the command that compares these alone. Beside another project it takes
/// what `stores_apart` says of both (`beside`) and gives each instance the
/// members its store does, else as a place file holds them.
fn stores_dom(
    stores: ServiceFolders<'_>,
    services: Vec<String>,
    instead: Option<String>,
    beside: Option<&Stores>,
) -> Result<RbxWeakDom> {
    if services.is_empty() {
        return Ok(RbxWeakDom::new(InstanceBuilder::new("DataModel")));
    }
    let read = (beside.into_iter().flat_map(|beside| &beside.read))
        .map(|(service, store)| (service.clone(), store))
        .collect();
    let mut members = PlaceImportProperties::default();
    members.members_as_stored = beside.is_some();
    members.numbered = beside.map_or_else(Vec::new, |beside| beside.twins.clone());
    let mut build = build_rbx_place(stores, services.clone(), Some(&read), false, members, true)?;
    for mut reference in std::mem::take(&mut build.outside_references) {
        let Some((names, ordinals)) = reference.path.take() else {
            continue;
        };
        if names.first().is_none_or(|name| services.contains(name)) {
            continue;
        }
        if let Some(instead) = &instead {
            bail!(
                "{} refers to {}, which the project does not hold. Compare the services it holds with `{instead}`",
                reference.from,
                reference.to
            );
        }
        let target = stand_in_at(&mut build.dom, &numbered(names, ordinals));
        reference.point_at(target, &mut build.dom);
    }
    Ok(build.dom)
}

/// The services of the project that `input` is compared with. A place file has
/// services that a project never holds, so it is compared in these alone.
fn compared_services(
    projection: &config::ProjectionStage,
    loaded: &config::LoadedProject,
    input: &Path,
) -> Result<Vec<String>> {
    let services = projected_services(projection)?;
    anyhow::ensure!(
        !services.is_empty() || input.is_dir(),
        "{} is still empty, so there is nothing to compare with; `rbx pi FILE` puts a place into it",
        loaded.root.display()
    );
    Ok(services)
}

fn side(path: &Path) -> Value {
    let identity = if path.is_dir() {
        config::load_project(Some(path), None)
            .ok()
            .and_then(|p| crate::cloud::command::discover_identity(Some(&p.path), None, None).ok())
    } else if path.extension().is_some_and(|ext| ext == "jsonc") {
        crate::cloud::command::discover_identity(Some(path), None, None).ok()
    } else {
        None
    };
    let version = path
        .file_stem()
        .and_then(|n| n.to_str())
        .and_then(|n| n.rsplit_once("-v"))
        .and_then(|(_, v)| v.parse::<u64>().ok());
    let mut side = json!({"path":path,"placeId":identity.and_then(|i|i.place_id),"universeId":identity.and_then(|i|i.game_id),"version":version,"versionSource":version.map(|_|"filename")});
    if let Some(side) = side.as_object_mut() {
        side.retain(|_, value| !value.is_null());
    }
    side
}

fn snapshot_side(path: &Path, label: Option<&str>) -> Result<Value> {
    let mut side = side(path);
    if let Some(label) = label {
        let (place,version)=label.split_once(':').and_then(|(p,v)|Some((p.parse::<u64>().ok()?,v.parse::<u64>().ok()?)))
            .filter(|(p,v)|*p>0 && *v>0).context("Run `rbx cmp A B --path PATH --source-version ID:VERSION --target-version ID:VERSION`")?;
        anyhow::ensure!(
            side["placeId"].is_null() || side["placeId"] == place,
            "Place ID conflicts with the project. Check `rbx cmp --help`"
        );
        side["placeId"] = json!(place);
        side["version"] = json!(version);
        side["versionSource"] = json!("argument");
    }
    Ok(side)
}

fn script_path(root: &Path, relative: &Path) -> Result<std::path::PathBuf> {
    anyhow::ensure!(
        crate::automation::reconcile::is_source_path(relative)
            && relative
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
            && !relative.to_string_lossy().contains(':'),
        "Use project-relative .luau or .lua paths with `rbx cmp --scripts`"
    );
    let path = root.join(relative);
    ensure_existing_ancestor_inside(root, &path, "A compared script")?;
    Ok(path)
}

/// The name of a side of a comparison, for a copy that of what it is one of.
fn told(path: &Path, copies: &[(PathBuf, String)]) -> String {
    let copy = copies.iter().find(|(copy, _)| path.starts_with(copy));
    copy.map_or_else(|| path.display().to_string(), |(_, name)| name.clone())
}

fn selected_scripts(
    [left, right]: [&Path; 2],
    copies: &[(PathBuf, String)],
    files: &[std::path::PathBuf],
    copy: bool,
) -> Result<Value> {
    use crate::system::files::sha256_hex;
    let root = |dir: &Path| -> Result<_> {
        let loaded = config::load_project(Some(dir), None)?;
        Ok((std::fs::canonicalize(dir)?, loaded.project.source_root))
    };
    let ((a, source_root), (b, target_root)) = (root(left)?, root(right)?);
    let [before, after] = [left, right].map(|side| told(side, copies));
    anyhow::ensure!(
        !copy || !copies.iter().any(|(copy, _)| right.starts_with(copy)),
        "--copy writes to the second side, and {after} is no folder it can write to"
    );
    let mut entries = Vec::new();
    let mut writes = BTreeMap::new();
    for path in files.iter().collect::<BTreeSet<_>>() {
        let read = |path: &Path| -> Result<_> {
            Ok(if path.try_exists()? {
                Some(std::fs::read(path)?)
            } else {
                None
            })
        };
        let source = read(&script_path(&a, path)?)?;
        let inside = path.strip_prefix(&source_root).with_context(|| {
            format!(
                "Run `rbx cmp --scripts` with a script under {}",
                source_root.display()
            )
        })?;
        let target = script_path(&b, &target_root.join(inside))?;
        let current = read(&target)?;
        let status = match (&source, &current) {
            (None, None) => "in neither".to_string(),
            (None, _) => format!("only in {after}"),
            (_, None) => format!("only in {before}"),
            (Some(one), Some(other)) if one == other => "same".to_string(),
            _ => "changed".to_string(),
        };
        entries.push(json!({"path":path,"status":status,"sourceHash":source.as_deref().map(sha256_hex),"targetHash":current.as_deref().map(sha256_hex)}));
        if copy && status != "same" {
            let source =
                source.with_context(|| format!("{before} has no {} to copy", path.display()))?;
            writes.insert(target, source);
        }
    }
    crate::bytecode::apply_file_mutations(&writes, &[])?;
    let [source, target] = [(left, before), (right, after)].map(|(path, name)| {
        let mut side = side(path);
        side["path"] = json!(name);
        side
    });
    Ok(json!({"source":source,"target":target,"scripts":entries,"copiedAndVerified":writes.len()}))
}

#[test]
fn transfer_only_accepts_project_relative_scripts() {
    for p in [
        "../other.lua",
        "renium.project.jsonc",
        "/src/A.luau",
        "C:/A.luau",
    ] {
        assert!(script_path(Path::new("."), Path::new(p)).is_err());
    }
}

/// Takes a range of Git revisions apart: `A..B` is from A to B, `A...B` from
/// where the two parted to B, and a side left out is HEAD.
fn split_range(args: &mut ComparePlaceArgs, project: Option<&Path>) -> Result<()> {
    let range = args.input.to_string_lossy().into_owned();
    let Some((from, to)) = range.split_once("..") else {
        return Ok(());
    };
    let parted = to.strip_prefix('.');
    let to = parted.unwrap_or(to);
    if args.input.exists() || to.starts_with(['/', '\\', '.']) {
        return Ok(());
    }
    anyhow::ensure!(
        args.against.is_none(),
        "{range} names both sides; run `rbx cmp {range}` alone"
    );
    let [from, to] = [from, to].map(|side| if side.is_empty() { "HEAD" } else { side });
    args.against = Some(to.into());
    args.input = match parted {
        Some(_) => super::version_control::merge_base(project, from, to)?.into(),
        None => from.into(),
    };
    Ok(())
}

/// Makes `folder` a project of this store alone.
fn store_alone(store: &Path, folder: &Path) -> Result<()> {
    let service = SettingsBytecode::read_structure_file(store)?;
    let service = service.instances.first();
    let service = service.with_context(|| format!("{} holds nothing", store.display()))?;
    ensure!(
        is_service_class(&service.class_name),
        "{} holds {} alone. `rbx cmp` compares stores of whole services",
        store.display(),
        service.name
    );
    let instances = folder.join("instances");
    fs::create_dir_all(&instances)?;
    fs::write(
        folder.join(config::PROJECT_FILE_NAME),
        "{\"schemaVersion\": 1}\n",
    )?;
    fs::copy(store, instances.join(format!("{}.renium", service.name)))?;
    Ok(())
}

/// The alias of a place where a place is expected stands for its folder,
/// `studio` for the open place, a store for a project that has no other, and a
/// Git revision for the project as it was then, the one in the folder beside
/// it if there is one: `copies` gets a copy of it in `within`, made without
/// touching the place or the project, and its name. Answers the services that
/// copy holds where it is a folder of the ones the open place holds otherwise
/// than the project, and those asked for.
fn copy_sides(
    args: &mut ComparePlaceArgs,
    project: Option<&Path>,
    within: &Path,
    copies: &mut Vec<(PathBuf, String)>,
) -> Result<Option<BTreeSet<String>>> {
    let is_store = |side: &Path| side.is_file() && is_store_path(side);
    ensure!(
        is_store(&args.input) == args.against.as_deref().is_some_and(is_store),
        "A store has no text of its scripts, so it is compared with another store: `rbx cmp Before.renium instances/Workspace.renium`"
    );
    let is_place = |side: &Path| {
        side.exists() && !is_store(side)
            || is_model(side)
            || side
                .extension()
                .is_some_and(|kind| kind == "rbxl" || kind == "rbxlx")
    };
    let start = project.unwrap_or(Path::new("."));
    for side in std::iter::once(&mut args.input).chain(&mut args.against) {
        let name = side.to_string_lossy().into_owned();
        if is_place(side) || name == "studio" {
            continue;
        }
        if let Ok(Some(place)) = resolve_experience_place(start, Some(&name)) {
            anyhow::ensure!(
                !super::version_control::is_revision(start, &name),
                "{name} is a place of this project and a Git revision; write {} or refs/heads/{name}",
                place.root.display()
            );
            *side = place.root;
        }
    }
    let folder = std::iter::once(&args.input).chain(&args.against);
    let folder = folder.clone().find(|side| side.is_dir()).cloned();
    let project = folder.as_deref().or(project);
    let beside = (args.full && args.against.is_none() && !args.bounds)
        .then(|| asked_services(&args.path))
        .flatten();
    let mut held = None;
    for side in std::iter::once(&mut args.input).chain(&mut args.against) {
        if is_place(side) {
            continue;
        }
        let name = side.to_string_lossy().into_owned();
        let copy = within.join(copies.len().to_string());
        if name == "studio" {
            let place = copy.with_extension("rbxl");
            let open;
            (held, open) = super::publish::copy_open_place(&place, project, beside.clone())?;
            *side = if held.is_some() { copy } else { place };
            let open = open.map_or_else(|| STUDIO.to_string(), |open| format!("{STUDIO} ({open})"));
            copies.push((side.clone(), open));
        } else if is_store(side) {
            store_alone(side, &copy)?;
            copies.push((copy.clone(), name));
            *side = copy;
        } else {
            copies.push((copy.clone(), name.clone()));
            super::version_control::checkout_revision(project, &name, &copy)?;
            *side = copy;
        }
    }
    Ok(held)
}

/// The name of the open place as a side of a comparison, which that of the
/// place follows in brackets.
const STUDIO: &str = "Studio";

/// Whether this side is the open place. No Git revision has a space.
fn is_studio(side: &str) -> bool {
    side.strip_prefix(STUDIO)
        .is_some_and(|place| place.is_empty() || place.starts_with(" ("))
}

/// The side's name where it has stood in full before.
pub(super) fn short_side(side: &str) -> &str {
    if is_studio(side) { STUDIO } else { side }
}

/// What a comparison found, and that in words where it was asked for them.
type Compared = (Value, Option<String>);

/// The commits `--log` lists, and how long it looks for them.
const LISTED_COMMITS: usize = 20;
const LOG_TIME: std::time::Duration = std::time::Duration::from_secs(40);

/// The range with the commits its names stand for now, so that it stays the
/// same one while the branch goes on.
fn pinned(root: &Path, range: &str) -> Result<String> {
    let id = |name: &str| super::version_control::commit_id(root, name).map(|id| id[..12].into());
    let ends = |dots: &str| {
        range
            .split_once(dots)
            .map(|(from, to)| (from, dots.len(), to))
    };
    match ends("...").or_else(|| ends("..")) {
        Some((from, dots, to)) => {
            let [from, to]: [Result<String>; 2] =
                [from, to].map(|end| id(if end.is_empty() { "HEAD" } else { end }));
            Ok(format!("{}{}{}", from?, ".".repeat(dots), to?))
        }
        None => id(range),
    }
}

/// Each commit of the past of a revision, or of a range, that changed what
/// is compared, with what it changed.
fn compare_commits(
    args: &ComparePlaceArgs,
    project: Option<&Path>,
    within: &Path,
) -> Result<Compared> {
    let started = std::time::Instant::now();
    let loaded = config::load_project(project, None)?;
    let range = args.input.to_string_lossy();
    let files = (args.path.iter())
        .map(|path| match path_of_file(&loaded.root, path) {
            Some(_) => Some(vec![loaded.root.join(path)]),
            None => Some(config::files_of_service(&loaded, asked_service(path)?)),
        })
        .collect::<Option<Vec<_>>>()
        .filter(|files| !files.is_empty())
        .map_or_else(|| vec![loaded.root.clone()], |files| files.concat());
    let commits = super::version_control::commits(&loaded.root, &range, &files)?;
    let repository = super::version_control::Repository::of(&loaded.root)?;
    let mut folders = ["before", "after"].map(|side| within.join(side));
    let mut before = None;
    let (mut records, mut words) = (Vec::new(), String::new());
    let mut nowhere = None;
    let quote = |word: &String| match word.contains([' ', '[', '(', '\'']) {
        true => format!("\"{word}\""),
        false => word.clone(),
    };
    let mut what = args.path.iter().map(quote).collect::<Vec<_>>();
    if !args.props.is_empty() {
        what.push(format!("--props {}", args.props.join(",")));
    }
    what.extend(args.class.iter().map(|class| format!("--class {class}")));
    let mut older = None;
    for (at, commit) in commits.iter().enumerate().skip(args.skip) {
        let Some(parent) = &commit.parent else {
            continue;
        };
        if records.len() == LISTED_COMMITS || started.elapsed() > LOG_TIME {
            let whole = pinned(&loaded.root, &range)?;
            let next = [&["rbx cmp".to_string(), whole], &what[..]].concat();
            older = Some(format!("{} --log --skip {at}", next.join(" ")));
            break;
        }
        if before == Some(&commit.id) {
            folders.reverse();
        } else {
            repository.checkout_or_empty(&commit.id, &folders[1])?;
        }
        repository.checkout_or_empty(parent, &folders[0])?;
        before = Some(parent);
        let names = [format!("{}~1", commit.short), commit.short.clone()];
        let copies = folders.iter().cloned().zip(names).collect::<Vec<_>>();
        let mut args = args.clone();
        [args.input, _] = folders.clone();
        args.against = Some(folders[1].clone());
        let (mut record, told) = match compare_places(args, project, &copies, None) {
            Err(error)
                if error
                    .to_string()
                    .contains(super::place_diff::ON_NEITHER_SIDE) =>
            {
                nowhere.get_or_insert(error);
                continue;
            }
            compared => compared?,
        };
        if record["matches"] == true {
            continue;
        }
        for (key, value) in [
            ("commit", &commit.short),
            ("date", &commit.date),
            ("author", &commit.author),
            ("subject", &commit.subject),
        ] {
            record[key] = json!(value);
        }
        records.push(record);
        words += &format!(
            "{} {} {}: {}\n",
            commit.short, commit.date, commit.author, commit.subject
        );
        let told = told.unwrap_or_default();
        let lines = told.lines().skip(1);
        for line in lines.filter(|line| !line.starts_with(super::place_diff_words::THE_REST)) {
            words += &format!("  {line}\n");
        }
    }
    let mut result = json!({"commits": records});
    if let Some(older) = older {
        words += &format!("Older commits: `{older}`");
        result["olderCommits"] = json!(older);
    } else if records.is_empty() {
        if let Some(nowhere) = nowhere {
            return Err(nowhere);
        }
        words = match commits.iter().find(|commit| commit.parent.is_none()) {
            Some(first) => {
                // Says so where that commit has no such path either.
                if !args.path.is_empty() {
                    repository.checkout_or_empty(&first.id, &folders[0])?;
                    let mut args = args.clone();
                    args.input = folders[0].clone();
                    args.against = Some(folders[0].clone());
                    let copies = [(folders[0].clone(), first.short.clone())];
                    compare_places(args, project, &copies, None)?;
                }
                format!(
                    "No commit of {range} changed it since the first, {} {} {}: {}",
                    first.short, first.date, first.author, first.subject
                )
            }
            None => format!("No commit of {range} changed it"),
        };
    }
    let words = args.words.then(|| words.trim_end().to_string());
    Ok((result, words))
}

pub(crate) fn compare_place(mut args: ComparePlaceArgs, project: Option<&Path>) -> Result<()> {
    for other in std::mem::take(&mut args.other) {
        let typed = other.to_string_lossy();
        let service = asked_service(&typed);
        match is_luau_source(&other) || service.is_some() && !other.exists() {
            true => args.path.push(typed.into_owned()),
            false if args.against.is_none() => args.against = Some(other),
            false => bail!("{typed} is a third side; `rbx cmp A B` compares two"),
        }
    }
    anyhow::ensure!(
        !args.log || args.against.is_none(),
        "--log takes one revision or a range: `rbx cmp main~20..main Workspace.Map --log`"
    );
    anyhow::ensure!(
        !is_luau_source(&args.input),
        "{0} is one script of a side; `rbx cmp HEAD {0}` compares it with the last commit",
        args.input.display()
    );
    if !args.log {
        split_range(&mut args, project)?;
    }
    if args.scripts.is_empty() {
        args.words = !args.pretty && crate::app::output::prints_words();
        args.full |= args.words || args.values || args.rows || args.class.is_some();
        args.full |= !args.path.is_empty() || !args.props.is_empty() || args.log;
    }
    let pretty = args.pretty;
    let folder = create_unique_directory(&std::env::temp_dir(), "renium-compare-")?;
    let compared = if args.log {
        compare_commits(&args, project, &folder)
    } else {
        let mut copies = Vec::new();
        copy_sides(&mut args, project, &folder, &mut copies)
            .and_then(|held| compare_places(args, project, &copies, held))
    };
    let _ = std::fs::remove_dir_all(folder);
    let (result, words) = compared?;
    match words {
        Some(words) => println!("{words}"),
        None => print_json_output(&result, pretty)?,
    }
    Ok(())
}

/// Whether a place file is small enough to be held beside what it is compared
/// with. Its header has the number of its instances.
fn is_light(path: &Path) -> bool {
    const INSTANCES: u32 = 250_000;
    const BYTES: u64 = 64 << 20;
    let read = || -> std::io::Result<bool> {
        let mut file = fs::File::open(path)?;
        let mut header = [0; 24];
        std::io::Read::read_exact(&mut file, &mut header)?;
        let count = header[20..].try_into().map(u32::from_le_bytes);
        Ok(header.starts_with(b"<roblox!")
            && count.is_ok_and(|count| count <= INSTANCES)
            && file.metadata()?.len() <= BYTES)
    };
    read().unwrap_or(false)
}

fn compare_places(
    mut args: ComparePlaceArgs,
    project: Option<&Path>,
    copies: &[(PathBuf, String)],
    held: Option<BTreeSet<String>>,
) -> Result<Compared> {
    let started = std::time::Instant::now();
    if !args.scripts.is_empty() {
        let target = match args.against.take() {
            Some(target) => target,
            None => config::load_project(project, None)?.root,
        };
        let sides = [args.input.as_path(), &target];
        let result = selected_scripts(sides, copies, &args.scripts, args.copy)?;
        return Ok((result, None));
    }
    let mut not_in_git = BTreeMap::new();
    for (copy, name) in copies {
        if !is_studio(name) && copy.is_dir() {
            for (folder, missing) in config::make_missing_folders(copy)? {
                *not_in_git.entry(folder).or_insert(true) &= missing;
            }
        }
    }
    not_in_git.retain(|_, missing| *missing && copies.len() == 2);
    let _listed = crate::system::listing::ListedOnce::begin();
    let database = rbx_reflection_database::get()?;
    for name in &mut args.props {
        let known = super::place_diff::property_names(database);
        if let Ok(known) = super::place_diff::known_name("property", name, known) {
            *name = known;
        }
    }
    let models = [
        is_model(&args.input),
        args.against.as_deref().is_some_and(is_model),
    ];
    let one_model = models[0] != models[1];
    if one_model && args.path.len() != 1 {
        bail!(
            "A model says nothing of where its instance stands. Name the one instance to compare it with: `rbx cmp {}{} --path SERVICE.PATH`",
            args.input.display(),
            (args.against.as_ref()).map_or_else(String::new, |path| format!(" {}", path.display()))
        );
    }
    let folder = args.against.take_if(|path| path.is_dir());
    let project = folder.as_deref().or(project);
    let model_path = match one_model {
        true => {
            // The instance stands in the project or the place beside the model.
            let root = match &args.against {
                _ if args.input.is_dir() => Some(args.input.clone()),
                Some(_) => None,
                None => Some(config::load_project(project, None)?.root),
            };
            if let Some(root) = root {
                let project = ProjectSourceArgs::at(&root);
                crate::bytecode::place_names(&project, &mut args.path, false)?;
            }
            let path = one_path(&args.path[0])?;
            crate::bytecode::target::check_service(&path[0].0)?;
            path
        }
        false => Vec::new(),
    };
    let model_service = (model_path.first()).map(|(name, _)| BTreeSet::from([name.clone()]));
    if !args.full {
        return compare_scripts(&args, project, copies, started);
    }
    let at_once = is_light(&args.input) && args.against.as_deref().is_none_or(is_light);
    // Full comparison already normalizes exact reflection defaults away.
    // Omit them during decoding instead of allocating then dropping them.
    let read = |path: &Path,
                only: Option<&BTreeSet<String>>,
                beside: Option<&Stores>|
     -> Result<RbxWeakDom> {
        let read = std::time::Instant::now();
        let dom = if path.is_dir() {
            let instead = (args.against.as_ref())
                .map(|place| format!("rbx cmp {} {}", place.display(), path.display()));
            project_dom(path, only, instead, beside)?
        } else {
            file_format(path)?.read_for_comparison(path)?
        };
        // The file's bytes and what they unpacked to go back to the system.
        if !at_once {
            crate::daemon::memory::release_between_phases();
        }
        crate::app::output::log_global(
            4,
            format_args!(
                "[renium] place comparison input decoding: {:.1}ms",
                read.elapsed().as_secs_f64() * 1000.0
            ),
        );
        Ok(dom)
    };
    // What each place gives up as it is read; a place read twice gives up
    // the same.
    let internal = Mutex::new(BTreeSet::new());
    let not_serialized = Mutex::new(BTreeMap::new());
    let unsaved_service = Mutex::new([BTreeMap::new(), BTreeMap::new()]);
    let unsaved_instances = AtomicUsize::new(0);
    // A project beside a place file is read as a place file holds it.
    let projects = [args.input.is_dir(), args.against.is_none()];
    let alike = |dom: &mut RbxWeakDom, side: usize| -> Result<()> {
        if projects[side] && !projects[1 - side] {
            let left_out = super::place_diff::project_properties_as_saved(dom)?;
            *not_serialized.lock_recover() = left_out;
            let left_out = super::place_diff::omit_unsaved_project_instances(dom);
            unsaved_instances.store(left_out, Ordering::Relaxed);
            for service in dom.root().children().to_vec() {
                crate::rbx::model::add_engine_containers(dom, service);
            }
        }
        if projects.contains(&true) {
            // An imported project carries the pivot the place gave up.
            let left_out = super::place_diff::omit_unsaved_service_properties(dom)?;
            unsaved_service.lock_recover()[side] = left_out;
        }
        if one_model && models[side] {
            stand_model_at(dom, &model_path)?;
        } else if one_model && !set_apart(dom, &model_path) {
            let place = match &args.against {
                Some(against) if side == 1 => against.display().to_string(),
                None if side == 1 => "the project files".to_string(),
                _ => args.input.display().to_string(),
            };
            bail!("{} is not in {place}", args.path[0]);
        }
        Ok(())
    };
    let (mut result, project_path) = if let Some(against) = &args.against {
        let place = |path: &Path, side: usize| -> Result<RbxWeakDom> {
            let mut dom = read(path, None, None)?;
            alike(&mut dom, side)?;
            internal.lock_recover().extend(
                (dom.root().children().iter())
                    .filter_map(|id| Some(dom.get_by_ref(*id)?.name.clone()))
                    .filter(|name| super::place_diff::is_engine_internal_service(name)),
            );
            Ok(dom)
        };
        let result = super::place_diff::compare(
            &|| place(&args.input, 0),
            &|| place(against, 1),
            model_service.as_ref(),
            &args,
            at_once,
        )?;
        (result, against.clone())
    } else {
        // A sync brings what Studio has into a project that lacks it, but
        // nothing Studio makes itself.
        let of_studio = |(copy, name): &(PathBuf, String)| *copy == args.input && is_studio(name);
        let of_studio = copies.iter().any(of_studio);
        let against_project = |only: Option<BTreeSet<String>>| -> Result<(Value, PathBuf)> {
            let beside_project = args.input.is_dir();
            let place = |stores: &Stores, services: &BTreeSet<String>| -> Result<RbxWeakDom> {
                let mut dom = read(&args.input, only.as_ref(), beside_project.then_some(stores))?;
                if of_studio {
                    crate::rbx::model::add_what_studio_adds(&mut dom, services);
                }
                alike(&mut dom, 0)?;
                Ok(dom)
            };
            let of_project = || -> Result<_> {
                let loaded = config::load_project(project, None)?;
                let projection = config::stage_to_read(&loaded, only.as_ref())?;
                let services = compared_services(&projection, &loaded, &args.input)?;
                Ok((loaded, projection, services))
            };
            // A place that cannot be read is what the command says first.
            let (loaded, projection, mut services) = of_project()
                .or_else(|error| place(&Stores::default(), &BTreeSet::new()).and(Err(error)))?;
            let alone = only.is_some() || !args.input.is_dir();
            let service_set = only.clone().unwrap_or_else(|| {
                let synced = DEFAULT_SYNC_SERVICES.iter().filter(|_| of_studio);
                let synced = synced.map(|service| service.to_string());
                services.iter().cloned().chain(synced).collect()
            });
            services.retain(|service| service_set.contains(service));
            let mut stores = <[Stores; 2]>::default();
            if beside_project {
                let input = config::load_project(Some(&args.input), None)?;
                let input = config::stage_to_read(&input, only.as_ref())?;
                let held = [input.stores(), projection.stores()];
                let asked = only.is_some() && args.words && !args.bounds;
                let asked = asked.then_some(&args.path[..]);
                stores = stores_apart(held, &service_set, asked).unwrap_or_default();
            }
            let result = super::place_diff::compare(
                &|| place(&stores[0], &service_set),
                &|| -> Result<RbxWeakDom> {
                    let services = services.clone();
                    let built = std::time::Instant::now();
                    let mut dom = stores_dom(
                        projection.stores(),
                        services,
                        None,
                        beside_project.then_some(&stores[1]),
                    )?;
                    let saved = std::time::Instant::now();
                    if of_studio {
                        crate::rbx::model::add_what_studio_adds(&mut dom, &service_set);
                    }
                    alike(&mut dom, 1)?;
                    crate::app::output::log_global(
                        4,
                        format_args!(
                            "[renium] place comparison project: built {:.1}ms, as saved {:.1}ms",
                            (saved - built).as_secs_f64() * 1000.0,
                            saved.elapsed().as_secs_f64() * 1000.0
                        ),
                    );
                    if !at_once {
                        crate::daemon::memory::release_between_phases();
                    }
                    Ok(dom)
                },
                (model_service.as_ref()).or(alone.then_some(&service_set)),
                &args,
                at_once,
            )?;
            Ok((result, loaded.path))
        };
        let asked = asked_services(&args.path).filter(|asked| !asked.is_empty());
        let found = match args.input.is_dir() && !args.bounds {
            true => asked
                .map(|asked| against_project(Some(asked)))
                .transpose()?,
            false => None,
        };
        // What came or went may have another service on the other side.
        let settled = |(found, _): &(Value, PathBuf)| {
            ["added", "removed"]
                .iter()
                .all(|key| found[key].as_u64().unwrap_or(0) == 0)
        };
        match found {
            Some(found) if settled(&found) => found,
            _ if held.is_some() => against_project(held)?,
            _ if args.input.is_dir() && !args.bounds => {
                let root = config::load_project(project, None)?.root;
                against_project(services_to_read([&args.input, &root], &args.path)?)?
            }
            _ => against_project(None)?,
        }
    };
    let (internal, not_serialized, unsaved_instances) = (
        internal.into_inner().unwrap_or_default(),
        not_serialized.into_inner().unwrap_or_default(),
        unsaved_instances.into_inner(),
    );
    let [mut unsaved_service, unsaved_after] = unsaved_service.into_inner().unwrap_or_default();
    for (name, count) in unsaved_after {
        *unsaved_service.entry(name).or_default() += count;
    }
    if !not_serialized.is_empty() {
        result["notSerializedProjectProperties"] = json!(not_serialized);
    }
    if !unsaved_service.is_empty() {
        result["unsavedServiceProperties"] = json!(unsaved_service);
    }
    if unsaved_instances > 0 {
        result["unsavedProjectInstances"] = json!(unsaved_instances);
    }
    if !internal.is_empty() {
        result["engineManagedServices"] = json!(internal);
    }
    if !not_in_git.is_empty() {
        result["notInGit"] = json!(not_in_git.keys().collect::<Vec<_>>());
    }
    if args.words {
        let words = compared_in_words(&result, &args, &project_path, copies);
        return Ok((result, Some(words)));
    }
    result["input"] = json!(told(&args.input, copies));
    result["target"] = json!(told(&project_path, copies));
    if !args.path.is_empty() {
        let versions = [&args.source_version, &args.target_version];
        let sides = [&args.input, &project_path].into_iter().zip(versions);
        let sides = sides.map(|(path, version)| {
            let mut side = snapshot_side(path, version.as_deref())?;
            side["path"] = json!(told(path, copies));
            Ok(side)
        });
        result["sides"] = json!(sides.collect::<Result<Vec<_>>>()?);
    }
    result["targetKind"] = json!(if args.against.is_some() {
        "place"
    } else {
        "project"
    });
    Ok((result, None))
}

/// What a comparison of the project in `folder` with the one in `project`
/// says in words.
#[cfg(test)]
pub(crate) fn words_of_folders(folder: &Path, project: &Path, asked: &[&str]) -> Result<String> {
    use clap::Parser as _;
    let folder = folder.to_string_lossy();
    let words = ["cmp", &folder].into_iter().chain(asked.iter().copied());
    let mut args = ComparePlaceArgs::try_parse_from(words)?;
    args.path.extend(
        std::mem::take(&mut args.other)
            .iter()
            .map(|path| path.to_string_lossy().into_owned()),
    );
    (args.words, args.full) = (true, true);
    let (_, words) = compare_places(args, Some(project), &[], None)?;
    words.context("A comparison in words has words")
}

fn corner_text(corner: &Value) -> String {
    let corner = corner.as_array().into_iter().flatten();
    let corner = corner.map(|number| value_text(number, Place::Row));
    corner.collect::<Vec<_>>().join(",")
}

fn compared_in_words(
    result: &Value,
    args: &ComparePlaceArgs,
    target: &Path,
    copies: &[(PathBuf, String)],
) -> String {
    let name = |path: &Path| {
        if let Some((_, name)) = copies.iter().find(|(copy, _)| copy == path) {
            return name.clone();
        }
        let named = path.file_name().unwrap_or(path.as_os_str());
        named.to_string_lossy().into_owned()
    };
    let before = name(&args.input);
    let after = match &args.against {
        Some(against) if name(against) == before => against.display().to_string(),
        Some(against) => name(against),
        None => {
            let folder = target.parent().unwrap_or(target);
            match copies.iter().any(|(copy, _)| copy == folder) {
                true => name(folder),
                false => format!("the project files ({})", name(folder)),
            }
        }
    };
    let sides = super::place_diff_words::Sides {
        before: &before,
        after: &after,
    };
    let limit = (!args.all).then_some(args.limit.get());
    let mut text = super::place_diff_words::text(result, &sides, limit);
    if args.bounds {
        for (key, name) in [("before", before), ("after", after)] {
            let bounds = &result["subtrees"][key]["bounds"];
            text.push_str(&format!("\n{name}: {} parts", bounds["parts"]));
            if !bounds["min"].is_null() {
                let [low, high] = ["min", "max"].map(|key| corner_text(&bounds[key]));
                text.push_str(&format!(" from {low} to {high}"));
            }
        }
    }
    text
}

/// `compare_place` of the scripts alone, which reads of each place nothing
/// but them.
fn compare_scripts(
    args: &ComparePlaceArgs,
    project: Option<&Path>,
    copies: &[(PathBuf, String)],
    started: std::time::Instant,
) -> Result<Compared> {
    let (place, target, project_path, service_set) = if let Some(against) = &args.against {
        let (before, target) = rayon::join(
            || PlaceScripts::of_file(&args.input),
            || PlaceScripts::of_file(against),
        );
        let (before, target) = (before?, target?);
        let services = (before.services.iter().chain(&target.services))
            .filter(|name| !super::place_diff::is_engine_internal_service(name))
            .cloned()
            .collect::<BTreeSet<_>>();
        (before, target, against.clone(), services)
    } else {
        let of_project = || -> Result<_> {
            let loaded = config::load_project(project, None)?;
            let projection = config::stage_to_read(&loaded, None)?;
            let services = compared_services(&projection, &loaded, &args.input)?;
            let service_set = services.iter().cloned().collect::<BTreeSet<_>>();
            let dom = stores_dom(projection.stores(), services, None, None)?;
            Ok((PlaceScripts::of_dom(&dom), loaded.path, service_set))
        };
        // A place that cannot be read is what the command says first.
        let (before, held) = match is_light(&args.input) {
            true => rayon::join(|| PlaceScripts::of_file(&args.input), of_project),
            false => (Ok(PlaceScripts::of_file(&args.input)?), of_project()),
        };
        let (before, (target, path, mut service_set)) = (before?, held?);
        if args.input.is_dir() {
            service_set.extend(before.services.iter().cloned());
        }
        (before, target, path, service_set)
    };
    crate::app::output::log_global(
        4,
        format_args!(
            "[renium] place comparison input decoding: {:.1}ms",
            started.elapsed().as_secs_f64() * 1000.0
        ),
    );
    let project_scripts = target.groups(&service_set);
    let place_scripts = place.groups(&service_set);
    let project_count = project_scripts.values().map(Vec::len).sum::<usize>();
    let place_count = place_scripts.values().map(Vec::len).sum::<usize>();

    let paths = project_scripts
        .keys()
        .chain(place_scripts.keys())
        .cloned()
        .collect::<BTreeSet<_>>();
    let mut matching = 0;
    let mut changed = 0;
    let mut missing_from_place = 0;
    let mut extra_in_place = 0;
    let mut differences = Vec::new();
    let limit = if args.all {
        usize::MAX
    } else {
        args.limit.get()
    };

    let mut record_difference = |difference: Value| {
        if differences.len() < limit {
            differences.push(difference);
        }
    };
    for path in paths {
        let mut project = project_scripts.get(&path).cloned().unwrap_or_default();
        let mut place = place_scripts.get(&path).cloned().unwrap_or_default();
        matching += remove_exact_matches(&mut project, &mut place);

        let mut index = 0;
        while index < project.len() {
            let Some(place_script) = take_same_class(&mut place, &project[index].class_name) else {
                index += 1;
                continue;
            };
            let project_script = project.remove(index);
            changed += 1;
            record_difference(difference_value(
                "sourceChanged",
                &path,
                Some(&project_script),
                Some(&place_script),
            ));
        }

        while !project.is_empty() && !place.is_empty() {
            let project_script = project.remove(0);
            let place_script = place.remove(0);
            changed += 1;
            record_difference(difference_value(
                "classChanged",
                &path,
                Some(&project_script),
                Some(&place_script),
            ));
        }
        for project_script in project {
            missing_from_place += 1;
            record_difference(difference_value(
                "missingFromPlace",
                &path,
                Some(&project_script),
                None,
            ));
        }
        for place_script in place {
            extra_in_place += 1;
            record_difference(difference_value(
                "extraInPlace",
                &path,
                None,
                Some(&place_script),
            ));
        }
    }

    let difference_count = changed + missing_from_place + extra_in_place;
    let mut result = json!({
            "ok": true,
            "matches": difference_count == 0,
            "input": told(&args.input, copies),
            "project": told(&project_path, copies),
            "scope": "scripts",
            "targetKind": if args.against.is_some() { "place" } else { "project" },
            "services": service_set,
            "projectScripts": project_count,
            "placeScripts": place_count,
            "matchingScripts": matching,
            "changed": changed,
            "missingFromPlace": missing_from_place,
            "extraInPlace": extra_in_place,
            "differences": differences,
            "truncated": difference_count > differences.len(),
    });
    crate::app::output::drop_false(&mut result, &["truncated"]);
    Ok((result, None))
}
