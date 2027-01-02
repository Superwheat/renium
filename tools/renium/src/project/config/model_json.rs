use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use crate::settings::bytecode::{
    SettingsBytecode, SettingsBytecodeInstance, is_reference_object, reindex_reference_indices,
};
use crate::snapshot::refs::remap_store_reference_ids;
use crate::system::files::service_settings_path;

use super::projection::{
    add_rojo_references, clear_stage_target_children, find_document_target, normalize_property_map,
    projection_settings_id, set_stage_properties, take_service_document,
};
use super::projection_references::given_again;
use super::write_back::give_references;
use super::{keep_stage_document, read_saved, take_record_properties};

fn validate_model_json_hierarchy(instances: &[Value]) -> Result<Vec<String>> {
    let mut ids = Vec::with_capacity(instances.len());
    let mut indices = HashMap::with_capacity(instances.len());
    for (index, value) in instances.iter().enumerate() {
        let instance = value
            .as_object()
            .context("Model JSON instances must be objects")?;
        let id = instance
            .get("id")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .context("Model JSON instance id must be a non-empty string")?;
        if indices.insert(id.to_string(), index).is_some() {
            bail!("Model JSON contains duplicate instance id '{id}'");
        }
        ids.push(id.to_string());
    }
    let mut parents = Vec::with_capacity(instances.len());
    for value in instances {
        let instance = value
            .as_object()
            .context("Model JSON instances must be objects")?;
        let parent = match instance.get("parentId") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let id = value
                    .as_str()
                    .filter(|value| !value.is_empty())
                    .context("Model JSON parentId must be null or a non-empty string")?;
                Some(
                    indices
                        .get(id)
                        .copied()
                        .with_context(|| format!("Model JSON parent id '{id}' does not exist"))?,
                )
            }
        };
        parents.push(parent);
    }
    let mut states = vec![0_u8; instances.len()];
    for start in 0..instances.len() {
        if states[start] == 2 {
            continue;
        }
        let mut path = Vec::new();
        let mut current = Some(start);
        while let Some(index) = current {
            match states[index] {
                0 => {
                    states[index] = 1;
                    path.push(index);
                    current = parents[index];
                }
                1 => bail!("Model JSON contains a parent cycle at '{}'", ids[index]),
                2 => break,
                _ => unreachable!("model JSON parent state is internal"),
            }
        }
        for index in path {
            states[index] = 2;
        }
    }
    Ok(ids)
}

pub(super) fn stage_model_json(stage: &Path, target: &[String], source: &Path) -> Result<()> {
    if target.len() < 2 {
        bail!("Model JSON target must be below a Studio service");
    }
    let value = read_saved(source)?.1?;
    let object = value
        .as_object()
        .context("Model JSON root must be an object")?;
    let was_there = clear_stage_target_children(stage, target)?;
    let service = target
        .first()
        .context("Model JSON target must include a service")?;
    let settings_path = service_settings_path(&stage.join(service));
    let mut document = take_service_document(stage, service)?;
    let target_index = find_document_target(&document, target)?;
    let mut hierarchical_instances;
    let (root_input_id, instances): (Option<String>, &[Value]) = match object.get("instances") {
        Some(value) => (
            None,
            value
                .as_array()
                .context("Model JSON instances must be an array")?,
        ),
        None => {
            hierarchical_instances = flatten_rojo_model_json(object, &super::names_of(target))?;
            tell_apart_from(&document, target_index, &mut hierarchical_instances);
            let root_id = hierarchical_instances
                .first()
                .and_then(Value::as_object)
                .and_then(|instance| instance.get("id"))
                .and_then(Value::as_str)
                .map(str::to_string);
            (root_id, &hierarchical_instances)
        }
    };
    let input_ids = validate_model_json_hierarchy(instances)?;
    let given = input_ids.iter().map(String::as_str).collect::<HashSet<_>>();
    let replaced = root_input_id.is_some().then_some(target_index);
    let taken = document.instances.iter().enumerate().find(|(index, held)| {
        Some(*index) != replaced && given.contains(held.settings_id.as_str())
    });
    if let Some((_, taken)) = taken {
        bail!(
            "Model JSON instance id '{}' collides with an instance outside the adapter target",
            taken.settings_id
        );
    }
    if let Some(root_id) = root_input_id.as_deref() {
        let instance = &mut document.instances[target_index];
        let previous = std::mem::replace(&mut instance.settings_id, root_id.to_string());
        if was_there && previous != root_id {
            let remap = HashMap::from([(previous, root_id.to_string())]);
            for instance in &mut document.instances {
                remap_store_reference_ids(&mut instance.properties, &remap, service);
                remap_store_reference_ids(&mut instance.attributes, &remap, service);
            }
        }
    }
    let first_output_index = document.instances.len();
    let mut output_indices = HashMap::new();
    let mut next_output_index = first_output_index;
    for id in &input_ids {
        if root_input_id.as_deref() == Some(id.as_str()) {
            output_indices.insert(id.clone(), target_index);
        } else {
            output_indices.insert(id.clone(), next_output_index);
            next_output_index += 1;
        }
    }
    for (offset, value) in instances.iter().enumerate() {
        let instance = value
            .as_object()
            .context("Model JSON instances must be objects")?;
        let id = &input_ids[offset];
        let name = instance
            .get("name")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .context("Model JSON instance name must be a non-empty string")?;
        let class_name = match instance.get("className") {
            Some(value) => value
                .as_str()
                .filter(|value| !value.is_empty())
                .with_context(|| {
                    format!("Model JSON instance '{id}' className must be a non-empty string")
                })?,
            None => "Folder",
        };
        let mut properties = match instance.get("properties") {
            Some(value) => value.as_object().cloned().with_context(|| {
                format!("Model JSON instance '{id}' properties must be an object")
            })?,
            None => Map::new(),
        };
        let mut attributes = match instance.get("attributes") {
            Some(value) => value.as_object().cloned().with_context(|| {
                format!("Model JSON instance '{id}' attributes must be an object")
            })?,
            None => Map::new(),
        };
        take_record_properties(&mut properties, &mut attributes);
        stabilize_model_json_reference_indices(&mut properties, &input_ids)?;
        stabilize_model_json_reference_indices(&mut attributes, &input_ids)?;
        let mut properties = normalize_property_map(Some(class_name), &properties)
            .with_context(|| format!("Invalid properties on {name}"))?;
        let attributes = normalize_property_map(None, &attributes)
            .with_context(|| format!("Invalid attributes on {name}"))?;
        add_rojo_references(&mut properties, &attributes);
        let tags = match instance.get("tags") {
            Some(value) => value
                .as_array()
                .with_context(|| format!("Model JSON instance '{id}' tags must be an array"))?
                .iter()
                .enumerate()
                .map(|(index, value)| {
                    value
                        .as_str()
                        .filter(|value| !value.is_empty())
                        .with_context(|| {
                            format!(
                                "Model JSON instance '{id}' tag {index} must be a non-empty string"
                            )
                        })
                        .map(|tag| Value::String(tag.to_string()))
                })
                .collect::<Result<Vec<_>>>()?,
            None => Vec::new(),
        };
        if !tags.is_empty() {
            properties.insert("Tags".to_string(), Value::Array(tags));
        }
        let parent_index = instance
            .get("parentId")
            .and_then(Value::as_str)
            .map_or(target_index, |parent| output_indices[parent]);
        if root_input_id.as_deref() == Some(id.as_str()) {
            let root = &mut document.instances[target_index];
            root.class_name = class_name.to_string();
            root.properties = Map::new();
            root.attributes = attributes;
            set_stage_properties(&mut document, target_index, properties)?;
        } else {
            let index = document.instances.len();
            document.instances.push(SettingsBytecodeInstance {
                settings_id: id.clone(),
                name: name.to_string(),
                class_name: class_name.to_string(),
                parent_index: Some(parent_index),
                properties: Map::new(),
                attributes,
            });
            set_stage_properties(&mut document, index, properties)?;
        }
    }
    let refers = |index: &usize| {
        let instance = &document.instances[*index];
        let mut values = (instance.properties.values()).chain(instance.attributes.values());
        values.any(contains_reference_value)
    };
    let made = (replaced.into_iter()).chain(first_output_index..document.instances.len());
    let referring = made.filter(refers).collect::<Vec<_>>();
    if !referring.is_empty() {
        let ids = document.instances.iter().enumerate();
        let indices = ids
            .map(|(index, instance)| (instance.settings_id.clone(), index))
            .collect::<HashMap<_, _>>();
        for index in referring {
            let instance = &mut document.instances[index];
            reindex_reference_indices(&mut instance.properties, &indices);
            reindex_reference_indices(&mut instance.attributes, &indices);
        }
    }
    keep_stage_document(settings_path, document)
}

/// Two files can give the same id, as copies of one do. The later one gets
/// another here.
fn tell_apart_from(document: &SettingsBytecode, target: usize, instances: &mut [Value]) {
    let given = instances
        .iter()
        .filter_map(|instance| instance["id"].as_str());
    let given = given.collect::<HashSet<_>>();
    let others = || {
        let others = document.instances.iter().enumerate();
        others
            .filter(|(index, _)| *index != target)
            .map(|(_, held)| held.settings_id.as_str())
    };
    if !others().any(|id| given.contains(id)) {
        return;
    }
    let mut taken = others().map(str::to_string).collect::<HashSet<_>>();
    let mut renamed = HashMap::new();
    for instance in &mut *instances {
        if let Some(parent) = instance["parentId"].as_str().and_then(|id| renamed.get(id)) {
            instance["parentId"] = json!(parent);
        }
        let id = instance["id"].as_str().unwrap_or_default();
        if taken.contains(id) {
            let own = (1..)
                .map(|time| given_again(id, time))
                .find(|own| !taken.contains(own))
                .unwrap_or_default();
            taken.insert(own.clone());
            renamed.insert(id.to_string(), own.clone());
            instance["id"] = json!(own);
        }
    }
    for instance in instances {
        for record in ["properties", "attributes"] {
            if let Some(record) = instance[record].as_object_mut() {
                give_references(record, &renamed);
            }
        }
    }
}

fn flatten_rojo_model_json(root: &Map<String, Value>, target: &[String]) -> Result<Vec<Value>> {
    fn field<'a>(
        object: &'a Map<String, Value>,
        lower: &str,
        upper: &str,
        path: &str,
    ) -> Result<Option<&'a Value>> {
        if object.contains_key(lower) && object.contains_key(upper) {
            bail!("Model JSON instance '{path}' declares both {lower} and {upper}");
        }
        Ok(object.get(lower).or_else(|| object.get(upper)))
    }

    fn visit(
        object: &Map<String, Value>,
        name: &str,
        parent_id: Option<&str>,
        path: &str,
        output: &mut Vec<Value>,
    ) -> Result<()> {
        if object.contains_key("id") && object.contains_key("$id") {
            bail!("Model JSON instance '{path}' declares both id and $id");
        }
        let id = match object.get("id").or_else(|| object.get("$id")) {
            Some(value) => value
                .as_str()
                .filter(|value| !value.is_empty())
                .with_context(|| {
                    format!("Model JSON instance '{path}' id must be a non-empty string")
                })?
                .to_string(),
            None => projection_settings_id("rojo-model-json", path),
        };
        let class_name = match field(object, "className", "ClassName", path)? {
            Some(value) => value
                .as_str()
                .filter(|value| !value.is_empty())
                .with_context(|| {
                    format!("Model JSON instance '{path}' className must be a non-empty string")
                })?,
            None => "Folder",
        };
        let mut properties = match field(object, "properties", "Properties", path)? {
            Some(value) => value.as_object().cloned().with_context(|| {
                format!("Model JSON instance '{path}' properties must be an object")
            })?,
            None => Map::new(),
        };
        let mut attributes = match field(object, "attributes", "Attributes", path)? {
            Some(value) => value.as_object().cloned().with_context(|| {
                format!("Model JSON instance '{path}' attributes must be an object")
            })?,
            None => Map::new(),
        };
        take_record_properties(&mut properties, &mut attributes);
        let tags = match field(object, "tags", "Tags", path)? {
            Some(value) => value
                .as_array()
                .with_context(|| format!("Model JSON instance '{path}' tags must be an array"))?
                .iter()
                .enumerate()
                .map(|(index, value)| {
                    value
                        .as_str()
                        .filter(|value| !value.is_empty())
                        .map(|value| Value::String(value.to_string()))
                        .with_context(|| {
                            format!(
                                "Model JSON instance '{path}' tag {index} must be a non-empty string"
                            )
                        })
                })
                .collect::<Result<Vec<_>>>()?,
            None => Vec::new(),
        };
        output.push(json!({
            "id": id,
            "name": name,
            "className": class_name,
            "parentId": parent_id,
            "properties": properties,
            "attributes": attributes,
            "tags": tags,
        }));
        if let Some(children) = field(object, "children", "Children", path)? {
            let children = children
                .as_array()
                .context("Model JSON Children must be an array")?;
            for (index, child) in children.iter().enumerate() {
                let child = child
                    .as_object()
                    .context("Model JSON children must be objects")?;
                let child_path = format!("{path}/child[{index}]");
                // One without a name is called by its class, as in Studio.
                let named = field(child, "name", "Name", &child_path)?.or(field(
                    child,
                    "properties",
                    "Properties",
                    &child_path,
                )?
                .and_then(|properties| properties.get("Name")));
                let child_name = match named {
                    None => field(child, "className", "ClassName", &child_path)?
                        .and_then(Value::as_str)
                        .or(Some("Folder")),
                    Some(name) => name.as_str(),
                };
                let child_name = child_name
                    .filter(|name| !name.is_empty())
                    .with_context(|| {
                        format!("Model JSON child {index} name must be a non-empty string")
                    })?;
                visit(
                    child,
                    child_name,
                    Some(&id),
                    &format!("{path}/{index}:{child_name}"),
                    output,
                )?;
            }
        }
        Ok(())
    }

    let name = target.last().context("Model JSON target has no name")?;
    let mut output = Vec::new();
    visit(root, name, None, &target.join("/"), &mut output)?;
    Ok(output)
}

fn stabilize_model_json_reference_indices(
    record: &mut Map<String, Value>,
    ids: &[String],
) -> Result<()> {
    fn selector(object: &Map<String, Value>, name: &str) -> Result<Option<String>> {
        object
            .get(name)
            .map(|value| {
                value
                    .as_str()
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
                    .with_context(|| format!("Ref {name} must be a non-empty string"))
            })
            .transpose()
    }

    fn visit(value: &mut Value, ids: &[String]) -> Result<()> {
        match value {
            Value::Array(values) => {
                for value in values {
                    visit(value, ids)?;
                }
            }
            Value::Object(object) => {
                if is_reference_object(object) {
                    let mut resolved = selector(object, "settingsId")?;
                    if let Some(instance_id) = selector(object, "instanceId")? {
                        if resolved.as_ref().is_some_and(|id| id != &instance_id) {
                            bail!("Ref settingsId and instanceId identify different instances");
                        }
                        resolved = Some(instance_id);
                    }
                    if let Some(value) = object.get("instanceIndex") {
                        let index = value
                            .as_u64()
                            .and_then(|index| usize::try_from(index).ok())
                            .and_then(|index| index.checked_sub(1))
                            .context("Ref instanceIndex must be a valid 1-based index")?;
                        let id = ids.get(index).with_context(|| {
                            format!("Ref instanceIndex {} is out of range", index + 1)
                        })?;
                        if resolved.as_ref().is_some_and(|resolved| resolved != id) {
                            bail!("Ref stable id and instanceIndex identify different instances");
                        }
                        resolved = Some(id.clone());
                    }
                    if let Some(id) = resolved {
                        object.insert("settingsId".to_string(), Value::String(id));
                        object.remove("instanceId");
                    }
                    object.remove("instanceIndex");
                }
                for value in object.values_mut() {
                    visit(value, ids)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    for value in record.values_mut() {
        visit(value, ids)?;
    }
    Ok(())
}

pub(super) fn contains_reference_value(value: &Value) -> bool {
    match value {
        Value::Array(values) => values.iter().any(contains_reference_value),
        Value::Object(object) => {
            is_reference_object(object) || object.values().any(contains_reference_value)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crate::settings::bytecode::SettingsBytecode;

    use super::*;
    use crate::settings::bytecode::SETTINGS_BINARY_VERSION;

    #[test]
    fn a_model_root_id_leaves_references_into_other_services_alone() {
        let stage = crate::system::files::create_unique_directory(
            &std::env::temp_dir(),
            "renium-model-json-references-",
        )
        .unwrap();
        let instance = |id: &str, name: &str, class_name: &str, value: Option<Value>| {
            let mut instance = SettingsBytecodeInstance::new(
                id.to_string(),
                name.to_string(),
                class_name.to_string(),
                (class_name != "Workspace").then_some(0),
            );
            if let Some(value) = value {
                instance.properties.insert("Value".to_string(), value);
            }
            instance
        };
        let reference = |service: &str, name: &str| {
            json!({
                "_type": "Ref",
                "settingsId": "2",
                "pathSegments": [service, name],
                "pathOrdinals": [1, 1],
            })
        };
        // Workspace.Kit and ReplicatedStorage.Target are both `2`, each in
        // its own store.
        let outside = reference("ReplicatedStorage", "Target");
        let settings_path = service_settings_path(&stage.join("Workspace"));
        fs::create_dir_all(settings_path.parent().unwrap()).unwrap();
        SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![
                instance("ws", "Workspace", "Workspace", None),
                instance("2", "Kit", "Folder", None),
                instance("out", "Outside", "ObjectValue", Some(outside.clone())),
                instance(
                    "in",
                    "Inside",
                    "ObjectValue",
                    Some(reference("Workspace", "Kit")),
                ),
            ],
        }
        .write_file(&settings_path)
        .unwrap();
        let source = stage.join("kit.model.json");
        fs::write(&source, r#"{"id": "kit-root", "className": "Folder"}"#).unwrap();
        stage_model_json(
            &stage,
            &["Workspace".to_string(), "Kit".to_string()],
            &source,
        )
        .unwrap();
        let mut document = SettingsBytecode::read_file(&settings_path).unwrap();
        crate::settings::equivalence::stabilize_settings_reference_ids(&mut document);
        let _ = fs::remove_dir_all(&stage);
        assert_eq!(document.instances[1].settings_id, "kit-root");
        assert_eq!(document.instances[2].properties["Value"], outside);
        assert_eq!(
            document.instances[3].properties["Value"]["settingsId"],
            "kit-root"
        );
    }
}
