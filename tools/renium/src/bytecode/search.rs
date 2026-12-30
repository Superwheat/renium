//! The query language of `rbx f`, `rbx q`, `--where`, `rbx bb` and the
//! editor's Explorer: what a query says and whether an instance matches it.
//! What a query says that no instance could answer is an error that names
//! the nearest form, never an empty result.

use std::borrow::Cow;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use ahash::AHashSet;
use anyhow::{Context, Result, bail, ensure};
use rbx_dom_weak::types::{Color3uint8, TerrainMaterials, VariantType};
use rbx_reflection::DataType;
use regex::{Regex, RegexBuilder};
use serde_json::{Map, Value, json};

use crate::app::output::{compact_text_output, print_json_output};
use crate::bytecode::edit::{
    cframe_with_part, is_whole_place, part_of_property, part_of_value, place_name,
};
use crate::bytecode::explorer::compact_path_string;
use crate::bytecode::target::SEPARATORS;
use crate::bytecode::value_text::{Place, same_number, value_text};
use crate::bytecode::{
    closest_property_names, high_level_split_path, reflected_property_default,
    reflected_property_names, split_inline_ordinals,
};
use crate::cli::SearchArgs;
use crate::editor::paths::StorePaths;
use crate::project::place_diff_values::{ALL_TERRAIN_MATERIALS, decode_material_colors};
use crate::rbx::decode::{is_deprecated_class, rbx_reflection_class_is_a};
use crate::rbx::encode::{
    FONT_FAMILIES, json_to_rbx_brick_color, json_to_rbx_color3, json_to_rbx_font,
    other_content_uri_name, physical_hint, rbx_logical_property_name, rbx_property_descriptor,
    rbx_serialized_property_name_for_logical, saved_property, strip_enum_prefix,
};
use crate::rbx::given::{Reads, given};
use crate::settings::bytecode::blocks::RowReader;
use crate::settings::bytecode::{SettingsBytecode, settings_reference_index};
use crate::settings::equivalence::legacy_property_migration;

pub(crate) const FORMS: &str = "words match names, is:Class, tag:Name, Prop=value, Size.Y>50, * for any text (Text=*Buy*), `and`, `or`, `not`, and quotes around text with spaces (Text=\"Play now\")";

/// What a search reads of an instance of a store or a place file.
pub(crate) trait Searched {
    fn name(&self) -> &str;
    fn folded_name(&self) -> Cow<'_, str> {
        Cow::Owned(folded(self.name()))
    }
    fn class_name(&self) -> &str;
    fn is_service(&self) -> bool;
    /// The names from its service down to it, each with its ordinal among
    /// siblings of that name.
    fn path(&self) -> (Cow<'_, [String]>, Cow<'_, [usize]>);
    /// The value held under exactly this property name, or under one that
    /// differs from it in case; a reference holds the path of its target.
    fn property(&self, name: &str) -> Option<Cow<'_, Value>>;
    fn attribute(&self, name: &str) -> Option<Cow<'_, Value>>;
    fn attribute_names(&self) -> Vec<String>;
    /// Whether a property or an attribute holds the asset `id`.
    fn uses(&self, id: &str) -> bool;
    /// The instance that the reference held under this name leads to, or its
    /// parent.
    fn referred(&self, name: &str) -> Option<Self>
    where
        Self: Sized;
    /// The text of a script, where a search reads it.
    fn source(&self) -> Option<&str> {
        None
    }
}

/// Whether a value names the asset `id`: alone, in an address or in a list.
pub(crate) fn names_asset(value: &Value, id: &str) -> bool {
    match value {
        Value::String(text) => {
            text.contains(id) && text.split(|ch: char| !ch.is_ascii_digit()).any(|n| n == id)
        }
        Value::Number(number) => id.parse().ok() == number.as_f64(),
        Value::Object(object) if !object.contains_key("base64") => {
            object.values().any(|value| names_asset(value, id))
        }
        _ => false,
    }
}

/// The entry of a map under `name`, or under a name that differs in case.
pub(crate) fn entry<'a>(map: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    map.get(name).or_else(|| {
        map.iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    })
}

/// A reference as searches and printed values name it: by its target's path.
pub(crate) fn reference_to(segments: &[String], ordinals: &[usize]) -> Value {
    json!({ "_type": "Ref", "pathSegments": segments, "pathOrdinals": ordinals })
}

/// Whether an instance of a class has the place `rbx bs` gives it as a pivot.
pub(crate) fn is_model(class_name: &str) -> bool {
    matches!(class_name, "Model" | "Actor" | "WorldModel")
}

/// The place `name` of a Model with that pivot.
pub(crate) fn place_of<'a>(pivot: &'a Value, name: &str) -> Option<Cow<'a, Value>> {
    match is_whole_place(name) {
        true => Some(Cow::Borrowed(pivot)),
        false => part_of_value(pivot, name).map(Cow::Owned),
    }
}

/// One instance of a store, whose document holds the values a search reads.
pub(crate) struct StoreInstance<'a> {
    pub(crate) document: &'a SettingsBytecode,
    pub(crate) index: usize,
    pub(crate) paths: &'a StorePaths,
    /// The `folded` names of the document's instances, where they are kept.
    pub(crate) folded_names: Option<&'a [String]>,
    /// The pivot of a Model once `container_pivots` read it, and whether a
    /// search asked for one that it has not.
    pivot: Option<&'a Value>,
    pub(crate) lacks_pivot: Cell<bool>,
}

impl<'a> StoreInstance<'a> {
    pub(crate) fn new(
        document: &'a SettingsBytecode,
        index: usize,
        paths: &'a StorePaths,
        pivot: Option<&'a Value>,
    ) -> Self {
        Self {
            document,
            index,
            paths,
            folded_names: None,
            pivot,
            lacks_pivot: Cell::new(false),
        }
    }

    fn target(&self, object: &Map<String, Value>) -> Option<usize> {
        let instances = &self.document.instances;
        let by_index = object
            .get("instanceIndex")
            .and_then(settings_reference_index);
        by_index.or_else(|| {
            let id = object.get("settingsId")?.as_str()?;
            instances.iter().position(|other| other.settings_id == id)
        })
    }

    fn reference(&self, object: &Map<String, Value>) -> Value {
        if object.contains_key("pathSegments") {
            return Value::Object(object.clone());
        }
        self.target(object).map_or(Value::Null, |target| {
            let path = self.paths.of(self.document, target);
            reference_to(&path.path_segments, &path.path_ordinals)
        })
    }
}

impl Searched for StoreInstance<'_> {
    fn name(&self) -> &str {
        &self.document.instances[self.index].name
    }

    fn folded_name(&self) -> Cow<'_, str> {
        self.folded_names
            .and_then(|names| names.get(self.index))
            .map_or_else(|| Cow::Owned(folded(self.name())), |name| name.into())
    }

    fn class_name(&self) -> &str {
        &self.document.instances[self.index].class_name
    }

    fn is_service(&self) -> bool {
        self.document.instances[self.index].parent_index.is_none()
    }

    fn path(&self) -> (Cow<'_, [String]>, Cow<'_, [usize]>) {
        let path = self.paths.of(self.document, self.index);
        (path.path_segments.into(), path.path_ordinals.into())
    }

    fn property(&self, name: &str) -> Option<Cow<'_, Value>> {
        let instance = &self.document.instances[self.index];
        let Some(value) = entry(&instance.properties, name) else {
            let placed = place_name(name).is_some() && is_model(&instance.class_name);
            let lacks = placed && self.pivot.is_none();
            self.lacks_pivot.set(lacks || self.lacks_pivot.get());
            return place_of(self.pivot.filter(|_| placed)?, name);
        };
        Some(match value.as_object() {
            Some(object) if object.get("_type").and_then(Value::as_str) == Some("Ref") => {
                Cow::Owned(self.reference(object))
            }
            _ => Cow::Borrowed(value),
        })
    }

    fn attribute(&self, name: &str) -> Option<Cow<'_, Value>> {
        entry(&self.document.instances[self.index].attributes, name).map(Cow::Borrowed)
    }

    fn attribute_names(&self) -> Vec<String> {
        let attributes = &self.document.instances[self.index].attributes;
        attributes.keys().cloned().collect()
    }

    fn uses(&self, id: &str) -> bool {
        let instance = &self.document.instances[self.index];
        let mut values = (instance.properties.values()).chain(instance.attributes.values());
        values.any(|value| names_asset(value, id))
    }

    fn referred(&self, name: &str) -> Option<Self> {
        let instance = &self.document.instances[self.index];
        let index = if name.eq_ignore_ascii_case("Parent") {
            instance.parent_index?
        } else {
            let reference = entry(&instance.properties, name)?.as_object()?;
            let service = &self.paths.of(self.document, 0).path_segments[0];
            let elsewhere =
                (reference.get("pathSegments")).is_some_and(|path| path[0] != **service);
            self.target(reference).filter(|_| !elsewhere)?
        };
        Some(Self::new(self.document, index, self.paths, None))
    }
}

/// What a property of a class is read from.
pub(crate) struct ClassProperty {
    /// The name Roblox gives it; `None` for one the class does not have.
    pub(crate) name: Option<&'static str>,
    /// The names it may be held under: as asked for, its own, and those
    /// Studio saves it under.
    held: Vec<String>,
    /// The saved property it is a part of, as Position is of CFrame.
    whole: Option<&'static str>,
    /// The property that says the contrary and is saved in its place, as
    /// Disabled of a script for Enabled.
    contrary: Option<&'static str>,
    /// The class default of it, or of that whole.
    default: Option<Value>,
}

fn negated(value: Cow<'_, Value>) -> Option<Cow<'static, Value>> {
    Some(Cow::Owned(json!(!value.as_bool()?)))
}

impl ClassProperty {
    pub(crate) fn of(class_name: &str, asked: &str) -> Self {
        let database = rbx_reflection_database::get().ok();
        let name =
            database.and_then(|database| rbx_logical_property_name(database, class_name, asked));
        let mut held = vec![asked.to_string()];
        if let (Some(database), Some(name)) = (database, name) {
            held.push(name.to_string());
            if let Some((_, migration)) = legacy_property_migration(database, class_name, name) {
                let names = migration.new_property_names();
                held.extend(names.iter().map(ToString::to_string));
            }
            held.extend(saved_property(class_name, name, Value::Null).map(|(saved, _)| saved));
            held.extend(other_content_uri_name(class_name, name).map(str::to_string));
            held.extend(
                rbx_serialized_property_name_for_logical(database, class_name, name)
                    .map(str::to_string),
            );
        }
        let whole = part_of_property(class_name, asked);
        let is_script =
            || database.is_some_and(|db| rbx_reflection_class_is_a(db, class_name, "BaseScript"));
        let contrary = match asked.to_ascii_lowercase().as_str() {
            "enabled" if is_script() => Some("Disabled"),
            "disabled" if is_script() => Some("Enabled"),
            _ => None,
        };
        let default = |name| {
            let (_, value) = reflected_property_default(class_name, name)?;
            Some(value)
        };
        Self {
            name,
            held,
            whole,
            contrary,
            default: default(whole.unwrap_or(asked))
                .or_else(|| negated(Cow::Owned(default(contrary?)?)).map(Cow::into_owned)),
        }
    }

    /// The names, in lower case, that it is read from.
    pub(crate) fn sources(&self) -> impl Iterator<Item = String> {
        let others = self.whole.into_iter().chain(self.contrary);
        let held = self.held.iter().map(String::as_str);
        held.chain(others).map(str::to_ascii_lowercase)
    }

    /// The entries of a record that hold it, one or, as the four radii of a
    /// CornerRadius, several.
    pub(crate) fn held_in(&self, record: &Map<String, Value>) -> Map<String, Value> {
        let is_held = |name: &String| self.held.iter().any(|held| held.eq_ignore_ascii_case(name));
        let held = record.iter().filter(|(name, _)| is_held(name));
        held.map(|(name, value)| (name.clone(), value.clone()))
            .collect()
    }

    pub(crate) fn held<'a>(
        &self,
        property: impl Fn(&str) -> Option<Cow<'a, Value>>,
    ) -> Option<Cow<'a, Value>> {
        let held = self.held.iter().find_map(|name| property(name));
        held.or_else(|| negated(property(self.contrary?)?))
    }

    /// The value an instance says it has: the one held or its part of a held
    /// whole.
    pub(crate) fn stated<'a>(
        &self,
        property: impl Fn(&str) -> Option<Cow<'a, Value>>,
    ) -> Option<Cow<'a, Value>> {
        self.held(&property).or_else(|| {
            let whole = property(self.whole?)?;
            part_of_value(&whole, &self.held[0]).map(Cow::Owned)
        })
    }

    /// The value an instance has for it: the one stated or the class default.
    pub(crate) fn read<'a>(
        &self,
        property: impl Fn(&str) -> Option<Cow<'a, Value>>,
    ) -> Option<Cow<'a, Value>> {
        self.stated(property).or_else(|| {
            let default = self.default.as_ref()?;
            let value = match self.whole {
                Some(_) => part_of_value(default, &self.held[0])?,
                None => default.clone(),
            };
            Some(Cow::Owned(value))
        })
    }
}

/// A row with the properties and attributes it held.
pub(crate) type HeldValues = (usize, Map<String, Value>, Map<String, Value>);

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum FieldScope {
    Any,
    Property,
    Attribute,
}

/// What `Field::metadata` answers.
const METADATA: [&str; 4] = ["name", "class", "classname", "parent"];

/// A property or an attribute by name, or a part of one (`Size.Y`), as every
/// instance of a search answers for it.
pub(crate) struct Field {
    name: String,
    scope: FieldScope,
    /// Of a name that begins with a reference (`Part0.Anchored`), what is read
    /// of the instance it leads to.
    beyond: Option<Box<Field>>,
    classes: RefCell<HashMap<String, Rc<ClassProperty>>>,
    asked: Cell<bool>,
    answered: Cell<bool>,
    /// Why the first value read has no such part.
    no_part: OnceCell<String>,
    attributes: RefCell<BTreeSet<String>>,
}

impl Field {
    /// `@Name` is an attribute whatever the scope.
    pub(crate) fn new(name: &str, scope: FieldScope) -> Result<Self> {
        let name = name.trim();
        let (name, scope) = match name.strip_prefix('@') {
            Some(attribute) => (attribute, FieldScope::Attribute),
            None => (name, scope),
        };
        if name.is_empty() {
            bail!("A comparison needs the name of a property or attribute, as in Anchored=true");
        }
        if scope != FieldScope::Attribute && name.eq_ignore_ascii_case("Source") {
            bail!(
                "Script source is searched with `rbx sg TEXT`, in a place file with `rbx q PLACE -s TEXT`"
            );
        }
        let beyond = name
            .split_once('.')
            .filter(|(base, _)| scope != FieldScope::Attribute && is_reference(base))
            .map(|(_, name)| Self::new(name, FieldScope::Any).map(Box::new))
            .transpose()?;
        Ok(Self {
            name: name.to_string(),
            scope,
            beyond,
            classes: RefCell::default(),
            asked: Cell::new(false),
            answered: Cell::new(false),
            no_part: OnceCell::new(),
            attributes: RefCell::default(),
        })
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// The property it names, without the part of it.
    pub(crate) fn base(&self) -> &str {
        self.name.split('.').next().unwrap_or(&self.name)
    }

    fn is_of(&self, name: &str) -> bool {
        self.base().eq_ignore_ascii_case(name)
    }

    fn of_class(&self, class_name: &str) -> Rc<ClassProperty> {
        if let Some(property) = self.classes.borrow().get(class_name) {
            return Rc::clone(property);
        }
        let property = Rc::new(ClassProperty::of(class_name, self.base()));
        let mut classes = self.classes.borrow_mut();
        classes.insert(class_name.to_string(), Rc::clone(&property));
        property
    }

    fn referred<Instance: Searched>(&self, instance: &Instance) -> Option<Instance> {
        let property = self.of_class(instance.class_name());
        (property.held.iter()).find_map(|name| instance.referred(name))
    }

    fn metadata(&self, instance: &impl Searched) -> Option<Value> {
        let is = |name| self.is_of(name);
        if is("name") {
            return Some(json!(instance.name()));
        }
        if is("class") || is("classname") {
            return Some(json!(instance.class_name()));
        }
        is("parent").then(|| {
            let (segments, ordinals) = instance.path();
            match segments.len().saturating_sub(1) {
                0 => Value::Null,
                above => reference_to(&segments[..above], &ordinals[..above]),
            }
        })
    }

    pub(crate) fn value<'a>(&self, instance: &'a impl Searched) -> Option<Cow<'a, Value>> {
        self.asked.set(true);
        let of_property = || {
            if self.scope == FieldScope::Attribute {
                return None;
            }
            self.metadata(instance).map(Cow::Owned).or_else(|| {
                self.of_class(instance.class_name())
                    .read(|name| instance.property(name))
            })
        };
        let of_attribute = |name: &str| {
            let read = || instance.attribute(name);
            (self.scope != FieldScope::Property).then(read).flatten()
        };
        let value = match self.name.split_once('.') {
            None => of_property().or_else(|| of_attribute(&self.name)),
            Some((base, parts)) => of_attribute(&self.name).or_else(|| {
                let mut value = of_property().or_else(|| of_attribute(base))?;
                if let Some(beyond) = &self.beyond
                    && (value.is_null() || value["_type"] == "Ref")
                {
                    let Some(target) = self.referred(instance) else {
                        // A reference to nothing is no misspelled name.
                        self.answered.set(true);
                        return None;
                    };
                    let value = beyond.value(&target)?.into_owned();
                    return Some(Cow::Owned(value));
                }
                for name in parts.split('.') {
                    let Some(part) = part_of(&value, name) else {
                        self.no_part
                            .get_or_init(|| without_part(base, &value, name));
                        return None;
                    };
                    value = Cow::Owned(part);
                }
                Some(value)
            }),
        };
        if value.is_some() {
            self.answered.set(true);
        } else if !self.answered.get() && self.scope != FieldScope::Property {
            self.attributes
                .borrow_mut()
                .extend(instance.attribute_names());
        }
        value
    }

    /// The value as `--count-by` names it.
    pub(crate) fn text(&self, instance: &impl Searched) -> Option<String> {
        let value = self.value(instance)?;
        Some(match &*value {
            Value::String(text) => text.clone(),
            value => value_text(value, Place::Line),
        })
    }

    /// Whether an instance holds a value of its own for it.
    fn is_held(&self, instance: &impl Searched) -> bool {
        self.asked.set(true);
        let held = self.scope != FieldScope::Attribute
            && self
                .of_class(instance.class_name())
                .held(|name| instance.property(name))
                .is_some()
            || self.scope != FieldScope::Property && instance.attribute(&self.name).is_some();
        if held {
            self.answered.set(true);
        } else {
            let mut attributes = self.attributes.borrow_mut();
            attributes.extend(instance.attribute_names());
        }
        held
    }

    /// The items of the enum the property is of, or else of the one `value`,
    /// read of an instance of a class, is of; the families of a font.
    fn enum_items(&self, class_name: &str, value: &Value) -> Vec<&'static str> {
        let Ok(database) = rbx_reflection_database::get() else {
            return Vec::new();
        };
        let items = |name| {
            let found = database.enums.get(name).into_iter();
            found.flat_map(|found| found.items.keys().map(|item| &**item))
        };
        if value.get("family").is_some() {
            return FONT_FAMILIES.into_iter().chain(items("Font")).collect();
        }
        let property = (self.of_class(class_name).name)
            .and_then(|name| rbx_property_descriptor(database, class_name, name));
        let name = match property.map(|property| &property.data_type) {
            Some(DataType::Enum(name)) => Some(&**name),
            _ => value["enumType"].as_str().map(strip_enum_prefix),
        };
        name.into_iter().flat_map(items).collect()
    }

    /// What to say of a field none of the instances asked had: nothing where
    /// one had it or none was asked.
    pub(crate) fn missing(&self) -> Option<String> {
        if self.answered.get() || !self.asked.get() {
            return None;
        }
        if let Some(problem) = self.beyond.as_ref().and_then(|beyond| beyond.missing()) {
            return Some(problem);
        }
        if let Some(problem) = self.no_part.get() {
            return Some(problem.clone());
        }
        let attributes = self.attributes.borrow();
        let classes = self.classes.borrow();
        let properties = classes
            .keys()
            .flat_map(|class| reflected_property_names(class));
        let names = attributes.iter().map(String::as_str).chain(properties);
        let mut nearest = closest_property_names(self.base(), names);
        nearest.retain(|name| *name != self.name);
        let kind = match self.scope {
            FieldScope::Attribute => "attribute",
            FieldScope::Property => "property",
            FieldScope::Any => "property or attribute",
        };
        let mut text = format!("No instance here has the {kind} {}", self.name);
        if !nearest.is_empty() {
            text.push_str(&format!("; nearest: {}", nearest.join(", ")));
        } else if self.scope == FieldScope::Attribute && !attributes.is_empty() {
            let some = attributes.iter().take(5).cloned().collect::<Vec<_>>();
            text.push_str(&format!("; attributes here: {}", some.join(", ")));
        }
        Some(text)
    }

    /// Whether some class has a property of this name, so that no instance
    /// having it is an answer and not a mistake.
    fn is_known(&self) -> bool {
        let mut beyond = self.beyond.iter().filter(|beyond| beyond.asked.get());
        self.scope != FieldScope::Attribute
            && self.no_part.get().is_none()
            && known_property(self.base()).is_some()
            && beyond.all(|beyond| beyond.is_known())
    }

    /// Gives the instances this field's reference leads to from `indices` the
    /// stored values it reads of them; `held` keeps what they held before.
    pub(crate) fn give_referred(
        &self,
        document: &mut SettingsBytecode,
        rows: &RowReader,
        paths: &StorePaths,
        indices: &[usize],
        held: &mut Vec<HeldValues>,
    ) -> Result<()> {
        let Some(beyond) = &self.beyond else {
            return Ok(());
        };
        let class_names = document.instances.iter().map(|row| row.class_name.clone());
        let class_names = class_names.collect::<HashSet<_>>();
        let classes = class_names.iter().map(String::as_str).collect();
        let read_by = |field: &Self| {
            let mut names = HashSet::new();
            field.reads(&classes, &mut names);
            move |name: &str| names.contains(&name.to_ascii_lowercase())
        };
        let mut targets = BTreeSet::new();
        rows.walk(document, indices, read_by(self), |document, index| {
            let instance = StoreInstance::new(document, index, paths, None);
            targets.extend(self.referred(&instance).map(|target| target.index));
            true
        })?;
        let targets = Vec::from_iter(targets);
        held.extend(targets.iter().map(|row| {
            let instance = &document.instances[*row];
            let (properties, attributes) = (&instance.properties, &instance.attributes);
            (*row, properties.clone(), attributes.clone())
        }));
        rows.give_all(document, &targets, read_by(beyond))?;
        beyond.give_referred(document, rows, paths, &targets, held)
    }

    fn reads(&self, classes: &HashSet<&str>, names: &mut HashSet<String>) {
        if self.scope != FieldScope::Property {
            names.insert("attributes".to_string());
        }
        if self.scope == FieldScope::Attribute {
            return;
        }
        if METADATA.iter().any(|name| self.is_of(name)) {
            names.insert(self.base().to_ascii_lowercase());
        } else {
            for class_name in classes {
                names.extend(self.of_class(class_name).sources());
            }
        }
        if let Some(beyond) = &self.beyond {
            beyond.reads(classes, names);
        }
    }
}

/// How many matches have each value of the fields `--count-by` names.
pub(crate) struct Counts {
    pub(crate) fields: Vec<Field>,
    held: RefCell<Vec<HashMap<String, usize>>>,
}

impl Counts {
    pub(crate) fn asked(args: &SearchArgs) -> Result<Option<Self>> {
        let fields = (args.count_by.iter())
            .map(|name| Field::new(name, FieldScope::Any))
            .collect::<Result<Vec<_>>>()?;
        let held = RefCell::new(vec![HashMap::new(); fields.len()]);
        Ok((!fields.is_empty()).then_some(Self { fields, held }))
    }

    pub(crate) fn add(&self, instance: &impl Searched) {
        for (field, held) in self.fields.iter().zip(self.held.borrow_mut().iter_mut()) {
            if let Some(text) = field.text(instance) {
                *held.entry(text).or_default() += 1;
            }
        }
    }

    /// Prints them for the matches that were `found`: the most frequent values
    /// first, or as JSON all of them.
    pub(crate) fn print(&self, args: &SearchArgs, pretty: bool, found: bool) -> Result<()> {
        let held = self.held.borrow();
        for (field, _) in (self.fields.iter().zip(&*held)).filter(|(_, held)| held.is_empty()) {
            if let Some(missing) = field.missing().filter(|_| found)
                && (self.fields.len() == 1 || !field.is_known())
            {
                bail!("{missing}");
            }
        }
        if !compact_text_output() {
            let counts = held.iter().map(|held| json!(BTreeMap::from_iter(held)));
            let counts = match self.fields.len() {
                1 => counts.collect::<Value>()[0].take(),
                _ => (self.fields.iter().map(|field| field.name.clone()))
                    .zip(counts)
                    .collect::<Value>(),
            };
            return print_json_output(&counts, pretty);
        }
        let limit = match args.all || args.limit == 0 {
            true => usize::MAX,
            false => args.limit,
        };
        for (field, held) in self.fields.iter().zip(&*held) {
            let mut counts = held.iter().collect::<Vec<_>>();
            counts.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
            println!("{}: {} different", field.name, counts.len());
            for (value, count) in counts.iter().take(limit) {
                println!("{count} {value}");
            }
            if counts.len() > limit {
                println!("{} more; --all or -l N shows more", counts.len() - limit);
            }
        }
        Ok(())
    }
}

/// Whether a class has a reference of this name, or it is the parent.
fn is_reference(name: &str) -> bool {
    let classes = rbx_reflection_database::get().map(|database| &database.classes);
    let mut properties = classes
        .into_iter()
        .flat_map(|classes| classes.values().flat_map(|class| class.properties.iter()));
    name.eq_ignore_ascii_case("Parent")
        || properties.any(|(known, property)| {
            known.eq_ignore_ascii_case(name)
                && matches!(property.data_type, DataType::Value(VariantType::Ref))
        })
}

/// The property of this name, in any case, that some class has.
pub(crate) fn known_property(name: &str) -> Option<&'static str> {
    let classes = rbx_reflection_database::get().ok()?.classes.values();
    let mut names = classes.flat_map(|class| class.properties.keys());
    let found = names.find(|known| known.eq_ignore_ascii_case(name));
    found.map(|name| &**name)
}

/// Why the value of `base` has no part `name`.
pub(crate) fn without_part(base: &str, value: &Value, name: &str) -> String {
    let text = value_text(value, Place::Line);
    let parts = part_names(value).into_iter();
    let parts = parts.map(|part| format!("{base}.{part}"));
    match parts.collect::<Vec<_>>().as_slice() {
        _ if value["_type"] == "PhysicalProperties" && text == "Default" => {
            let hint = physical_hint("Density");
            format!("{base} is {text} and has no {name}{hint}")
        }
        [] => format!("{base} is {text} and has no part {name}"),
        parts => format!(
            "{base} is {text} and has no part {name}; its parts are {}",
            parts.join(", ")
        ),
    }
}

/// The parts `part_of` takes of a value, as they are written after a dot.
fn part_names(value: &Value) -> Vec<String> {
    let Some(object) = value.as_object() else {
        return Vec::new();
    };
    let named = match object.get("_type").and_then(Value::as_str) {
        Some("CFrame") => &["X", "Y", "Z", "Position", "Orientation"][..],
        Some("UDim2") => &["X", "Y"],
        Some("Rect") => &["Min", "Max"],
        Some("MaterialColors") => {
            let materials = ALL_TERRAIN_MATERIALS.iter();
            return materials.map(|material| format!("{material:?}")).collect();
        }
        _ => {
            let keys = object.keys().filter(|key| *key != "_type");
            let capital = |key: &String| key[..1].to_ascii_uppercase() + &key[1..];
            return keys.map(capital).collect();
        }
    };
    named.iter().map(ToString::to_string).collect()
}

/// A part of a value by the name Luau gives it: `Size.Y`, `CFrame.X`,
/// `Position.X.Offset` of a UDim2.
pub(crate) fn part_of(value: &Value, name: &str) -> Option<Value> {
    let object = value.as_object()?;
    let kind = object.get("_type").and_then(Value::as_str);
    let lower = name.to_ascii_lowercase();
    if let Some((half, fields)) = half_of(kind, &lower) {
        let mut part = Map::from_iter([("_type".to_string(), json!(half))]);
        part.extend(fields.map(|(field, key)| (key.to_string(), object[field].clone())));
        return Some(Value::Object(part));
    }
    match (kind, lower.as_str()) {
        (Some("CFrame"), "x" | "y" | "z") => part_of(&part_of_value(value, "Position")?, name),
        (Some("CFrame"), _) => part_of_value(value, name),
        (Some("Color3uint8"), "r" | "g" | "b") => Some(json!(object[&lower].as_f64()? / 255.0)),
        (Some("MaterialColors"), _) => {
            let color = decode_material_colors(value)?.get_color(terrain_material(name)?);
            let [r, g, b] = [color.r, color.g, color.b].map(|channel| f64::from(channel) / 255.0);
            Some(json!({ "_type": "Color3", "r": r, "g": g, "b": b }))
        }
        _ => entry(object, name).cloned(),
    }
}

/// The part of a value that names with dots between them (`x.offset`) lead to,
/// and those names as Luau writes them.
pub(crate) fn part_at(value: &Value, names: &str) -> Option<(String, Value)> {
    let whole = (String::new(), value.clone());
    names.split('.').try_fold(whole, |(path, value), name| {
        let known = part_names(&value).into_iter();
        let known = { known }.find(|known| known.eq_ignore_ascii_case(name))?;
        Some((format!("{path}.{known}"), part_of(&value, &known)?))
    })
}

/// `value` with the part `part_of` reads replaced; None for a value that is
/// set whole.
pub(crate) fn with_part(value: &Value, name: &str, part: Value) -> Option<Value> {
    let mut object = value.as_object()?.clone();
    let kind = object.get("_type").and_then(Value::as_str);
    let lower = name.to_ascii_lowercase();
    if let Some((_, fields)) = half_of(kind, &lower) {
        for (field, key) in fields {
            object.insert(field.to_string(), part.get(key)?.clone());
        }
        return Some(Value::Object(object));
    }
    match (kind, lower.as_str()) {
        (Some("CFrame"), "x" | "y" | "z") => {
            let place = with_part(&part_of_value(value, "Position")?, name, part)?;
            return cframe_with_part(Some(value), "Position", &place).ok();
        }
        (Some("CFrame"), _) => return cframe_with_part(Some(value), name, &part).ok(),
        (Some("MaterialColors"), _) => {
            let channel = |name| Some((part_of(&part, name)?.as_f64()? * 255.0).round() as u8);
            let color = Color3uint8::new(channel("r")?, channel("g")?, channel("b")?);
            let mut colors = decode_material_colors(value)?;
            colors.set_color(terrain_material(name)?, color);
            let bytes = base64::encode(colors.encode());
            object.insert("base64".to_string(), json!(bytes));
        }
        (Some("Color3uint8"), _) => {
            for channel in ["r", "g", "b"] {
                object.insert(channel.to_string(), part_of(value, channel)?);
            }
            object.insert("_type".to_string(), json!("Color3"));
            object.insert(lower, part);
        }
        (Some("EnumItem" | "BrickColor" | "NumberSequence" | "ColorSequence" | "Ref"), _) => {
            return None;
        }
        _ => {
            let mut fields = object.iter_mut().filter(|(field, _)| *field != "_type");
            *fields
                .find(|(field, _)| field.eq_ignore_ascii_case(name))?
                .1 = part;
        }
    }
    Some(Value::Object(object))
}

fn terrain_material(name: &str) -> Option<TerrainMaterials> {
    let mut materials = ALL_TERRAIN_MATERIALS.into_iter();
    materials.find(|material| format!("{material:?}").eq_ignore_ascii_case(name))
}

/// The X or Y of a UDim2 and the Min or Max of a Rect: its type, and the
/// fields it is held in beside the names they have in it.
fn half_of(
    kind: Option<&str>,
    lower: &str,
) -> Option<(&'static str, [(&'static str, &'static str); 2])> {
    Some(match (kind?, lower) {
        ("UDim2", "x" | "width") => ("UDim", [("xScale", "scale"), ("xOffset", "offset")]),
        ("UDim2", "y" | "height") => ("UDim", [("yScale", "scale"), ("yOffset", "offset")]),
        ("Rect", "min") => ("Vector2", [("minX", "x"), ("minY", "y")]),
        ("Rect", "max") => ("Vector2", [("maxX", "x"), ("maxY", "y")]),
        _ => return None,
    })
}

/// The numbers a value is made of, in the order they are written.
fn numbers_of(value: &Value) -> Option<Vec<f64>> {
    const PARTS: [&[&str]; 7] = [
        &["x", "y", "z"],
        &["x", "y"],
        &["scale", "offset"],
        &["xScale", "xOffset", "yScale", "yOffset"],
        &["r", "g", "b"],
        &["min", "max"],
        &["minX", "minY", "maxX", "maxY"],
    ];
    if let Some(items) = value.as_array() {
        return items.iter().map(number).collect();
    }
    let object = value.as_object()?;
    PARTS.iter().find_map(|parts| {
        let numbers = parts.iter().map(|part| number(entry(object, part)?));
        numbers.collect()
    })
}

/// The number a value is, also one a text or a typed value holds.
fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.parse().ok(),
        Value::Object(object) if object.get("_type")? != "EnumItem" => number(object.get("value")?),
        _ => None,
    }
}

/// How well a value fits a query; `Case` is a fit but for the letter case.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Fit {
    No,
    Case,
    Yes,
}

impl From<bool> for Fit {
    fn from(fits: bool) -> Self {
        if fits { Self::Yes } else { Self::No }
    }
}

/// What a query compares with. Outside quotes `*` stands for any text.
pub(crate) struct Wanted {
    text: String,
    quoted: bool,
    color: OnceCell<Option<String>>,
}

impl Wanted {
    fn new(text: String, quoted: bool) -> Self {
        Self {
            text,
            quoted,
            color: OnceCell::new(),
        }
    }

    fn exact(text: &str) -> Self {
        Self::new(text.to_string(), true)
    }

    fn fit(&self, text: &str) -> Fit {
        let same = |wanted: &str, text: &str| match self.quoted {
            true => wanted == text,
            false => fits_pattern(wanted, text),
        };
        if same(&self.text, text) {
            Fit::Yes
        } else if same(&self.text.to_lowercase(), &text.to_lowercase()) {
            Fit::Case
        } else {
            Fit::No
        }
    }

    fn number(&self) -> Option<f64> {
        self.text.parse().ok()
    }

    /// The numbers of `4,1,2`, `[4,1,2]`, `{0,10},{0,20}`,
    /// `Vector3.new(4,1,2)` or `{"x":4,"y":1,"z":2}`.
    fn numbers(&self) -> Option<Vec<f64>> {
        if let Ok(object @ Value::Object(_)) = serde_json::from_str(&self.text) {
            return numbers_of(&object);
        }
        let listed = self
            .text
            .split_once('(')
            .map_or(&*self.text, |(_, list)| list);
        let one = |text: &str| text.trim_matches(|ch| "[]{}() ".contains(ch)).parse().ok();
        listed.split([',', ';']).map(one).collect()
    }

    /// The color of `#ff0000`, `#f00`, `255,0,0`, `Color3.new(1,0,0)` or the
    /// name of a BrickColor, as it prints.
    fn color(&self) -> Option<&str> {
        let read = || {
            let given = Reads::Typed.read(given(&self.text)).ok()?;
            let color = json_to_rbx_color3(&given)
                .or_else(|| Some(json_to_rbx_brick_color(&given)?.to_color3uint8().into()))?;
            let color = json!({ "_type": "Color3", "r": color.r, "g": color.g, "b": color.b });
            Some(value_text(&color, Place::Line))
        };
        self.color.get_or_init(read).as_deref()
    }

    /// Whether `value` means what is wanted, in any form it can be written:
    /// as it prints, as numbers, as a color, as an enum item with or without
    /// its enum, whose names are `items`. `None` where the text is no value of
    /// that kind.
    fn same(&self, value: &Value, items: impl Fn() -> Vec<&'static str>) -> Option<Fit> {
        if let Value::String(text) = value {
            let is_id = !self.text.is_empty() && self.text.bytes().all(|b| b.is_ascii_digit());
            let id = text.rsplit(['/', '=']).next();
            let is_asset = is_id && text.contains("://") && id == Some(self.text.as_str());
            return Some(if is_asset { Fit::Yes } else { self.fit(text) });
        }
        if let Value::Array(items) = value
            && let Some(items) = items.iter().map(Value::as_str).collect::<Option<Vec<_>>>()
        {
            let of_items = items.into_iter().map(|item| self.fit(item)).max();
            return Some(of_items.unwrap_or(Fit::from(self.text == "[]")));
        }
        let printed = value_text(value, Place::Line);
        if self.fit(&printed) != Fit::No {
            return Some(Fit::Yes);
        }
        let wanted = self.text.to_ascii_lowercase();
        let is_nil = matches!(wanted.as_str(), "nil" | "null" | "none");
        if value.is_null() || is_nil {
            return Some(Fit::from(value.is_null() && is_nil));
        }
        if value.is_boolean() {
            return matches!(wanted.as_str(), "true" | "false").then_some(Fit::No);
        }
        if let Some(number) = number(value) {
            return Some(Fit::from(same_number(number, self.number()?)));
        }
        match value.get("_type").and_then(Value::as_str) {
            Some("Ref") => Some(Fit::from(printed.ends_with(&format!(".{}", self.text)))),
            Some("EnumItem") => {
                let item = self.text.rsplit('.').next()?;
                let is_item = |name: &str| name.eq_ignore_ascii_case(item);
                let named = value["name"].as_str().is_some_and(is_item);
                if named || self.number().is_some_and(|number| value["value"] == number) {
                    return Some(Fit::Yes);
                }
                let items = items();
                (items.is_empty() || items.into_iter().any(is_item)).then_some(Fit::No)
            }
            Some("Color3") => Some(Fit::from(self.color()? == printed)),
            _ if value.get("family").is_some() => {
                let family = printed.split(',').next()?;
                if family.eq_ignore_ascii_case(&self.text) {
                    return Some(Fit::Yes);
                }
                // An item of Enum.Font stands for the font it names.
                let (_, named) = saved_property("TextLabel", "FontFace", json!(self.text)).ok()?;
                json_to_rbx_font(&named)?;
                Some(Fit::from(value_text(&named, Place::Line) == printed))
            }
            _ => {
                let (values, wanted) = (numbers_of(value)?, self.numbers()?);
                let same = || values.iter().zip(&wanted).all(|(a, b)| same_number(*a, *b));
                (values.len() == wanted.len()).then(|| Fit::from(same()))
            }
        }
    }
}

/// Whether `text` is `pattern`, in which `*` stands for any text.
fn fits_pattern(pattern: &str, text: &str) -> bool {
    let Some((first, rest)) = pattern.split_once('*') else {
        return pattern == text;
    };
    let (between, last) = rest.rsplit_once('*').unwrap_or(("", rest));
    let Some(mut text) = text
        .strip_prefix(first)
        .and_then(|text| text.strip_suffix(last))
    else {
        return false;
    };
    between.split('*').all(|part| {
        let found = text.find(part);
        text = found.map_or("", |at| &text[at + part.len()..]);
        found.is_some()
    })
}

/// A name as words are looked for in it: without spaces and case.
pub(crate) fn folded(name: &str) -> String {
    name.chars()
        .filter(|ch| !ch.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

#[derive(Clone, Copy, PartialEq)]
enum Operator {
    Held,
    Contains,
    Equal,
    Unequal,
    LessEqual,
    GreaterEqual,
    Less,
    Greater,
}

/// The operators as they are written, the longer ones first.
const OPERATORS: [(&str, Operator); 8] = [
    ("==", Operator::Equal),
    ("!=", Operator::Unequal),
    ("~=", Operator::Unequal),
    ("<=", Operator::LessEqual),
    (">=", Operator::GreaterEqual),
    ("=", Operator::Equal),
    ("<", Operator::Less),
    (">", Operator::Greater),
];

fn operator_at(text: &str) -> Option<(&'static str, Operator)> {
    let mut operators = OPERATORS.into_iter();
    operators.find(|(sign, _)| text.starts_with(sign))
}

pub(crate) struct Comparison {
    field: Field,
    sign: &'static str,
    operator: Operator,
    wanted: Wanted,
    /// Whether a value was of the kind it compares with, what is wrong where
    /// none was, and whether a value was a text.
    understood: Cell<bool>,
    problem: OnceCell<String>,
    on_text: Cell<bool>,
}

impl Comparison {
    fn new(field: Field, sign: &'static str, operator: Operator, wanted: Wanted) -> Result<Self> {
        let compares_numbers = !matches!(
            operator,
            Operator::Held | Operator::Contains | Operator::Equal | Operator::Unequal
        );
        if compares_numbers && wanted.number().is_none() {
            bail!(
                "`{}{sign}{}`: {sign} compares numbers, as in Transparency>0.5",
                field.name,
                wanted.text
            );
        }
        Ok(Self {
            field,
            sign,
            operator,
            wanted,
            understood: Cell::new(false),
            problem: OnceCell::new(),
            on_text: Cell::new(false),
        })
    }

    fn fit(&self, instance: &impl Searched) -> Fit {
        if self.operator == Operator::Held {
            return Fit::from(self.field.is_held(instance));
        }
        let Some(value) = self.field.value(instance) else {
            return Fit::No;
        };
        if value.is_string() {
            self.on_text.set(true);
        }
        let ordered = |fits: fn(f64, f64) -> bool| {
            let numbers = number(&value).zip(self.wanted.number());
            numbers.map(|(value, wanted)| Fit::from(fits(value, wanted)))
        };
        let items = || self.field.enum_items(instance.class_name(), &value);
        let same = || self.wanted.same(&value, items);
        let fit = match self.operator {
            Operator::Equal => same(),
            Operator::Unequal => same().map(|fit| Fit::from(fit != Fit::Yes)),
            Operator::Less => ordered(|value, wanted| value < wanted),
            Operator::Greater => ordered(|value, wanted| value > wanted),
            Operator::LessEqual => ordered(|value, wanted| value <= wanted),
            Operator::GreaterEqual => ordered(|value, wanted| value >= wanted),
            Operator::Contains => {
                let wanted = self.wanted.text.to_lowercase();
                let holds = |text: String| text.to_lowercase().contains(&wanted);
                Some(Fit::from(match &*value {
                    Value::String(text) => holds(text.clone()),
                    value => holds(value_text(value, Place::Line)) || holds(value.to_string()),
                }))
            }
            Operator::Held => None,
        };
        match fit {
            Some(fit) => {
                self.understood.set(true);
                fit
            }
            None => {
                self.problem.get_or_init(|| self.mismatch(&value, items()));
                Fit::No
            }
        }
    }

    fn mismatch(&self, value: &Value, items: Vec<&str>) -> String {
        let (name, wanted) = (&self.field.name, &self.wanted.text);
        let example = value_text(value, Place::Line);
        if matches!(self.operator, Operator::Equal | Operator::Unequal) {
            if !items.is_empty() {
                let nearest = closest_property_names(wanted, items);
                let nearest = match nearest.as_slice() {
                    [] => format!("a value looks like {example}"),
                    nearest => format!("nearest: {}", nearest.join(", ")),
                };
                return format!("{name} has no item {wanted}; {nearest}");
            }
            return format!("{name} cannot be {wanted}; its values look like {example}");
        }
        let sign = self.sign;
        match part_names(value).first() {
            Some(part) => format!(
                "{name} is {example}; compare one part of it, such as {name}.{part}{sign}{wanted}"
            ),
            None => format!("{name} is {example}, and {sign} compares numbers"),
        }
    }

    fn check(&self) -> Result<()> {
        if let Some(problem) = self.problem.get().filter(|_| !self.understood.get()) {
            bail!("{problem}");
        }
        match self.field.missing() {
            Some(missing) if !self.field.is_known() => bail!("{missing}"),
            _ => Ok(()),
        }
    }
}

/// `is:Deprecated`: the instances of the classes Roblox gave up.
const DEPRECATED: &str = "Deprecated";

/// `is:Class`: the instances of a class and of those that inherit from it. A
/// service answers to its own class only, though Workspace is also a Model.
pub(crate) struct Kind {
    class_name: String,
    known: bool,
    classes: RefCell<HashMap<String, bool>>,
    matched: Cell<bool>,
}

impl Kind {
    fn fits(&self, instance: &impl Searched) -> bool {
        let class_name = instance.class_name();
        let kept = self.classes.borrow().get(class_name).copied();
        let inherits = kept.unwrap_or_else(|| {
            let is_a = rbx_reflection_database::get().is_ok_and(|database| {
                match self.class_name == DEPRECATED {
                    true => (database.classes.get(class_name)).is_some_and(is_deprecated_class),
                    false => rbx_reflection_class_is_a(database, class_name, &self.class_name),
                }
            });
            let mut classes = self.classes.borrow_mut();
            classes.insert(class_name.to_string(), is_a);
            is_a
        });
        let fits =
            class_name.eq_ignore_ascii_case(&self.class_name) || inherits && !instance.is_service();
        self.matched.set(self.matched.get() || fits);
        fits
    }

    fn check(&self) -> Result<()> {
        if self.known || self.matched.get() {
            return Ok(());
        }
        let wanted = &self.class_name;
        if wanted.contains([',', '|']) {
            bail!(
                "`is:` takes one class; write {}",
                alternatives("is:", wanted)
            );
        }
        bail!(unknown_class(wanted, |_| true))
    }
}

/// What to say of a class Roblox does not have, with the nearest of the
/// `fitting` ones.
pub(crate) fn unknown_class(
    wanted: &str,
    fitting: impl Fn(&rbx_reflection::ClassDescriptor<'_>) -> bool,
) -> String {
    let classes = rbx_reflection_database::get().map(|database| &database.classes);
    let classes = classes.into_iter().flat_map(|classes| classes.values());
    let names = classes
        .filter(|class| fitting(class))
        .map(|class| class.name);
    let mut nearest = closest_property_names(wanted, names);
    if let [first, ..] = nearest.as_slice()
        && first.eq_ignore_ascii_case(wanted)
    {
        nearest.truncate(1);
    }
    match nearest.as_slice() {
        [] => format!("Roblox has no class {wanted}"),
        _ => format!(
            "Roblox has no class {wanted}; nearest: {}",
            nearest.join(", ")
        ),
    }
}

/// `Door,Window` as the query it is taken for: `Door or Window`.
fn alternatives(prefix: &str, listed: &str) -> String {
    let parts = listed.split([',', '|']).map(str::trim);
    let parts = parts.filter(|part| !part.is_empty()).map(|part| {
        let bare = part.strip_prefix(prefix).unwrap_or(part);
        format!("{prefix}{bare}")
    });
    parts.collect::<Vec<_>>().join(" or ")
}

/// The digits a bare number has at least to be looked for as an asset too.
const SHORTEST_ASSET_ID: usize = 6;

/// A word of a name, or the end of a path (`Lobby.Door`, `*.Door`, `Map.**`).
pub(crate) struct Word {
    text: String,
    quoted: bool,
    /// It is the whole name.
    whole: bool,
    folded: String,
    /// The names of a path with the ordinal each asks for; none for a word
    /// that is no path.
    steps: Vec<(String, Option<usize>)>,
    /// The asset ID it is, which what uses that asset goes by as well.
    asset: Option<String>,
    /// What else the word may have meant, said where nothing matched.
    hint: Option<String>,
    matched: Cell<bool>,
    /// The names it was looked for in until one matched.
    names: RefCell<AHashSet<String>>,
}

impl Word {
    fn whole(name: &str) -> Self {
        Self {
            whole: true,
            ..Self::new(name.to_string(), true)
        }
    }

    fn new(text: String, quoted: bool) -> Self {
        let mut word = Self {
            quoted,
            whole: false,
            folded: folded(&text),
            steps: Vec::new(),
            asset: None,
            hint: None,
            matched: Cell::new(false),
            names: RefCell::default(),
            text,
        };
        if quoted && word.text.contains('*') {
            return word;
        }
        let path = word.text.strip_prefix("game.").unwrap_or(&word.text);
        let (names, ordinals) = split_inline_ordinals(high_level_split_path(path));
        if names.len() > 1 || !ordinals.is_empty() || word.text.contains('*') {
            let ordinals = ordinals.into_iter().map(Some);
            let ordinals = ordinals.chain(std::iter::repeat(None));
            word.steps = names
                .iter()
                .map(|name| folded(name))
                .zip(ordinals)
                .collect();
        }
        let id = word.text.strip_prefix("rbxassetid://");
        let id = id.unwrap_or(&word.text);
        if id.len() >= SHORTEST_ASSET_ID && id.bytes().all(|byte| byte.is_ascii_digit()) {
            word.asset = Some(id.to_string());
        } else if !quoted {
            word.hint = word.other_meaning();
        }
        word
    }

    fn other_meaning(&self) -> Option<String> {
        let text = &self.text;
        if text.contains([',', '|']) && text.chars().any(char::is_alphanumeric) {
            let written = alternatives("", text);
            return Some(format!(
                "`{text}` is one name here; write alternatives as `{written}`"
            ));
        }
        if let Some((name, value)) = text.split_once(':') {
            return Some(format!(
                "`{text}` is not understood: a class is is:{value}, a property {name}={value}, and a name that holds a colon goes in quotes"
            ));
        }
        if text.contains(['|', '&', '~', '^', '$']) {
            return Some(format!("`{text}` is not understood: {FORMS}"));
        }
        let mut classes = rbx_reflection_database::get().ok()?.classes.keys();
        if let Some(class) = classes.find(|name| name.eq_ignore_ascii_case(text)) {
            if super::target::check_service(class).is_ok() {
                return Some(format!(
                    "Nothing in a service is named {class}; `rbx tr {class}` shows the service itself"
                ));
            }
            return Some(format!(
                "Nothing is named {class}; is:{class} finds instances of that class"
            ));
        }
        let property = known_property(text)?;
        Some(format!(
            "Nothing is named {property}; a property is compared with a value, {property}=VALUE"
        ))
    }

    fn fit(&self, instance: &impl Searched) -> Fit {
        let fit = if self.whole {
            Wanted::exact(&self.text).fit(instance.name())
        } else {
            let name = instance.folded_name();
            let used = || self.asset.as_ref().is_some_and(|id| instance.uses(id));
            Fit::from(name.contains(&self.folded) || self.ends_path(&name, instance) || used())
        };
        self.matched.set(self.matched.get() || fit != Fit::No);
        if !self.matched.get() {
            let mut names = self.names.borrow_mut();
            if !names.contains(instance.name()) {
                names.insert(instance.name().to_string());
            }
        }
        fit
    }

    /// The properties of `classes` that can hold an asset.
    fn reads(&self, classes: &HashSet<&str>, names: &mut HashSet<String>) {
        let database = rbx_reflection_database::get().ok();
        let Some(database) = database.filter(|_| self.asset.is_some()) else {
            return;
        };
        names.insert("attributes".to_string());
        for class in classes.iter().filter_map(|name| database.classes.get(name)) {
            let held = database.superclasses_iter(class);
            let held = held.flat_map(|class| class.properties.values());
            let held = held.filter(|property| {
                use rbx_dom_weak::types::VariantType::{
                    Content, ContentId, Float64, Font, Int64, String,
                };
                let holds = [Content, ContentId, Float64, Font, Int64, String];
                matches!(property.data_type, DataType::Value(kind) if holds.contains(&kind))
            });
            names.extend(held.map(|property| property.name.to_ascii_lowercase()));
        }
    }

    /// The names nearest to the word, or to the last name of a path.
    fn nearest(&self) -> Vec<String> {
        let last = self.text.rsplit(SEPARATORS).next().unwrap_or(&self.text);
        let names = self.names.borrow();
        closest_property_names(last, names.iter().map(String::as_str))
    }

    fn ends_path(&self, name: &str, instance: &impl Searched) -> bool {
        let Some((last, _)) = self.steps.last() else {
            return false;
        };
        if last != "**" && !fits_pattern(last, name) {
            return false;
        }
        let (segments, ordinals) = instance.path();
        let path = segments.iter().map(|name| folded(name)).collect::<Vec<_>>();
        (0..path.len()).any(|start| {
            let mut at = start;
            for (step, ordinal) in &self.steps {
                if step == "**" {
                    return true;
                }
                let fits = path.get(at).is_some_and(|name| fits_pattern(step, name));
                if !fits || ordinal.is_some_and(|wanted| ordinals.get(at) != Some(&wanted)) {
                    return false;
                }
                at += 1;
            }
            at == path.len()
        })
    }
}

/// Whether a query is one path whose names hold spaces (`Old Town.Shop`) and
/// not several conditions.
fn is_spaced_path(text: &str) -> bool {
    let is_joint = |word: &str| ["and", "or", "not"].contains(&word.to_ascii_lowercase().as_str());
    text.contains(' ')
        && text.contains(SEPARATORS)
        && !text.contains(|ch| "=<>:@\"'()!|,".contains(ch))
        && !text.split_whitespace().any(is_joint)
}

/// A text that scripts hold, and the same in any letter case.
pub(crate) struct SourceText {
    text: String,
    any_case: Regex,
}

/// One condition on an instance.
pub(crate) enum Test {
    All(Vec<Test>),
    Any(Vec<Test>),
    Not(Box<Test>),
    Word(Word),
    Kind(Kind),
    Source(SourceText),
    Compare(Comparison),
}

impl Test {
    /// A whole query; `None` for a blank one.
    pub(crate) fn query(text: &str) -> Result<Option<Self>> {
        let text = text.trim();
        if is_spaced_path(text) {
            return Ok(Some(Self::Word(Word::new(text.to_string(), false))));
        }
        let mut parser = Parser(text);
        if parser.0.is_empty() {
            return Ok(None);
        }
        let test = parser.alternatives()?;
        if !parser.0.is_empty() {
            bail!("`{}` closes a parenthesis that was not opened", parser.0);
        }
        Ok(Some(test))
    }

    /// Whether it says where to search beside other conditions: a path, and
    /// `beside_name`, a whole name that a second one cannot fit too, a name.
    pub(crate) fn is_place(&self, beside_name: bool) -> bool {
        match self {
            Self::Word(word) => {
                (word.steps.len() > 1 && !word.quoted || beside_name) && !word.text.contains('*')
            }
            _ => beside_name && self.is_words(),
        }
    }

    /// Whether it is words alone, which one name with spaces is as well.
    pub(crate) fn is_words(&self) -> bool {
        match self {
            Self::Word(_) => true,
            Self::All(tests) => tests.iter().all(Self::is_words),
            _ => false,
        }
    }

    /// The instances named exactly `name`.
    pub(crate) fn named(name: &str) -> Self {
        Self::Word(Word::whole(name))
    }

    pub(crate) fn kind(class_name: &str) -> Self {
        let known = rbx_reflection_database::get().ok().and_then(|database| {
            let classes = database.classes.keys().map(|name| &**name);
            let mut classes = classes.chain([DEPRECATED]);
            classes.find(|name| name.eq_ignore_ascii_case(class_name))
        });
        Self::Kind(Kind {
            class_name: known.unwrap_or(class_name).to_string(),
            known: known.is_some(),
            classes: RefCell::default(),
            matched: Cell::new(false),
        })
    }

    pub(crate) fn tagged(tag: &str) -> Result<Self> {
        Self::with_tag(Wanted::exact(tag))
    }

    fn with_tag(tag: Wanted) -> Result<Self> {
        let tags = Field::new("Tags", FieldScope::Property)?;
        Comparison::new(tags, "=", Operator::Equal, tag).map(Self::Compare)
    }

    /// The scripts of a place file that hold `text`.
    pub(crate) fn in_source(text: &str) -> Result<Self> {
        let any_case = RegexBuilder::new(&regex::escape(text))
            .case_insensitive(true)
            .build()?;
        let text = text.to_string();
        Ok(Self::Source(SourceText { text, any_case }))
    }

    /// What the options of `rbx f` and `rbx q` ask; one given several times is
    /// met by any of its values where an instance has one of them alone.
    pub(crate) fn asked(args: &SearchArgs) -> Result<Vec<Self>> {
        let mut tests = Vec::new();
        if let Some(query) = &args.matching {
            let query = Self::query(query)?;
            tests.push(query.with_context(|| format!("--where needs a query: {FORMS}"))?);
        }
        let named = |name: &str| Ok(Self::named(name));
        let kind = |class: &str| Ok(Self::kind(class));
        tests.extend(Self::any_of(&args.name, named)?);
        tests.extend(Self::any_of(&args.class_name, kind)?);
        tests.extend(Self::any_of(&args.tag, Self::tagged)?);
        for property in &args.properties {
            tests.push(Self::compared(property, FieldScope::Property)?);
        }
        for attribute in &args.attributes {
            tests.push(Self::compared(attribute, FieldScope::Attribute)?);
        }
        let containing = args.contains.as_deref().map(Self::containing);
        tests.extend(containing.transpose()?);
        Ok(tests)
    }

    pub(crate) fn any_of(
        values: &[String],
        test: impl Fn(&str) -> Result<Self>,
    ) -> Result<Option<Self>> {
        let values = values.iter().filter(|value| !value.trim().is_empty());
        let tests = values
            .map(|value| test(value))
            .collect::<Result<Vec<_>>>()?;
        Ok((!tests.is_empty()).then_some(Self::Any(tests)))
    }

    /// An option that compares, `NAME=VALUE` or with another operator, its
    /// value up to the end; a name alone asks for a value of its own.
    pub(crate) fn compared(text: &str, scope: FieldScope) -> Result<Self> {
        let mut parser = Parser(text.trim());
        let (name, _) = parser.word()?;
        let field = Field::new(&name, scope)?;
        let Some((sign, operator)) = parser.operator() else {
            if !parser.0.is_empty() {
                bail!("`{text}` is not NAME=VALUE");
            }
            return Comparison::new(field, "", Operator::Held, Wanted::exact(""))
                .map(Self::Compare);
        };
        let rest = parser.0;
        let quoted = rest.len() > 1 && rest.starts_with(['"', '\'']) && rest.ends_with(&rest[..1]);
        let wanted = match quoted {
            true => Wanted::exact(&parser.quoted()?),
            false => Wanted::new(rest.to_string(), false),
        };
        Comparison::new(field, sign, operator, wanted).map(Self::Compare)
    }

    /// `FIELD=TEXT` where the text is anywhere in the value, in any case.
    pub(crate) fn containing(text: &str) -> Result<Self> {
        let (field, wanted) = text
            .split_once('=')
            .context("Use `rbx f --contains Text=Shop`")?;
        let field = Field::new(field, FieldScope::Any)?;
        let wanted = Wanted::exact(wanted);
        Comparison::new(field, "=", Operator::Contains, wanted).map(Self::Compare)
    }

    fn fit(&self, instance: &impl Searched) -> Fit {
        match self {
            Self::All(tests) => {
                let mut worst = Fit::Yes;
                for test in tests {
                    worst = worst.min(test.fit(instance));
                    if worst == Fit::No {
                        break;
                    }
                }
                worst
            }
            Self::Any(tests) => {
                let mut best = Fit::No;
                for test in tests {
                    best = best.max(test.fit(instance));
                    if best == Fit::Yes {
                        break;
                    }
                }
                best
            }
            Self::Not(test) => Fit::from(test.fit(instance) != Fit::Yes),
            Self::Word(word) => word.fit(instance),
            Self::Kind(kind) => Fit::from(kind.fits(instance)),
            Self::Source(wanted) => match instance.source() {
                Some(text) if text.contains(&wanted.text) => Fit::Yes,
                Some(text) if wanted.any_case.is_match(text) => Fit::Case,
                _ => Fit::No,
            },
            Self::Compare(comparison) => comparison.fit(instance),
        }
    }

    /// The words that all have to match.
    fn words(&self) -> Vec<&Word> {
        match self {
            Self::All(tests) => tests.iter().flat_map(Self::words).collect(),
            Self::Any(tests) if tests.len() == 1 => tests[0].words(),
            Self::Word(word) => vec![word],
            _ => Vec::new(),
        }
    }

    fn fields(&self) -> Vec<&Field> {
        match self {
            Self::All(tests) | Self::Any(tests) => tests.iter().flat_map(Self::fields).collect(),
            Self::Not(test) => test.fields(),
            Self::Compare(comparison) => vec![&comparison.field],
            _ => Vec::new(),
        }
    }

    fn reads(&self, classes: &HashSet<&str>, names: &mut HashSet<String>) {
        match self {
            Self::All(tests) | Self::Any(tests) => {
                tests.iter().for_each(|test| test.reads(classes, names));
            }
            Self::Not(test) => test.reads(classes, names),
            Self::Compare(comparison) => comparison.field.reads(classes, names),
            Self::Word(word) => word.reads(classes, names),
            Self::Source(_) => {
                names.insert("source".to_string());
            }
            Self::Kind(_) => {}
        }
    }

    /// What of it was not understood; where nothing was `found`, also what
    /// it may have meant.
    fn check(&self, found: bool) -> Result<()> {
        match self {
            Self::All(tests) => {
                for pair in tests.windows(2).filter(|_| !found) {
                    if let [Self::Compare(comparison), Self::Word(word)] = pair
                        && comparison.on_text.get()
                        && !comparison.wanted.quoted
                    {
                        let (name, sign) = (&comparison.field.name, comparison.sign);
                        bail!(
                            "Nothing matches: `{}` is looked for in names here; a value with a space goes in quotes: {name}{sign}\"{} {}\"",
                            word.text,
                            comparison.wanted.text,
                            word.text
                        );
                    }
                }
                tests.iter().try_for_each(|test| test.check(found))
            }
            Self::Any(tests) => tests.iter().try_for_each(|test| test.check(found)),
            // `not Anchored` finds everything where nothing goes by the word.
            Self::Not(test) => test.check(found && !matches!(**test, Self::Word(_))),
            Self::Word(word) => match &word.hint {
                Some(hint) if !found && !word.matched.get() => bail!("{hint}"),
                _ => Ok(()),
            },
            Self::Kind(kind) => kind.check(),
            Self::Compare(comparison) => comparison.check(),
            Self::Source(_) => Ok(()),
        }
    }

    /// The property it compares that no instance asked for it has.
    fn unheld(&self) -> Option<String> {
        match self {
            Self::All(tests) | Self::Any(tests) => tests.iter().find_map(Self::unheld),
            Self::Compare(comparison) => comparison.field.missing(),
            _ => None,
        }
    }
}

/// What is left to read of a query.
struct Parser<'a>(&'a str);

impl Parser<'_> {
    fn alternatives(&mut self) -> Result<Test> {
        let mut tests = vec![self.conditions()?];
        while self.keyword("or") {
            tests.push(self.conditions()?);
        }
        Ok(match tests.len() {
            1 => tests.remove(0),
            _ => Test::Any(tests),
        })
    }

    fn conditions(&mut self) -> Result<Test> {
        let mut tests = vec![self.condition()?];
        loop {
            let joined = self.keyword("and");
            if !joined && (self.0.is_empty() || self.0.starts_with(')') || self.at("or")) {
                break;
            }
            tests.push(self.condition()?);
        }
        Ok(match tests.len() {
            1 => tests.remove(0),
            _ => Test::All(tests),
        })
    }

    fn condition(&mut self) -> Result<Test> {
        if self.keyword("not") || self.take("!") {
            return Ok(Test::Not(Box::new(self.condition()?)));
        }
        if self.take("(") {
            let test = self.alternatives()?;
            if !self.take(")") {
                bail!(
                    "A parenthesis of the query is not closed; a name that holds one goes in quotes"
                );
            }
            return Ok(test);
        }
        if self.0.is_empty() || self.at("or") || self.at("and") {
            bail!("The query ends where a condition should follow: {FORMS}");
        }
        for (prefix, name) in [
            ("is:", "a class"),
            ("class:", "a class"),
            ("tag:", "a tag"),
            ("name:", "a name"),
        ] {
            if self.take(prefix) {
                let wanted = self.value(|| format!("{prefix} needs {name}"))?;
                return Ok(match prefix {
                    "tag:" => Test::with_tag(wanted)?,
                    "name:" => Test::Word(Word::new(wanted.text, wanted.quoted)),
                    _ => Test::kind(&wanted.text),
                });
            }
        }
        let (word, quoted) = self.word()?;
        if let Some((sign, operator)) = self.operator() {
            let wanted = self.value(|| {
                format!("{word}{sign} needs a value; an empty text is {word}{sign}\"\"")
            })?;
            let field = Field::new(&word, FieldScope::Any)?;
            return Comparison::new(field, sign, operator, wanted).map(Test::Compare);
        }
        if word.starts_with('@') && !quoted {
            return Test::compared(&word, FieldScope::Attribute);
        }
        Ok(Test::Word(Word::new(word, quoted)))
    }

    /// Whether the word `word` comes next.
    fn at(&self, word: &str) -> bool {
        let next = self.0.get(..word.len());
        next.is_some_and(|next| next.eq_ignore_ascii_case(word))
            && self.0[word.len()..].starts_with(|ch: char| ch.is_whitespace() || ch == '(')
            || self.0.eq_ignore_ascii_case(word)
    }

    fn keyword(&mut self, word: &str) -> bool {
        let found = self.at(word) && self.0.len() > word.len();
        if found {
            self.0 = self.0[word.len()..].trim_start();
        }
        found
    }

    fn take(&mut self, text: &str) -> bool {
        let next = self.0.get(..text.len());
        let found = next.is_some_and(|next| next.eq_ignore_ascii_case(text));
        if found {
            self.0 = self.0[text.len()..].trim_start();
        }
        found
    }

    fn operator(&mut self) -> Option<(&'static str, Operator)> {
        let (sign, operator) = operator_at(self.0)?;
        self.take(sign);
        Some((sign, operator))
    }

    /// The next text up to a space, a closing parenthesis or what `ends`
    /// says, none of which ends it inside brackets.
    fn until(&mut self, ends: impl Fn(&str) -> bool) -> String {
        let mut depth = 0usize;
        let end = self.0.char_indices().find(|(at, ch)| {
            if depth == 0 && (ch.is_whitespace() || *ch == ')' || ends(&self.0[*at..])) {
                return true;
            }
            match ch {
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth = depth.saturating_sub(1),
                _ => {}
            }
            false
        });
        let (text, rest) = self.0.split_at(end.map_or(self.0.len(), |(at, _)| at));
        self.0 = rest.trim_start();
        text.to_string()
    }

    /// A name, and whether it was in quotes.
    fn word(&mut self) -> Result<(String, bool)> {
        if self.0.starts_with(['"', '\'']) {
            return Ok((self.quoted()?, true));
        }
        Ok((self.until(|rest| operator_at(rest).is_some()), false))
    }

    fn value(&mut self, missing: impl FnOnce() -> String) -> Result<Wanted> {
        if self.0.starts_with(['"', '\'']) {
            return self.quoted().map(|text| Wanted::exact(&text));
        }
        let text = self.until(|_| false);
        ensure!(!text.is_empty(), missing());
        Ok(Wanted::new(text, false))
    }

    /// The text between two quotes, `\"` and `\n` read as in JSON between
    /// double ones.
    fn quoted(&mut self) -> Result<String> {
        let quote = &self.0[..1];
        let mut escaped = false;
        let end = self.0[1..].char_indices().find(|(_, ch)| {
            let ends = !escaped && quote.starts_with(*ch);
            escaped = !escaped && *ch == '\\' && quote == "\"";
            ends
        });
        let (end, _) = end.with_context(|| format!("`{}` has no closing quote", self.0))?;
        let (text, rest) = self.0.split_at(end + 2);
        self.0 = rest.trim_start();
        Ok(serde_json::from_str(text).unwrap_or_else(|_| text[1..=end].to_string()))
    }
}

/// A search of one or more stores: the conditions an instance has to meet,
/// and what the instances told about them.
pub(crate) struct Search {
    test: Test,
    /// The instances that match but for the letter case: how many, and the
    /// first few.
    near: Cell<usize>,
    near_paths: RefCell<Vec<String>>,
    /// Whether those match as well.
    any_case: Cell<bool>,
}

impl Search {
    /// Every one of `tests` has to hold.
    pub(crate) fn new(tests: Vec<Test>) -> Self {
        Self {
            test: Test::All(tests),
            near: Cell::new(0),
            near_paths: RefCell::default(),
            any_case: Cell::new(false),
        }
    }

    pub(crate) fn matches(&self, instance: &impl Searched) -> bool {
        let fit = self.test.fit(instance);
        if fit == Fit::Case {
            self.near.set(self.near.get() + 1);
            let mut paths = self.near_paths.borrow_mut();
            if paths.len() < 3 {
                let (segments, ordinals) = instance.path();
                let path = compact_path_string(&segments, Some(&ordinals));
                paths.push(path.unwrap_or_else(|| instance.name().to_string()));
            }
        }
        fit == Fit::Yes || fit == Fit::Case && self.any_case.get()
    }

    /// Whether nothing was `found` but for what differs in letter case alone,
    /// which matches too when the search is run again.
    pub(crate) fn widens(&self, found: bool) -> bool {
        let widens = !found && self.near.get() > 0;
        self.any_case.set(widens || self.any_case.get());
        widens
    }

    /// What to say of matches that differ in letter case.
    pub(crate) fn case_note(&self) -> Option<&'static str> {
        let note = "nothing matches in this letter case; shown is what does in another";
        self.any_case.get().then_some(note)
    }

    /// The stored properties a match reads of the classes of `document`, in
    /// lower case and with `attributes` for the attributes; `counted` is read
    /// beside them. `None` where it reads none.
    pub(crate) fn reads(
        &self,
        document: &SettingsBytecode,
        counted: &[Field],
    ) -> Option<HashSet<String>> {
        let classes = document.instances.iter().map(|row| row.class_name.as_str());
        let names = self.reads_of(&classes.collect(), counted);
        (!names.is_empty()).then_some(names)
    }

    /// `reads` of these classes.
    pub(crate) fn reads_of(&self, classes: &HashSet<&str>, counted: &[Field]) -> HashSet<String> {
        let mut names = HashSet::new();
        self.test.reads(classes, &mut names);
        for field in counted {
            field.reads(classes, &mut names);
        }
        names
    }

    /// Of what the search and `counted` read, the fields that begin with a
    /// reference.
    pub(crate) fn beyond<'a>(&'a self, counted: &'a [Field]) -> Vec<&'a Field> {
        let mut fields = self.test.fields();
        fields.extend(counted);
        fields.retain(|field| field.beyond.is_some());
        fields
    }

    /// Where nothing matched: the property that nothing here has, the names
    /// nearest to a word that nothing goes by, or that several words are looked
    /// for in one name.
    pub(crate) fn hint(&self) -> Option<String> {
        if let Some(unheld) = self.test.unheld() {
            return Some(unheld);
        }
        let words = self.test.words();
        let first = words.first()?;
        if let Some(id) = first.asset.as_ref().filter(|_| !first.matched.get()) {
            return Some(format!(
                "no name, property or attribute holds {id}; `rbx sg {id}` searches the scripts, in a place file `rbx q PLACE -s {id}`"
            ));
        }
        if !first.matched.get() {
            let nearest = first.nearest();
            return (!nearest.is_empty()).then(|| format!("nearest names: {}", nearest.join(", ")));
        }
        let words = words.iter().map(|word| word.text.as_str());
        let words = words.collect::<Vec<_>>();
        (words.len() > 1).then(|| {
            format!(
                "one name has to match every word; `{}` finds each",
                words.join(" or ")
            )
        })
    }

    /// After the last instance: an error for what the query asked and no
    /// instance could answer, and where nothing was `found` for what differs
    /// in case alone or may have been meant another way.
    pub(crate) fn check(&self, found: bool) -> Result<()> {
        self.test.check(found)?;
        let near = self.near.get();
        if !found && near > 0 {
            let paths = self.near_paths.borrow().join(", ");
            let more = if near > 3 { ", ..." } else { "" };
            bail!("Nothing matches in this letter case; {near} in another: {paths}{more}");
        }
        Ok(())
    }
}
