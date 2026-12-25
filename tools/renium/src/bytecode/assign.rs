//! `NAME=VALUE` on one instance, as `rbx bs`, `rbx ba` and a batch read it: a
//! property, `@NAME` for an attribute, or a part of the value of either
//! (`Position.Y`, `@Home.X`, `Size.X.Scale`). `NAME+=VALUE`, `-=`, `*=` and
//! `/=` change the value it has.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use rbx_dom_weak::types::VariantType;
use rbx_reflection::DataType;
use serde_json::{Value, json};

use crate::bytecode::edit::{
    ReadBack, cframe_with_part, container_place, ensure_creatable_class, is_whole_place,
    move_container, part_of_property, part_of_value, place_name, places_container,
};
use crate::bytecode::search::{ClassProperty, entry, part_of, with_part, without_part};
use crate::bytecode::value_text::{Place, value_text};
use crate::bytecode::{
    closest_property_names, fold_derived_property, instance_paths, names_property,
    reflected_property_names, stored_property_edit,
};
use crate::editor::document::is_protected_engine_container;
use crate::editor::paths::StorePaths;
use crate::editor::review::is_engine_managed_editor_property;
use crate::editor::sync::is_lua_source_class;
use crate::editor::types::EditedValues;
use crate::project::package_links::LinkCFrame;
use crate::rbx::decode::{json_number_f64, rbx_reflection_class_is_a};
use crate::rbx::encode::{
    guessed_type, json_numbers, physical_hint, rbx_logical_property_name, rbx_property_descriptor,
    typed_like, typed_store_property_value,
};
use crate::rbx::given::{Reads, given_text};
use crate::settings::bytecode::blocks::Cut;
use crate::settings::bytecode::{SettingsBytecode, SettingsBytecodeInstance};
use crate::settings::instance::PropertyScope;

/// What an assignment changes. The caller stores the value, which may name
/// another instance.
pub(crate) enum Assigned {
    /// The place given to a Model or a Folder.
    Moved {
        place: &'static str,
        /// Its pivot from then on.
        pivot: Value,
        /// How many parts moved.
        parts: usize,
        /// It and every instance that holds a new place.
        rows: Vec<usize>,
    },
    Value {
        /// The property or attribute named, without the part of its value.
        named: String,
        /// The name the value is stored under.
        stored: String,
        /// The name an open place is asked for it by.
        live: String,
        value: Value,
        scope: PropertyScope,
        /// The other properties it changed or removed along with it.
        others: Vec<String>,
        /// The store has the property under another name than the one given.
        renamed: bool,
        /// The type a new attribute got where its text could mean another.
        guessed: Option<String>,
    },
}

/// What an edit gave the instances of a store: the values its push sends, and
/// what is read back of them. An edit without a push notes nothing.
#[derive(Default)]
pub(crate) struct Edits {
    pushed: bool,
    /// The sets of names that instances share, and the one of each by its id.
    sets: Vec<BTreeSet<String>>,
    ids: HashMap<String, usize>,
    pub(crate) read: ReadBack,
    /// The store as the edit wrote it, the edited instances with their values.
    pub(crate) document: SettingsBytecode,
}

impl Edits {
    pub(crate) fn new(pushed: bool) -> Self {
        Self {
            pushed,
            ..Self::default()
        }
    }

    /// Keeps `document`, the store as the edit wrote it, for the push. Without
    /// one it is freed on a worker.
    pub(crate) fn keep_document(&mut self, document: SettingsBytecode) {
        match self.pushed {
            true => self.document = document,
            false => rayon::spawn(move || drop(document)),
        }
    }

    /// Notes that an edit changed the values `names` of the instance `id`.
    pub(crate) fn note(&mut self, id: &str, names: impl IntoIterator<Item = String>) {
        if !self.pushed {
            return;
        }
        let held = self.ids.get(id).map(|set| self.sets[*set].clone());
        let mut set = held.unwrap_or_default();
        set.extend(names);
        let same = self.sets.iter().position(|held| *held == set);
        let at = same.unwrap_or(self.sets.len());
        if same.is_none() {
            self.sets.push(set);
        }
        self.ids.insert(id.to_string(), at);
    }

    /// Notes what lost what it referred to as the store was written, and gives
    /// those instances of `document` their values.
    pub(crate) fn note_cut(&mut self, document: &mut SettingsBytecode, cut: Vec<Cut>) {
        for (row, held, names) in cut {
            self.note(&held.settings_id, names);
            document.instances[row] = held;
        }
    }

    /// Notes the value `stored` that `assign` gave the instance `id` and the
    /// `others` it changed with it.
    pub(crate) fn note_value(
        &mut self,
        id: &str,
        (stored, live): (&str, &str),
        others: Vec<String>,
        scope: PropertyScope,
    ) {
        let attribute = scope == PropertyScope::Attribute;
        let name = format!("{}{stored}", if attribute { "@" } else { "" });
        self.note(id, others.into_iter().chain([name]));
        self.read.add(live, attribute);
    }

    /// Notes that the Model or Folder at `container` got the place `place` and
    /// so the pivot `pivot`, which gave the parts and models at `rows` new
    /// places. One without a place of its own is noted too, for the push to
    /// see whether Studio has it.
    pub(crate) fn note_place(
        &mut self,
        document: &SettingsBytecode,
        container: usize,
        (place, pivot): (&str, &Value),
        rows: &[usize],
    ) {
        if !self.pushed {
            return;
        }
        for instance in rows.iter().map(|row| &document.instances[*row]) {
            // One placed before has gone along with this one since.
            self.read.places.remove(&instance.settings_id);
            let held = ["CFrame", "WorldPivot"].into_iter();
            let held = held.filter(|name| instance.properties.contains_key(*name));
            self.note(&instance.settings_id, held.map(str::to_string));
        }
        self.read.add(place, false);
        let id = document.instances[container].settings_id.clone();
        self.read.places.insert(id, pivot.clone());
    }

    /// Notes what this has of the instance `id` in `others`, where it is `now`.
    pub(crate) fn give(&mut self, id: &str, others: &mut Self, now: &str) {
        if let Some(set) = self.ids.remove(id) {
            others.note(now, self.sets[set].iter().cloned());
        }
    }

    /// Forgets the instances whose ids are not among `left`.
    pub(crate) fn keep(&mut self, left: &HashSet<&str>) {
        self.ids.retain(|id, _| left.contains(id.as_str()));
    }

    /// The noted values, and what is read back of them.
    pub(crate) fn split(self) -> (Vec<EditedValues>, ReadBack) {
        let mut ids = vec![Vec::new(); self.sets.len()];
        for (id, set) in self.ids {
            ids[set].push(id);
        }
        let alike = self.sets.into_iter().zip(ids);
        let mut edited = (alike.filter(|(_, ids)| !ids.is_empty()))
            .map(|(names, mut ids)| {
                ids.sort_unstable();
                EditedValues { names, ids }
            })
            .collect::<Vec<_>>();
        edited.sort_by(|left, right| left.names.cmp(&right.names));
        (edited, self.read)
    }
}

/// The name an assignment gives without its sign, and the sign: `Position.Y+`
/// of `Position.Y+=2`, which a batch may also write as `Position.Y+=`.
pub(crate) fn split_sign(name: &str) -> (&str, Option<char>) {
    let signed = name.strip_suffix('=').unwrap_or(name);
    let sign = signed.chars().last();
    match signed.strip_suffix(['+', '-', '*', '/']) {
        Some(bare) => (bare, sign),
        None => (name, None),
    }
}

/// Whether an assignment moves or turns an instance from where it is.
pub(crate) fn shifts(name: &str) -> bool {
    let (name, sign) = split_sign(name);
    sign.is_some() && place_name(name.split('.').next().unwrap_or(name)).is_some()
}

/// Whether a word of a command line is `NAME=VALUE`, `@NAME=VALUE` or
/// `NAME.PART=VALUE`, or changes a value as `NAME+=VALUE` does.
pub(crate) fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        let (name, _) = split_sign(name);
        let name = name.strip_prefix('@').unwrap_or(name);
        name.starts_with(|first: char| first.is_ascii_alphabetic())
            && name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.'))
    })
}

/// What the name of an assignment says.
struct Named<'a> {
    base: &'a str,
    /// The part of its value.
    part: Option<&'a str>,
    sign: Option<char>,
    scope: PropertyScope,
}

/// Reads the name of an assignment: a plain one is an attribute where the
/// class has no such property and the instance has the attribute.
fn read_name<'a>(
    instance: &'a SettingsBytecodeInstance,
    name: &'a str,
    scope: PropertyScope,
) -> Named<'a> {
    let attribute = (name.strip_prefix('@')).or_else(|| name.strip_prefix("Attributes."));
    let (name, scope) = match attribute {
        Some(name) => (name, PropertyScope::Attribute),
        None => (name, scope),
    };
    let (name, sign) = match instance.attributes.contains_key(name) {
        true => (name, None),
        false => split_sign(name),
    };
    let named = |base, part, scope| Named {
        base,
        part,
        sign,
        scope,
    };
    let (base, part) = match name.split_once('.') {
        Some((base, part)) => (base, Some(part)),
        None => (name, None),
    };
    let attribute = |name: &str| {
        let mut held = instance.attributes.keys();
        held.find(|held| held.eq_ignore_ascii_case(name))
            .map(String::as_str)
            .filter(|_| scope == PropertyScope::Auto && !names_property(instance, name, scope))
    };
    if let Some(held) = attribute(name) {
        return named(held, None, PropertyScope::Attribute);
    }
    match (attribute(base), scope) {
        (Some(held), _) => named(held, part, PropertyScope::Attribute),
        (None, PropertyScope::Attribute) => {
            let held = |name: &str| instance.attributes.get(name);
            match held(name).is_none() && held(base).is_some_and(Value::is_object) {
                true => named(base, part, scope),
                false => named(name, None, scope),
            }
        }
        (None, _) => named(base, part, scope),
    }
}

/// The part of its CFrame that a value of an Attachment in the world, such as
/// WorldPosition, stands for.
pub(crate) fn place_in_world(class_name: &str, name: &str) -> Option<&'static str> {
    let (name, _) = split_sign(name);
    let base = name.split('.').next().unwrap_or(name);
    let world = base.get(..5)?.eq_ignore_ascii_case("world");
    let database = rbx_reflection_database::get().ok()?;
    ["CFrame", "Position", "Orientation", "Axis", "SecondaryAxis"]
        .into_iter()
        .find(|own| world && base[5..].eq_ignore_ascii_case(own))
        .filter(|_| rbx_reflection_class_is_a(database, class_name, "Attachment"))
}

/// The rows from `row` up to the part that carries it, whose places give the
/// `world_place` of an Attachment there.
pub(crate) fn carriers(document: &SettingsBytecode, row: Option<usize>) -> Vec<usize> {
    let above = |row: &usize| {
        let instance = &document.instances[*row];
        let attached = place_in_world(&instance.class_name, "WorldCFrame").is_some();
        instance.parent_index.filter(|_| attached)
    };
    std::iter::successors(row, above).collect()
}

/// Where the part or the Attachment at `row` is in the world.
pub(crate) fn world_place(document: &SettingsBytecode, row: Option<usize>) -> Option<LinkCFrame> {
    let rows = carriers(document, row);
    let part = &document.instances[*rows.last()?].class_name;
    let database = rbx_reflection_database::get().ok()?;
    let place = |row: &usize| {
        let held = document.instances[*row].properties.get("CFrame");
        held.and_then(LinkCFrame::from_json)
            .unwrap_or(LinkCFrame::IDENTITY)
    };
    let places = rows.iter().rev().map(place).reduce(LinkCFrame::then);
    places.filter(|_| rbx_reflection_class_is_a(database, part, "BasePart"))
}

/// The CFrame that the Attachment at `index` has after an assignment to one of
/// its values in the world, `own` of `place_in_world`.
fn placed_in_world(
    document: &SettingsBytecode,
    index: usize,
    own: &str,
    (name, value): (&str, Value),
) -> Result<Value> {
    let instance = &document.instances[index];
    let Named {
        base, part, sign, ..
    } = read_name(instance, name, PropertyScope::Property);
    let holder = world_place(document, instance.parent_index).with_context(|| {
        format!("{base} needs a part above the Attachment; set {own}, or put it in a part")
    })?;
    let held = (instance.properties.get("CFrame")).and_then(LinkCFrame::from_json);
    let held = holder.then(held.unwrap_or(LinkCFrame::IDENTITY));
    let held = held.to_json(false);
    let whole = own == "CFrame";
    let value = match (part, sign) {
        (None, None) => Reads::Typed.read(value)?,
        _ => {
            let given = match whole {
                true => Some(held.clone()),
                false => part_of_value(&held, own),
            };
            let given = given.context("The place is no CFrame")?;
            changed(name.trim_end_matches('='), base, given, (part, sign), value)?
        }
    };
    let placed = match whole {
        true => typed_store_property_value("Attachment", own, value)?,
        false => cframe_with_part(Some(&held), own, &value)?,
    };
    let placed = LinkCFrame::from_json(&placed).context("The place is no CFrame")?;
    Ok(holder.inverse().then(placed).to_json(false))
}

/// Whether the assignment gives a place to a Model or a Folder, which moves
/// the parts it holds.
pub(crate) fn places(
    instance: &SettingsBytecodeInstance,
    name: &str,
    scope: PropertyScope,
) -> bool {
    let Named { base, scope, .. } = read_name(instance, name, scope);
    places_container(instance, base) && names_property(instance, base, scope)
}

/// Whether an assignment changes the class of its instance. It comes before
/// the others, which may give values only the new class has.
pub(crate) fn is_class(name: &str) -> bool {
    name.eq_ignore_ascii_case("ClassName")
}

/// Gives the instance at `index` the class `value` names, and takes the values
/// that class does not have.
fn change_class(document: &mut SettingsBytecode, index: usize, value: Value) -> Result<Assigned> {
    let class = (given_text(&value).or_else(|| value.as_str()))
        .context("ClassName takes the name of a class")?;
    let class = class.trim_matches('"');
    ensure_creatable_class(class)?;
    let instance = &document.instances[index];
    let (name, held) = (&instance.name, &instance.class_name);
    if instance.parent_index.is_none() || is_protected_engine_container(document, index) {
        bail!("{name} is Roblox's own {held} and stays one");
    }
    if is_lua_source_class(held) != is_lua_source_class(class) {
        bail!(
            "{name} is a {held}, which cannot become a {class}: only one of the two holds a script. Add the {class} and move what is in {name}"
        );
    }
    let database = rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
    let has = |name: &&String| rbx_logical_property_name(database, class, name).is_some();
    let others = (instance.properties.keys())
        .filter(|name| !has(name))
        .cloned()
        .collect::<Vec<_>>();
    let properties = &mut document.instances[index].properties;
    properties.retain(|name, _| !others.contains(name));
    let class_name = || "ClassName".to_string();
    Ok(Assigned::Value {
        named: class_name(),
        stored: class_name(),
        live: class_name(),
        value: json!(class),
        scope: PropertyScope::Auto,
        others,
        renamed: false,
        guessed: None,
    })
}

/// Reads one assignment to the instance at `rows[0]`; where it `places` that
/// one, `rows` is its whole subtree.
pub(crate) fn assign(
    document: &mut SettingsBytecode,
    rows: &[usize],
    name: &str,
    value: Value,
    scope: PropertyScope,
) -> Result<Assigned> {
    let index = rows[0];
    let instance = &document.instances[index];
    let class_name = instance.class_name.as_str();
    let Named {
        base,
        part,
        sign,
        scope,
    } = read_name(instance, name, scope);
    if scope != PropertyScope::Attribute && is_class(name) {
        return change_class(document, index, value);
    }
    let of_property = || names_property(instance, base, scope);
    if let Some(own) = place_in_world(class_name, base).filter(|_| of_property()) {
        let base = base.to_string();
        let value = placed_in_world(document, index, own, (name, value))?;
        let mut assigned = assign(document, rows, "CFrame", value, scope)?;
        if let Assigned::Value { named, .. } = &mut assigned {
            *named = base;
        }
        return Ok(assigned);
    }
    if is_model_scale(class_name, base) && of_property() {
        return Err(scale_refusal(document, None, &[index], sign, &value));
    }
    let named_place = place_name(base);
    let place = match places_container(instance, base) && of_property() {
        true => Some(container_place(document, rows)?.with_context(|| {
            format!(
                "{} holds no parts, so it has no {base} to set",
                instance.name
            )
        })?),
        false => None,
    };
    let part_of_saved = (part_of_property(class_name, base))
        .filter(|_| of_property())
        .map(|_| named_place.unwrap_or(base).to_string());
    let value = match part {
        None if sign.is_none() && scope == PropertyScope::Attribute => value,
        None if sign.is_none() && base != "MaterialColors" => {
            Reads::of_property(class_name, base).read(value)?
        }
        _ => {
            let held = |name: &str| entry(&instance.properties, name).map(Cow::Borrowed);
            let whole = match &place {
                Some(place) if is_whole_place(base) => Some(place.pivot.clone()),
                Some(place) => part_of_value(&place.pivot, base),
                None if of_property() => ClassProperty::of(class_name, base)
                    .read(held)
                    .map(Cow::into_owned),
                None => instance.attributes.get(base).cloned(),
            };
            let whole = match whole {
                Some(whole) => whole,
                None if scope == PropertyScope::Attribute
                    || ClassProperty::of(class_name, base).name.is_some() =>
                {
                    bail!("{base} has no value here yet to change; set it whole")
                }
                None => return Err(unknown_property(class_name, base)),
            };
            let name = name.trim_end_matches('=');
            changed(name, base, whole, (part, sign), value)?
        }
    };
    if let (Some(named), Some(place)) = (named_place, place) {
        let pivot = match is_whole_place(base) {
            true => typed_store_property_value("Part", "CFrame", value)?,
            false => cframe_with_part(Some(&place.pivot), base, &value)?,
        };
        let rows = move_container(document, rows, &place, &pivot)?;
        return Ok(Assigned::Moved {
            place: named,
            pivot,
            parts: place.parts,
            rows,
        });
    }
    let mut named = match base.eq_ignore_ascii_case("Source") && of_property() {
        true => "Source".to_string(),
        false => base.to_string(),
    };
    let mut value = value;
    let is_new = scope == PropertyScope::Attribute
        && !document.instances[index].attributes.contains_key(&named);
    let given = is_new.then(|| value.clone());
    fold_derived_property(document, index, &mut named, &mut value, scope)?;
    let (stored, renamed, others) =
        stored_property_edit(document, index, &named, &mut value, scope)?;
    if scope != PropertyScope::Attribute {
        check_kept(&document.instances[index].class_name, &stored, &value)?;
    }
    let scope = match scope {
        PropertyScope::Auto if !matches!(stored.as_str(), "Name" | "Parent" | "ClassName") => {
            PropertyScope::Property
        }
        scope => scope,
    };
    let guessed = given.and_then(|given| guessed_type(&given, &value).map(str::to_string));
    Ok(Assigned::Value {
        named,
        live: part_of_saved.unwrap_or_else(|| stored.clone()),
        stored,
        value,
        scope,
        others,
        renamed,
        guessed,
    })
}

/// `whole`, the value of `base`, or its part `part` (`Y`, `X.Scale`) alone, as
/// `value` gives it or, with a sign, changes it.
fn changed(
    name: &str,
    base: &str,
    mut whole: Value,
    (part, sign): (Option<&str>, Option<char>),
    value: Value,
) -> Result<Value> {
    let Some(part) = part else {
        let reads = match whole.is_string() {
            true => Reads::Text,
            false => Reads::Typed,
        };
        let given = reads.read(value)?;
        return match (sign, &given) {
            (Some(sign @ ('+' | '-')), _) if let Some(tags) = whole.as_array() => {
                tags_with(tags, sign, given)
            }
            (Some(sign), _) => calculated(name, &whole, sign, &given),
            (None, Value::Object(colors))
                if whole["_type"] == "MaterialColors" && !colors.contains_key("_type") =>
            {
                for (material, color) in colors {
                    let name = format!("{base}.{material}");
                    whole = changed(&name, base, whole, (Some(material), None), color.clone())?;
                }
                Ok(whole)
            }
            (None, _) => typed_like(name, &whole, &given),
        };
    };
    let (part, rest) = match part.split_once('.') {
        Some((part, rest)) => (part, Some(rest)),
        None => (part, None),
    };
    let held = part_of(&whole, part).ok_or_else(|| anyhow!(without_part(base, &whole, part)))?;
    let given = changed(name, &format!("{base}.{part}"), held, (rest, sign), value)?;
    if matches!(whole["_type"].as_str(), Some("Color3" | "Color3uint8"))
        && given.as_f64().is_some_and(|channel| channel > 1.0)
    {
        bail!("{name} goes from 0 to 1, got {given}; a whole color is `-p '{base}=[255,136,0]'`");
    }
    with_part(&whole, part, given).with_context(|| {
        let text = value_text(&whole, Place::Line);
        format!("{base} has no part to set; set it whole, as in `-p '{base}={text}'`")
    })
}

/// The tags `held` with those of `given` added to them or taken from them.
fn tags_with(held: &[Value], sign: char, given: Value) -> Result<Value> {
    let given = typed_store_property_value("Part", "Tags", given)?;
    let given = given.as_array().map_or(&[][..], Vec::as_slice);
    let missing = |tags: &[Value], from: &[Value]| {
        let tags = tags.iter().filter(|tag| !from.contains(tag));
        tags.cloned().collect::<Vec<_>>()
    };
    Ok(Value::Array(match sign {
        '+' => [held, &missing(given, held)].concat(),
        _ => missing(held, given),
    }))
}

/// `held` with `given` added to it, taken from it, multiplied by it or
/// divided by it: number by number, or by one number for all of them.
fn calculated(name: &str, held: &Value, sign: char, given: &Value) -> Result<Value> {
    let kind = held["_type"].as_str();
    if kind == Some("CFrame") && matches!(sign, '+' | '-') {
        let place = part_of_value(held, "Position").context("The place is no CFrame")?;
        let place = calculated(name, &place, sign, given)?;
        return cframe_with_part(Some(held), "Position", &place);
    }
    if kind == Some("CFrame") && sign == '*' {
        let given = typed_like(name, held, given)?;
        let turned = LinkCFrame::from_json(held).zip(LinkCFrame::from_json(&given));
        let turned = turned.map(|(held, given)| held.then(given).to_json(false));
        return turned.context("The place is no CFrame");
    }
    let base = name.trim_end_matches(sign);
    let changes = each_number(held, &json!(1), &|held, _| held).is_some();
    if kind == Some("BrickColor") || !changes {
        bail!("{base} has no number for {sign}= to change; set it whole with `-p '{base}=VALUE'`");
    }
    let is_color = matches!(kind, Some("Color3" | "Color3uint8" | "ColorSequence"));
    let color = match kind {
        Some("Color3uint8") => part_of(held, "r").and_then(|red| with_part(held, "r", red)),
        _ => None,
    };
    let held = color.as_ref().unwrap_or(held);
    let given = match sign {
        '*' | '/' if given.is_number() => given.clone(),
        _ => typed_like(name, held, given)?,
    };
    let apply = |held: f64, given: f64| match sign {
        '+' => held + given,
        '-' => held - given,
        '*' => held * given,
        _ => held / given,
    };
    let kept = |number: f64| match is_color {
        true => number.clamp(0.0, 1.0),
        false => number,
    };
    let result = each_number(held, &given, &|held, given| kept(apply(held, given)));
    result.with_context(|| {
        let given = value_text(&given, Place::Line);
        format!("{sign}={given} leaves no number in {base}")
    })
}

/// `held` with `apply` on each of its numbers and the one of `given` in its
/// place, or `given` itself where that is one number. None where that leaves
/// something else than finite numbers.
fn each_number(held: &Value, given: &Value, apply: &impl Fn(f64, f64) -> f64) -> Option<Value> {
    Some(match held {
        Value::Number(number) => {
            let result = apply(number.as_f64()?, given.as_f64()?);
            match number.is_i64() && result.fract() == 0.0 {
                true => json!(result as i64),
                false => json_number_f64(Some(result).filter(|result| result.is_finite())?),
            }
        }
        Value::Array(items) => {
            let items = items.iter().map(|item| each_number(item, given, apply));
            items.collect::<Option<_>>()?
        }
        Value::Object(fields) => {
            let field = |(name, held): (&String, &Value)| {
                let result = match (name.as_str(), given) {
                    ("_type" | "time", _) => held.clone(),
                    (_, Value::Object(given)) => each_number(held, given.get(name)?, apply)?,
                    _ => each_number(held, given, apply)?,
                };
                let pixels = matches!(name.as_str(), "offset" | "xOffset" | "yOffset");
                let pixels = result.as_f64().filter(|_| pixels);
                let result = pixels.map_or(result, |pixels| json!(pixels.round() as i64));
                Some((name.clone(), result))
            };
            Value::Object(fields.iter().map(field).collect::<Option<_>>()?)
        }
        _ => return None,
    })
}

/// Refuses a value of the property stored as `name` that Roblox would not keep
/// as it is given.
fn check_kept(class_name: &str, name: &str, value: &Value) -> Result<()> {
    const SIZES: std::ops::RangeInclusive<f64> = 0.001..=2048.0;
    let Ok(database) = rbx_reflection_database::get() else {
        return Ok(());
    };
    if name == "Size"
        && let Some(size) = json_numbers(value, "Vector3", ["x", "y", "z"])
        && !size.iter().all(|side| SIZES.contains(side))
        && rbx_reflection_class_is_a(database, class_name, "BasePart")
    {
        let [x, y, z] = size.map(|side| side.clamp(*SIZES.start(), *SIZES.end()));
        let nearest = json!({ "_type": "Vector3", "x": x, "y": y, "z": z });
        bail!(
            "A part is 0.001 to 2048 studs long on each axis, and Size would be {}; the nearest is `-p 'Size={}'`",
            value_text(value, Place::Line),
            value_text(&nearest, Place::Line)
        );
    }
    if value.is_string()
        && let Some(descriptor) = rbx_property_descriptor(database, class_name, name)
        && matches!(
            descriptor.data_type,
            DataType::Value(VariantType::BinaryString | VariantType::SharedString)
        )
    {
        bail!(
            "{name} is binary data that only Studio writes: change it there with `rbx l --edit`, then `rbx pl`"
        );
    }
    Ok(())
}

/// What to say of a property the class does not have, with the nearest ones an
/// edit can set.
pub(crate) fn unknown_property(class_name: &str, name: &str) -> anyhow::Error {
    let database = rbx_reflection_database::get().ok();
    let settable = |known: &&str| {
        database
            .is_some_and(|database| !is_engine_managed_editor_property(class_name, known, database))
    };
    let known = reflected_property_names(class_name);
    let nearest = closest_property_names(name, known.into_iter().filter(settable));
    let nearest = match nearest.as_slice() {
        [] => String::new(),
        nearest => format!(", nearest: {}", nearest.join(", ")),
    };
    let hint = physical_hint(name);
    anyhow!(
        "Property {name:?} does not exist on {class_name}{nearest}{hint}; an attribute is written @{name}"
    )
}

fn is_model_scale(class_name: &str, name: &str) -> bool {
    ["Scale", "ScaleFactor"]
        .iter()
        .any(|scale| scale.eq_ignore_ascii_case(name))
        && rbx_reflection_database::get()
            .is_ok_and(|database| rbx_reflection_class_is_a(database, class_name, "Model"))
}

/// Whether the assignment gives a scale to a Model.
pub(crate) fn scales(
    instance: &SettingsBytecodeInstance,
    name: &str,
    scope: PropertyScope,
) -> bool {
    let Named { base, scope, .. } = read_name(instance, name, scope);
    is_model_scale(&instance.class_name, base) && names_property(instance, base, scope)
}

/// The refusal of a scale for the Models at `rows`: it is only the number
/// Studio last scaled a Model to, and writing it would leave every part, joint
/// and effect in the Model as it was.
pub(crate) fn scale_refusal(
    document: &SettingsBytecode,
    settings_file: Option<&Path>,
    rows: &[usize],
    sign: Option<char>,
    value: &Value,
) -> anyhow::Error {
    const SHOWN: usize = 10;
    const AT: &str = "local function at(parent, name, n) for _, child in parent:GetChildren() do if child.Name == name then n -= 1 if n == 0 then return child end end end end ";
    let scale = given_text(value).map_or_else(|| value.to_string(), str::to_string);
    let scaled = |model: &str| match sign {
        Some(sign) => format!("{model}:ScaleTo({model}:GetScale() {sign} {scale})"),
        None => format!("{model}:ScaleTo({scale})"),
    };
    let service = crate::bytecode::query::document_root_service_name(document);
    let why = "The Scale of a Model resizes everything in it, which only Studio does";
    if service.is_empty() {
        let line = scaled("workspace.MODEL");
        return anyhow!("{why}: add the Model without it, then `rbx l --edit '{line}'`");
    }
    let is_word = |name: &str| {
        !name.starts_with(|first: char| first.is_ascii_digit())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    let mut groups = Vec::<(String, &str, Vec<usize>)>::new();
    let paths = match settings_file {
        Some(settings_file) => instance_paths(document, settings_file, rows),
        None => {
            let paths = StorePaths::default();
            rows.iter().map(|row| paths.of(document, *row)).collect()
        }
    };
    for path in &paths {
        let mut names = path.path_segments.iter().zip(&path.path_ordinals);
        let Some((name, ordinal)) = names.next_back() else {
            continue;
        };
        let parent = names.fold("game".to_string(), |parent, (name, ordinal)| {
            match (ordinal, is_word(name)) {
                (1, true) => format!("{parent}.{name}"),
                (1, false) => format!("{parent}[{name:?}]"),
                _ => format!("at({parent}, {name:?}, {ordinal})"),
            }
        });
        match groups.last_mut() {
            Some((of, named, ordinals)) if *of == parent && *named == name.as_str() => {
                ordinals.push(*ordinal);
            }
            _ => groups.push((parent, name, vec![*ordinal])),
        }
    }
    let mut lines = Vec::new();
    for (parent, name, ordinals) in &mut groups {
        ordinals.sort_unstable();
        for run in ordinals.chunk_by(|left, right| left + 1 == *right) {
            lines.push(match (run, is_word(name)) {
                ([1], true) => scaled(&format!("{parent}.{name}")),
                ([1], false) => scaled(&format!("{parent}[{name:?}]")),
                _ => {
                    let model = scaled(&format!("at({parent}, {name:?}, n)"));
                    format!("for n = {}, {} do {model} end", run[0], run[run.len() - 1])
                }
            });
        }
    }
    let more = match lines.len().saturating_sub(SHOWN) {
        0 => String::new(),
        more => format!(", and {more} more Models likewise"),
    };
    lines.truncate(SHOWN);
    let lines = lines.join(" ");
    let at = if lines.contains("at(") { AT } else { "" };
    anyhow!("{why}: `rbx l --edit '{at}{lines}'`, then `rbx pl -s {service}`{more}")
}
