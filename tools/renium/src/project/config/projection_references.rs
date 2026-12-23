use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use crate::settings::bytecode::SettingsBytecode;

use super::syncback::projection_instance_path_parts;

/// The instances of a staged service, by all that a reference can name them.
struct ReferenceIndex {
    settings_ids: Vec<String>,
    paths: Vec<(Vec<String>, Vec<usize>)>,
    by_settings_id: HashMap<String, Vec<usize>>,
    by_path_segments: HashMap<Vec<String>, Vec<usize>>,
    by_path_parts: HashMap<(Vec<String>, Vec<usize>), usize>,
}

/// Gives every reference within a staged service the id and the path of its
/// target. One into another service stays as it is: its target is not staged
/// here.
pub(super) fn canonicalize_projection_references(document: &mut SettingsBytecode) -> Result<()> {
    let mut index = ReferenceIndex {
        settings_ids: Vec::with_capacity(document.instances.len()),
        paths: projection_instance_path_parts(document),
        by_settings_id: HashMap::new(),
        by_path_segments: HashMap::new(),
        by_path_parts: HashMap::new(),
    };
    for (target, instance) in document.instances.iter().enumerate() {
        let path = &index.paths[target];
        index.settings_ids.push(instance.settings_id.clone());
        (index.by_settings_id.entry(instance.settings_id.clone()))
            .or_default()
            .push(target);
        (index.by_path_segments.entry(path.0.clone()))
            .or_default()
            .push(target);
        if index.by_path_parts.insert(path.clone(), target).is_some() {
            bail!("Projected DataModel contains duplicate structured instance paths");
        }
    }
    for instance in &mut document.instances {
        for (record, kind) in [
            (&mut instance.properties, "reference"),
            (&mut instance.attributes, "attribute reference"),
        ] {
            canonicalize_record_references(record, &index).with_context(|| {
                format!(
                    "Invalid {kind} on {} ({})",
                    instance.name, instance.settings_id
                )
            })?;
        }
    }
    Ok(())
}

fn canonicalize_record_references(
    record: &mut Map<String, Value>,
    index: &ReferenceIndex,
) -> Result<()> {
    fn visit(value: &mut Value, force_reference: bool, index: &ReferenceIndex) -> Result<()> {
        match value {
            Value::Array(values) => {
                for value in values {
                    visit(value, false, index)?;
                }
            }
            Value::Object(object) => {
                let is_reference = force_reference
                    || object.get("_type").and_then(Value::as_str) == Some("Ref")
                    || object.contains_key("settingsId")
                    || object.contains_key("instanceId")
                    || object.contains_key("instanceIndex")
                    || object.contains_key("referent")
                    || object.contains_key("ref")
                    || object.contains_key("debugId")
                    || object.contains_key("pathSegments")
                    || object.contains_key("pathOrdinals")
                    || object.contains_key("path");
                if is_reference && !names_another_service(object, index) {
                    let mut constraints = Vec::<HashSet<usize>>::new();
                    let mut selector_present = false;
                    if let Some(raw_index) = object.get("instanceIndex") {
                        selector_present = true;
                        let instance_index = raw_index
                            .as_u64()
                            .and_then(|index| usize::try_from(index).ok())
                            .and_then(|index| index.checked_sub(1))
                            .context("Reference instanceIndex must be a positive integer")?;
                        if instance_index >= index.paths.len() {
                            bail!("Reference instanceIndex does not exist");
                        }
                        constraints.push(HashSet::from([instance_index]));
                    }
                    if let Some(raw_settings_id) = object.get("settingsId") {
                        selector_present = true;
                        let settings_id = raw_settings_id
                            .as_str()
                            .context("Reference settingsId must be a string")?;
                        constraints.push(
                            index
                                .by_settings_id
                                .get(settings_id)
                                .cloned()
                                .unwrap_or_default()
                                .into_iter()
                                .collect(),
                        );
                    }
                    for key in ["instanceId", "referent", "ref"] {
                        if let Some(raw_id) = object.get(key) {
                            selector_present = true;
                            let id = raw_id
                                .as_str()
                                .with_context(|| format!("Reference {key} must be a string"))?;
                            constraints.push(
                                index
                                    .by_settings_id
                                    .get(id)
                                    .cloned()
                                    .unwrap_or_default()
                                    .into_iter()
                                    .collect(),
                            );
                        }
                    }
                    if let Some(raw_debug_id) = object.get("debugId") {
                        selector_present = true;
                        let debug_id = raw_debug_id
                            .as_str()
                            .context("Reference debugId must be a string")?;
                        constraints.push(
                            index
                                .by_settings_id
                                .get(&format!("debug:{debug_id}"))
                                .cloned()
                                .unwrap_or_default()
                                .into_iter()
                                .collect(),
                        );
                    }
                    if let Some(raw_path_values) = object.get("pathSegments") {
                        selector_present = true;
                        let path_values = raw_path_values
                            .as_array()
                            .context("Reference pathSegments must be an array")?;
                        let segments = path_values
                            .iter()
                            .map(|segment| {
                                segment
                                    .as_str()
                                    .map(str::to_string)
                                    .context("Reference pathSegments must contain strings")
                            })
                            .collect::<Result<Vec<_>>>()?;
                        let candidates = if let Some(raw_ordinal_values) =
                            object.get("pathOrdinals")
                        {
                            let ordinal_values = raw_ordinal_values
                                .as_array()
                                .context("Reference pathOrdinals must be an array")?;
                            let ordinals = ordinal_values
                                .iter()
                                .map(|value| {
                                    value
                                        .as_u64()
                                        .filter(|value| *value > 0)
                                        .and_then(|value| usize::try_from(value).ok())
                                        .context(
                                            "Reference pathOrdinals must contain positive integers",
                                        )
                                })
                                .collect::<Result<Vec<_>>>()?;
                            if ordinals.len() != segments.len() {
                                bail!(
                                    "Reference pathOrdinals must contain one value per path segment"
                                );
                            }
                            index
                                .by_path_parts
                                .get(&(segments, ordinals))
                                .copied()
                                .into_iter()
                                .collect()
                        } else {
                            index
                                .by_path_segments
                                .get(&segments)
                                .cloned()
                                .unwrap_or_default()
                                .into_iter()
                                .collect()
                        };
                        constraints.push(candidates);
                    } else if object.contains_key("pathOrdinals") {
                        bail!("Reference pathOrdinals require pathSegments");
                    }
                    if object.contains_key("path") {
                        bail!("Reference path is unsupported; use pathSegments and pathOrdinals");
                    }
                    if constraints.is_empty() {
                        if selector_present {
                            bail!("Reference target does not exist in the projected DataModel");
                        }
                    } else {
                        let mut candidates = constraints.remove(0);
                        for constraint in constraints {
                            candidates.retain(|candidate| constraint.contains(candidate));
                        }
                        if candidates.is_empty() {
                            bail!("Reference selectors do not identify the same instance");
                        }
                        if candidates.len() != 1 {
                            bail!("Reference target is ambiguous; include pathOrdinals");
                        }
                        let target = *candidates
                            .iter()
                            .next()
                            .expect("reference candidate count was validated");
                        let (path_segments, path_ordinals) = &index.paths[target];
                        object.remove("instanceIndex");
                        object.remove("instanceId");
                        object.remove("debugId");
                        object.remove("path");
                        object.remove("referent");
                        object.remove("ref");
                        object.insert(
                            "settingsId".to_string(),
                            Value::String(index.settings_ids[target].clone()),
                        );
                        object.insert(
                            "pathSegments".to_string(),
                            Value::Array(
                                path_segments.iter().cloned().map(Value::String).collect(),
                            ),
                        );
                        object.insert(
                            "pathOrdinals".to_string(),
                            Value::Array(path_ordinals.iter().map(|value| json!(value)).collect()),
                        );
                    }
                }
                for (key, value) in object.iter_mut() {
                    visit(value, key == "Ref", index)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    for value in record.values_mut() {
        visit(value, false, index)?;
    }
    Ok(())
}

/// Whether the target of a reference is in another service: its path starts
/// there, or it has no path and an id this service does not hold.
fn names_another_service(reference: &Map<String, Value>, index: &ReferenceIndex) -> bool {
    if reference.contains_key("instanceIndex") {
        return false;
    }
    if let Some(path) = reference.get("pathSegments").and_then(Value::as_array) {
        return path.first().is_some_and(|service| {
            (index.paths.iter()).all(|(own, _)| own.first().map(String::as_str) != service.as_str())
        });
    }
    ["settingsId", "instanceId"].iter().any(|key| {
        (reference.get(*key).and_then(Value::as_str))
            .is_some_and(|id| !index.by_settings_id.contains_key(id))
    })
}
