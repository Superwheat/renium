//! `NAME=VALUE` on one instance, as `rbx bs`, `rbx ba` and a batch read it: a
//! property, `@NAME` for an attribute, or a part of the value of either
//! (`Position.Y`, `@Home.X`, `Size.X.Scale`).

use std::borrow::Cow;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::bytecode::edit::{
    cframe_with_part, container_place, move_container, part_of_value, places_container,
};
use crate::bytecode::search::{ClassProperty, entry, part_of, with_part, without_part};
use crate::bytecode::value_text::{Place, value_text};
use crate::bytecode::{
    closest_property_names, fold_derived_property, instance_paths, names_property,
    reflected_property_names, stored_property_edit,
};
use crate::editor::review::is_engine_managed_editor_property;
use crate::rbx::decode::rbx_reflection_class_is_a;
use crate::rbx::encode::{guessed_type, typed_like, typed_store_property_value};
use crate::rbx::given::{Reads, given_text};
use crate::settings::bytecode::{SettingsBytecode, SettingsBytecodeInstance};
use crate::settings::instance::PropertyScope;

/// What an assignment changes. The caller stores the value, which may name
/// another instance.
pub(crate) enum Assigned {
    /// The place given to a Model or a Folder, which moved this many parts.
    Moved { place: String, parts: usize },
    Value {
        /// The property or attribute named, without the part of its value.
        named: String,
        /// The name the value is stored under.
        stored: String,
        value: Value,
        scope: PropertyScope,
        /// The store has the property under another name than the one given.
        renamed: bool,
        /// The type a new attribute got where its text could mean another.
        guessed: Option<String>,
    },
}

/// Whether a word of a command line is `NAME=VALUE`, `@NAME=VALUE` or
/// `NAME.PART=VALUE`.
pub(crate) fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        let name = name.strip_prefix('@').unwrap_or(name);
        name.starts_with(|first: char| first.is_ascii_alphabetic())
            && name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.'))
    })
}

/// The name an assignment gives, the part of its value, and whether it is a
/// property or an attribute: a plain name is an attribute where the class has
/// no such property and the instance has the attribute.
fn read_name<'a>(
    instance: &'a SettingsBytecodeInstance,
    name: &'a str,
    scope: PropertyScope,
) -> (&'a str, Option<&'a str>, PropertyScope) {
    let (name, scope) = match name.strip_prefix('@') {
        Some(name) => (name, PropertyScope::Attribute),
        None => (name, scope),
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
        return (held, None, PropertyScope::Attribute);
    }
    match (attribute(base), scope) {
        (Some(held), _) => (held, part, PropertyScope::Attribute),
        (None, PropertyScope::Attribute) => {
            let held = |name: &str| instance.attributes.get(name);
            match held(name).is_none() && held(base).is_some_and(Value::is_object) {
                true => (base, part, scope),
                false => (name, None, scope),
            }
        }
        (None, _) => (base, part, scope),
    }
}

/// Whether the assignment gives a place to a Model or a Folder, which moves
/// the parts it holds.
pub(crate) fn places(
    instance: &SettingsBytecodeInstance,
    name: &str,
    scope: PropertyScope,
) -> bool {
    let (base, _, scope) = read_name(instance, name, scope);
    places_container(instance, base) && names_property(instance, base, scope)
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
    let (base, part, scope) = read_name(instance, name, scope);
    let of_property = || names_property(instance, base, scope);
    if is_model_scale(class_name, base) && of_property() {
        return Err(scale_refusal(document, index, &value));
    }
    let place = match places_container(instance, base) && of_property() {
        true => Some(container_place(document, rows)?.with_context(|| {
            format!(
                "{} holds no parts, so it has no {base} to set",
                instance.name
            )
        })?),
        false => None,
    };
    let value = match part {
        None if scope == PropertyScope::Attribute => value,
        None => Reads::of_property(class_name, base).read(value)?,
        Some(part) => {
            let held = |name: &str| entry(&instance.properties, name).map(Cow::Borrowed);
            let whole = match &place {
                Some(place) if base.eq_ignore_ascii_case("CFrame") => Some(place.pivot.clone()),
                Some(place) => part_of_value(&place.pivot, base),
                None if of_property() => ClassProperty::of(class_name, base)
                    .read(held)
                    .map(Cow::into_owned),
                None => instance.attributes.get(base).cloned(),
            };
            let whole = match whole {
                Some(whole) => whole,
                None if ClassProperty::of(class_name, base).name.is_some() => {
                    bail!("{base} has no value here yet to change {part} of; set it whole")
                }
                None => return Err(unknown_property(class_name, base)),
            };
            with_part_given(name, base, &whole, part, value)?
        }
    };
    if let Some(place) = place {
        let to = match base.eq_ignore_ascii_case("CFrame") {
            true => typed_store_property_value("Part", "CFrame", value)?,
            false => cframe_with_part(Some(&place.pivot), base, &value)?,
        };
        let base = base.to_string();
        move_container(document, rows, &place, &to)?;
        return Ok(Assigned::Moved {
            place: base,
            parts: place.parts,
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
    let (stored, renamed) = stored_property_edit(document, index, &named, &mut value, scope)?;
    let scope = match scope {
        PropertyScope::Auto if !matches!(stored.as_str(), "Name" | "Parent" | "ClassName") => {
            PropertyScope::Property
        }
        scope => scope,
    };
    let guessed = given.and_then(|given| guessed_type(&given, &value).map(str::to_string));
    Ok(Assigned::Value {
        named,
        stored,
        value,
        scope,
        renamed,
        guessed,
    })
}

/// `whole`, the value of `base`, with its part `part` (`Y`, `X.Scale`) as
/// `value` gives it.
fn with_part_given(
    name: &str,
    base: &str,
    whole: &Value,
    part: &str,
    value: Value,
) -> Result<Value> {
    let (part, rest) = match part.split_once('.') {
        Some((part, rest)) => (part, Some(rest)),
        None => (part, None),
    };
    let held = part_of(whole, part).ok_or_else(|| anyhow!(without_part(base, whole, part)))?;
    let given = match rest {
        Some(rest) => with_part_given(name, &format!("{base}.{part}"), &held, rest, value)?,
        None => {
            let reads = match held.is_string() {
                true => Reads::Text,
                false => Reads::Typed,
            };
            typed_like(name, &held, &reads.read(value)?)?
        }
    };
    if matches!(whole["_type"].as_str(), Some("Color3" | "Color3uint8"))
        && given.as_f64().is_some_and(|channel| channel > 1.0)
    {
        bail!("{name} goes from 0 to 1, got {given}; a whole color is `-p '{base}=[255,136,0]'`");
    }
    with_part(whole, part, given).with_context(|| {
        let text = value_text(whole, Place::Line);
        format!("{base} has no part to set; set it whole, as in `-p '{base}={text}'`")
    })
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
    anyhow!(
        "Property {name:?} does not exist on {class_name}{nearest}; an attribute is written @{name}"
    )
}

fn is_model_scale(class_name: &str, name: &str) -> bool {
    ["Scale", "ScaleFactor"]
        .iter()
        .any(|scale| scale.eq_ignore_ascii_case(name))
        && rbx_reflection_database::get()
            .is_ok_and(|database| rbx_reflection_class_is_a(database, class_name, "Model"))
}

/// A Model's Scale is only the number Studio last scaled it to: writing it
/// would leave every part, joint and effect in the Model as it was.
fn scale_refusal(document: &SettingsBytecode, index: usize, value: &Value) -> anyhow::Error {
    let service = crate::bytecode::query::document_root_service_name(document);
    let path = &instance_paths(document, service, &[index])[0];
    let is_word = |name: &String| {
        !name.starts_with(|first: char| first.is_ascii_digit())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    let is_only = path.path_ordinals.iter().all(|ordinal| *ordinal <= 1);
    let model = match is_only && !service.is_empty() {
        true => {
            (path.path_segments.iter()).fold("game".to_string(), |path, name| match is_word(name) {
                true => format!("{path}.{name}"),
                false => format!("{path}[{name:?}]"),
            })
        }
        false => "MODEL".to_string(),
    };
    let scale = given_text(value).map_or_else(|| value.to_string(), str::to_string);
    anyhow!(
        "The Scale of a Model resizes everything in it, which only Studio does: `rbx l --edit '{model}:ScaleTo({scale})'`, then `rbx pl`"
    )
}
