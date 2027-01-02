use anyhow::{Result, bail};
use std::collections::HashSet;

use rayon::prelude::*;
use serde_json::{Map, Value, json};

use crate::settings::bytecode::{
    SETTINGS_REFERENCE_SELECTOR_KEYS, SettingsBytecode, SettingsBytecodeInstance,
    referring_values_mut, settings_reference_index,
};

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum PropertyScope {
    Auto,
    Metadata,
    Property,
    Attribute,
}

pub(crate) struct AddInstanceSpec {
    pub(crate) settings_id: Option<String>,
    pub(crate) name: String,
    pub(crate) class_name: String,
    pub(crate) parent_index: Option<usize>,
    pub(crate) properties: Map<String, Value>,
    pub(crate) attributes: Map<String, Value>,
}

impl AddInstanceSpec {
    pub(crate) fn new(
        settings_id: Option<String>,
        name: String,
        class_name: String,
        parent_index: Option<usize>,
    ) -> Self {
        Self {
            settings_id,
            name,
            class_name,
            parent_index,
            properties: Map::new(),
            attributes: Map::new(),
        }
    }
}

pub(crate) struct AddedInstance {
    pub(crate) index: usize,
    pub(crate) settings_id: String,
}

pub(crate) fn add_instance(
    document: &mut SettingsBytecode,
    spec: AddInstanceSpec,
) -> Result<AddedInstance> {
    add_instance_where(document, spec, |document, settings_id| {
        crate::settings::tree::count_whole_store_pass();
        document
            .instances
            .iter()
            .any(|instance| instance.settings_id == settings_id)
    })
}

/// `add_instance` for a caller that knows the settings ids the document
/// holds: `taken` says whether the document holds one.
pub(crate) fn add_instance_where(
    document: &mut SettingsBytecode,
    spec: AddInstanceSpec,
    taken: impl FnOnce(&SettingsBytecode, &str) -> bool,
) -> Result<AddedInstance> {
    if spec.name.is_empty() {
        bail!("Instance name cannot be empty");
    }
    if spec.class_name.is_empty() {
        bail!("ClassName cannot be empty");
    }
    if let Some(parent_index) = spec.parent_index
        && parent_index >= document.instances.len()
    {
        bail!("Parent index {parent_index} is out of range");
    }
    if document.instances.is_empty() {
        if spec.parent_index.is_some() {
            bail!("The first instance in a settings store must be its root");
        }
    } else if spec.parent_index.is_none() {
        bail!("Only an empty settings store can accept an instance without a parent");
    }

    let settings_id = match spec.settings_id {
        Some(settings_id) if !settings_id.is_empty() => {
            if taken(document, &settings_id) {
                bail!("settingsId already exists: {settings_id}");
            }
            settings_id
        }
        _ => next_editor_settings_id(document),
    };

    let index = document.instances.len();
    document.instances.push(SettingsBytecodeInstance {
        settings_id: settings_id.clone(),
        name: spec.name,
        class_name: spec.class_name,
        parent_index: spec.parent_index,
        properties: spec.properties,
        attributes: spec.attributes,
    });
    Ok(AddedInstance { index, settings_id })
}

pub(crate) fn remove_instances_at_indices(
    document: &mut SettingsBytecode,
    target_indices: &[usize],
    recursive: bool,
) -> Result<Vec<usize>> {
    if target_indices.is_empty() {
        bail!("No matching instances");
    }
    for target_index in target_indices {
        let Some(instance) = document.instances.get(*target_index) else {
            bail!("Instance index {target_index} is out of range");
        };
        if instance.parent_index.is_none() {
            bail!("Refusing to remove root instance");
        }
    }
    crate::settings::tree::count_whole_store_pass();

    let count = document.instances.len();
    let mut gone = vec![false; count];
    for index in target_indices {
        gone[*index] = true;
    }
    if recursive {
        // One pass finds everything below, unless a child stands before its parent.
        let mut again = true;
        while std::mem::take(&mut again) {
            for (index, instance) in document.instances.iter().enumerate() {
                if let Some(parent) = instance.parent_index.filter(|parent| *parent < count)
                    && gone[parent]
                    && !std::mem::replace(&mut gone[index], true)
                {
                    again = true;
                }
            }
        }
    } else {
        // Kept descendants move up to the nearest ancestor that survives.
        for index in (0..count).filter(|index| !gone[*index]) {
            let mut parent = document.instances[index].parent_index;
            while let Some(parent_index) = parent.filter(|parent| gone.get(*parent) == Some(&true))
            {
                parent = document.instances[parent_index].parent_index;
            }
            document.instances[index].parent_index = parent;
        }
    }

    let mut kept = 0..;
    let old_to_new = gone.iter().map(|gone| match gone {
        true => None,
        false => kept.next(),
    });
    let old_to_new = old_to_new.collect::<Vec<_>>();
    let mut places = old_to_new.iter();
    document.instances.retain_mut(|instance| {
        let parent = instance.parent_index;
        instance.parent_index = parent.and_then(|parent| old_to_new.get(parent).copied().flatten());
        places.next().is_some_and(Option::is_some)
    });
    remap_ref_indices(document, &old_to_new);

    Ok((0..count).filter(|index| gone[*index]).collect())
}

/// The row of `held` with the id of each of `instances`.
pub(crate) fn rows_by_id(
    instances: &[SettingsBytecodeInstance],
    held: &[SettingsBytecodeInstance],
) -> Vec<Option<usize>> {
    /// As many are looked for one by one before all get a table.
    const LOOKED_FOR: usize = 8;
    let is_other = |(row, held): (&SettingsBytecodeInstance, &SettingsBytecodeInstance)| {
        row.settings_id != held.settings_id
    };
    // Most stand as they did up to the first change, and behind the last one.
    let (count, held_count) = (instances.len(), held.len());
    let start = (instances.par_iter().zip(held)).position_first(is_other);
    let start = start.unwrap_or(count.min(held_count));
    let (instances, held) = (&instances[start..], &held[start..]);
    let behind = (instances.par_iter().rev().zip(held.par_iter().rev())).position_first(is_other);
    let behind = behind.unwrap_or(instances.len().min(held.len()));
    let instances = &instances[..instances.len() - behind];
    let held = &held[..held.len() - behind];
    let rows = std::sync::LazyLock::new(|| {
        let rows = held.iter().enumerate();
        let rows = rows.map(|(row, held)| (held.settings_id.as_str(), row));
        rows.collect::<ahash::AHashMap<_, _>>()
    });
    let (mut next, mut looked_for) = (0, 0);
    let row_of = |instance: &SettingsBytecodeInstance| {
        let id = instance.settings_id.as_str();
        let is_it = |held: &SettingsBytecodeInstance| held.settings_id == id;
        let row = if held.get(next).is_some_and(is_it) {
            Some(next)
        } else if looked_for < LOOKED_FOR {
            looked_for += 1;
            held.par_iter().position_last(is_it)
        } else {
            rows.get(id).copied()
        };
        next = row.map_or(next, |row| row + 1);
        row.map(|row| start + row)
    };
    let between = instances.iter().map(row_of);
    let mut rows = Vec::with_capacity(count);
    rows.extend((0..start).map(Some).chain(between));
    rows.extend((held_count - behind..held_count).map(Some));
    rows
}

/// Studio puts an instance that gets a new parent after the children that
/// parent already has, and a store counts same-named siblings in document
/// order. This gives `document` the order Studio ends up with: the instances
/// that have the parent they have in `before` come first, in the order `before`
/// holds them, the ones whose parent changed follow, and the ones `before` does
/// not hold come last, both as `document` holds them: `before` may hold the
/// children of two parents in any order. An instance that would then sit
/// before its parent follows the parent instead, ahead of the parent's later
/// children. Returns the new index of every old index when the order changed.
pub(crate) fn order_reparented_instances_last(
    document: &mut SettingsBytecode,
    before: &SettingsBytecode,
) -> Option<Vec<usize>> {
    // The order stands where every instance is where `before` holds it, under
    // the same parent, and after that parent.
    let unchanged = document.instances.len() == before.instances.len()
        && (document.instances.iter().zip(&before.instances).enumerate()).all(
            |(index, (now, was))| {
                now.parent_index == was.parent_index
                    && now.parent_index.is_none_or(|parent| parent < index)
                    && now.settings_id == was.settings_id
            },
        );
    if unchanged || stands_in_order(document, before) {
        return None;
    }
    let stood = rows_by_id(&document.instances, &before.instances);
    let mut order = (document.instances.iter().zip(&stood).enumerate())
        .map(|(index, (instance, was))| {
            let key = match was {
                Some(was) => {
                    let parent = instance.parent_index.map(|parent| stood[parent]);
                    match parent == before.instances[*was].parent_index.map(Some) {
                        true => (0, *was),
                        false => (1, index),
                    }
                }
                None => (2, index),
            };
            (key, index)
        })
        .collect::<Vec<_>>();
    order.sort_unstable();
    let count = order.len();
    let order = order.into_iter().map(|(_, index)| index);
    let parent_of = |index: usize| document.instances[index].parent_index;
    let arranged = after_their_parents(order, count, parent_of);
    arrange(document, &arranged)
}

/// Has each instance of `document` that stands ahead of its parent follow it.
pub(crate) fn put_behind_parents(document: &mut SettingsBytecode) {
    let mut rows = document.instances.iter().enumerate();
    if rows.any(|(row, instance)| instance.parent_index.is_some_and(|parent| parent > row)) {
        let count = document.instances.len();
        let parent_of = |index: usize| document.instances[index].parent_index;
        let order = after_their_parents(0..count, count, parent_of);
        arrange(document, &order);
    }
}

/// Puts the instances of `document` in the order `arranged`. Returns the new
/// index of every old index, or `None` where that is their order already or
/// does not hold each of them.
pub(crate) fn arrange(document: &mut SettingsBytecode, arranged: &[usize]) -> Option<Vec<usize>> {
    let count = document.instances.len();
    if arranged.len() != count
        || arranged
            .iter()
            .enumerate()
            .all(|(new_index, old_index)| new_index == *old_index)
    {
        return None;
    }
    let mut old_to_new = vec![0usize; count];
    for (new_index, old_index) in arranged.iter().enumerate() {
        old_to_new[*old_index] = new_index;
    }
    let mut instances = (std::mem::take(&mut document.instances).into_iter())
        .map(Some)
        .collect::<Vec<_>>();
    document.instances = (arranged.iter())
        .filter_map(|old_index| instances[*old_index].take())
        .map(|mut instance| {
            let parent = instance.parent_index;
            instance.parent_index = parent.map(|parent| old_to_new[parent]);
            instance
        })
        .collect();
    let mapped = old_to_new.iter().copied().map(Some).collect::<Vec<_>>();
    remap_ref_indices(document, &mapped);
    Some(old_to_new)
}

/// `order`, rows below `count`, with a row ahead of its parent moved right
/// behind the parent.
pub(crate) fn after_their_parents(
    order: impl Iterator<Item = usize>,
    count: usize,
    parent_of: impl Fn(usize) -> Option<usize>,
) -> Vec<usize> {
    let mut placed = vec![false; count];
    let mut waiting = ahash::AHashMap::<usize, Vec<usize>>::new();
    let mut arranged = Vec::with_capacity(count);
    for index in order {
        match parent_of(index) {
            Some(parent) if parent < count && !placed[parent] => {
                waiting.entry(parent).or_default().push(index);
            }
            _ => {
                let mut next = vec![index];
                while let Some(index) = next.pop() {
                    placed[index] = true;
                    arranged.push(index);
                    next.extend((waiting.remove(&index).into_iter().flatten()).rev());
                }
            }
        }
    }
    arranged
}

/// Whether `document` holds what is left of `before` in the order and under
/// the parents of `before`, with only new instances behind it.
fn stands_in_order(document: &SettingsBytecode, before: &SettingsBytecode) -> bool {
    let mut was_at = Vec::with_capacity(document.instances.len());
    let mut held = before.instances.iter().enumerate();
    for instance in &document.instances {
        let id = instance.settings_id.as_str();
        let Some((at, was)) = held.find(|(_, was)| was.settings_id == id) else {
            break;
        };
        let parent = match instance.parent_index.map(|parent| was_at.get(parent)) {
            None => None,
            Some(Some(parent)) => Some(*parent),
            Some(None) => return false,
        };
        if parent != was.parent_index {
            return false;
        }
        was_at.push(at);
    }
    let new = document.instances.iter().enumerate().skip(was_at.len());
    let mut ids = HashSet::new();
    for (index, instance) in new {
        if instance.parent_index.is_some_and(|parent| parent >= index) {
            return false;
        }
        ids.insert(instance.settings_id.as_str());
    }
    let mut held = before.instances.iter();
    ids.is_empty() || !held.any(|was| ids.contains(was.settings_id.as_str()))
}

pub(crate) fn remap_ref_indices(document: &mut SettingsBytecode, old_to_new: &[Option<usize>]) {
    for instance in &mut document.instances {
        let properties = referring_values_mut(&mut instance.properties);
        for value in properties.chain(referring_values_mut(&mut instance.attributes)) {
            remap_ref_indices_in_value(value, old_to_new);
        }
    }
}

/// Brings the references by position in `value` to where their instances
/// stand now: `old_to_new` gives each earlier position its present one, and
/// a reference to an instance that is gone names nothing. Says whether there
/// was one.
pub(crate) fn remap_ref_indices_in_value(value: &mut Value, old_to_new: &[Option<usize>]) -> bool {
    let mut cut = false;
    match value {
        Value::Array(items) => {
            for item in items {
                cut |= remap_ref_indices_in_value(item, old_to_new);
            }
        }
        Value::Object(object) => {
            if object.get("_type").and_then(Value::as_str) == Some("Ref") {
                cut |= remap_ref_object_index(object, old_to_new);
            }
            if object.get("Ref").is_some_and(Value::is_object)
                && let Some(Value::Object(ref_object)) = object.get_mut("Ref")
            {
                cut |= remap_ref_object_index(ref_object, old_to_new);
            }
            for item in referring_values_mut(object) {
                cut |= remap_ref_indices_in_value(item, old_to_new);
            }
        }
        _ => {}
    }
    cut
}

fn remap_ref_object_index(object: &mut Map<String, Value>, old_to_new: &[Option<usize>]) -> bool {
    let Some(old_index) = object
        .get("instanceIndex")
        .and_then(settings_reference_index)
    else {
        return false;
    };

    if let Some(new_index) = old_to_new.get(old_index).copied().flatten() {
        if old_index != new_index {
            object.insert("instanceIndex".to_string(), json!((new_index + 1) as u64));
        }
        return false;
    }
    for selector in SETTINGS_REFERENCE_SELECTOR_KEYS {
        object.remove(selector);
    }
    true
}

pub(crate) fn set_instance_property(
    document: &mut SettingsBytecode,
    index: usize,
    property_name: &str,
    value: Value,
    scope: PropertyScope,
) -> Result<()> {
    if index >= document.instances.len() {
        bail!("Invalid instance index {index}");
    }

    let resolved_parent_index = if matches!(scope, PropertyScope::Auto | PropertyScope::Metadata)
        && property_name == "Parent"
    {
        let resolved = resolve_parent_index(document, &value)?;
        let is_root = document.instances[index].parent_index.is_none();
        if is_root && resolved.is_some() {
            bail!("The service root cannot be moved under another instance");
        }
        if !is_root && resolved.is_none() {
            bail!("Only the service root can have no parent");
        }
        if let Some(parent_index) = resolved {
            ensure_parent_is_not_descendant(document, index, parent_index)?;
        }
        resolved
    } else {
        None
    };

    let instance = &mut document.instances[index];
    if matches!(scope, PropertyScope::Auto | PropertyScope::Metadata)
        && property_name == "Name"
        && instance.parent_index.is_none()
        && instance.name == instance.class_name
    {
        bail!("The {} service root cannot be renamed", instance.name);
    }
    match scope {
        PropertyScope::Metadata => {
            set_metadata_value(instance, property_name, value, resolved_parent_index)
        }
        PropertyScope::Property => {
            if matches!(property_name, "Name" | "ClassName" | "Parent") {
                bail!(
                    "{property_name} is part of the instance record, not a stored property; set it without --scope property"
                );
            }
            set_map_value(&mut instance.properties, property_name, value);
            Ok(())
        }
        PropertyScope::Attribute => {
            set_map_value(&mut instance.attributes, property_name, value);
            Ok(())
        }
        PropertyScope::Auto => {
            if matches!(property_name, "Name" | "ClassName" | "Parent") {
                return set_metadata_value(instance, property_name, value, resolved_parent_index);
            }
            if instance.attributes.contains_key(property_name) {
                set_map_value(&mut instance.attributes, property_name, value);
            } else {
                set_map_value(&mut instance.properties, property_name, value);
            }
            Ok(())
        }
    }
}

pub(crate) fn metadata_value(
    document: &SettingsBytecode,
    instance: &SettingsBytecodeInstance,
    property_name: &str,
) -> Option<Value> {
    match property_name.to_ascii_lowercase().as_str() {
        "name" => Some(Value::String(instance.name.clone())),
        "classname" => Some(Value::String(instance.class_name.clone())),
        "parent" => Some(
            parent_settings_id(document, instance)
                .map_or(Value::Null, |parent| Value::String(parent.to_string())),
        ),
        _ => None,
    }
}

fn set_metadata_value(
    instance: &mut SettingsBytecodeInstance,
    property_name: &str,
    value: Value,
    resolved_parent_index: Option<usize>,
) -> Result<()> {
    match property_name {
        "Name" => {
            instance.name = value_string(value, "Name")?;
            Ok(())
        }
        "ClassName" => {
            instance.class_name = value_string(value, "ClassName")?;
            Ok(())
        }
        "Parent" => {
            instance.parent_index = resolved_parent_index;
            Ok(())
        }
        _ => bail!("{property_name} is not metadata"),
    }
}

fn set_map_value(map: &mut serde_json::Map<String, Value>, property_name: &str, value: Value) {
    if value.is_null() {
        map.remove(property_name);
    } else {
        map.insert(property_name.to_string(), value);
    }
}

fn value_string(value: Value, label: &str) -> Result<String> {
    match value {
        Value::String(text) => Ok(text),
        _ => bail!("{label} must be a string"),
    }
}

fn ensure_parent_is_not_descendant(
    document: &SettingsBytecode,
    index: usize,
    parent_index: usize,
) -> Result<()> {
    let mut current = Some(parent_index);
    let mut steps = 0usize;
    while let Some(current_index) = current {
        if current_index == index {
            bail!("Cannot set Parent to the instance itself or one of its descendants");
        }
        steps += 1;
        if steps > document.instances.len() {
            break;
        }
        current = document
            .instances
            .get(current_index)
            .and_then(|instance| instance.parent_index);
    }
    Ok(())
}

pub(crate) fn resolve_parent_index(
    document: &SettingsBytecode,
    value: &Value,
) -> Result<Option<usize>> {
    match value {
        Value::Null => Ok(None),
        Value::Number(number) => number
            .as_u64()
            .and_then(|raw| usize::try_from(raw).ok())
            .filter(|index| *index < document.instances.len())
            .map(Some)
            .ok_or_else(|| anyhow::anyhow!("Parent index is out of range")),
        Value::String(settings_id) => document
            .instances
            .iter()
            .position(|instance| instance.settings_id == *settings_id)
            .map(Some)
            .ok_or_else(|| anyhow::anyhow!("Parent takes a settings ID; `rbx mv SERVICE PATH -I {settings_id}` moves an instance by path")),
        _ => bail!("Parent must be null, an index, or a settings id"),
    }
}

fn parent_settings_id<'a>(
    document: &'a SettingsBytecode,
    instance: &SettingsBytecodeInstance,
) -> Option<&'a str> {
    instance
        .parent_index
        .and_then(|index| document.instances.get(index))
        .map(|parent| parent.settings_id.as_str())
}

fn next_editor_settings_id(document: &SettingsBytecode) -> String {
    let mut number = crate::bytecode::edit::fresh_id_start(document.instances.len());
    loop {
        crate::settings::tree::count_whole_store_pass();
        let id = format!("editor:{number:x}");
        if !(document.instances.par_iter()).any(|row| row.settings_id == id) {
            return id;
        }
        number += 1;
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn rows_are_paired_through_moves_and_additions() {
        let rows = |ids: &str| {
            let row = |id: char| {
                SettingsBytecodeInstance::new(id.to_string(), String::new(), String::new(), None)
            };
            ids.chars().map(row).collect::<Vec<_>>()
        };
        for (now, stand) in [
            ("abcdef", "012345"),
            ("abdcef", "013245"),
            ("abxcdef", "01-2345"),
            ("abef", "0145"),
            ("fxa", "5-0"),
            ("", ""),
        ] {
            let stand = stand
                .chars()
                .map(|row| row.to_digit(10).map(|row| row as usize));
            assert_eq!(
                rows_by_id(&rows(now), &rows("abcdef")),
                stand.collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn remove_instance_remaps_ref_properties() {
        let mut document = SettingsBytecode {
            version: 2,
            instances: vec![
                SettingsBytecodeInstance {
                    settings_id: "root".to_string(),
                    name: "Workspace".to_string(),
                    class_name: "Workspace".to_string(),
                    parent_index: None,
                    properties: Map::from_iter([
                        (
                            "KeptRef".to_string(),
                            json!({ "_type": "Ref", "instanceIndex": 3 }),
                        ),
                        (
                            "RemovedRef".to_string(),
                            json!({
                                "_type": "Ref",
                                "instanceIndex": 2,
                                "settingsId": "remove",
                                "instanceId": "remove",
                            }),
                        ),
                    ]),
                    attributes: Map::new(),
                },
                SettingsBytecodeInstance::new(
                    "remove".to_string(),
                    "Remove".to_string(),
                    "Folder".to_string(),
                    Some(0),
                ),
                SettingsBytecodeInstance::new(
                    "keep".to_string(),
                    "Keep".to_string(),
                    "Part".to_string(),
                    Some(0),
                ),
            ],
        };

        let removed = remove_instances_at_indices(&mut document, &[1], true).unwrap();

        assert_eq!(removed, vec![1]);
        assert_eq!(
            document.instances[0]
                .properties
                .get("KeptRef")
                .and_then(Value::as_object)
                .and_then(|object| object.get("instanceIndex"))
                .and_then(Value::as_u64),
            Some(2)
        );
        assert!(
            document.instances[0]
                .properties
                .get("RemovedRef")
                .and_then(Value::as_object)
                .is_some_and(|object| !object.contains_key("instanceIndex")
                    && !object.contains_key("settingsId")
                    && !object.contains_key("instanceId"))
        );
    }

    #[test]
    fn instances_put_in_another_order_keep_what_they_refer_to() {
        use crate::tests::support::{settings_document, settings_instance};

        let mut holder = settings_instance("holder", "Holder", "ObjectValue", Some(0));
        let value = serde_json::json!({"_type": "Ref", "instanceIndex": 2});
        holder.properties.insert("Value".into(), value);
        let mut document = settings_document(vec![
            settings_instance("root", "Workspace", "Workspace", None),
            settings_instance("target", "Target", "Folder", Some(0)),
            holder,
        ]);
        assert_eq!(arrange(&mut document, &[0, 1, 2]), None);
        assert_eq!(arrange(&mut document, &[0, 2]), None);
        assert_eq!(arrange(&mut document, &[0, 2, 1]), Some(vec![0, 2, 1]));
        assert_eq!(document.instances[2].name, "Target");
        let held = &document.instances[1].properties["Value"];
        assert_eq!(held["instanceIndex"], 3, "{held}");
    }
}
