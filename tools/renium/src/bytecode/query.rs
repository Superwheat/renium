use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};

use crate::settings::bytecode::SettingsBytecode;
use crate::settings::instance::{PropertyPredicate, PropertyScope};

/// The name of the service a store describes: its single root instance.
pub(crate) fn document_root_service_name(document: &SettingsBytecode) -> &str {
    document
        .instances
        .iter()
        .find(|instance| instance.parent_index.is_none())
        .map_or("", |instance| instance.name.as_str())
}

/// Among instances sharing a name, the one nearest the service when it is
/// alone at that depth: `Misc` means `ReplicatedStorage.Misc`, not a frame
/// six levels down that happens to share the name. Several at the same
/// smallest depth stay ambiguous.
pub(crate) fn prefer_shallowest(document: &SettingsBytecode, indices: &[usize]) -> Vec<usize> {
    if indices.len() < 2 {
        return indices.to_vec();
    }
    let depth = |mut index: usize| {
        let mut depth = 0;
        while let Some(parent) = document.instances[index].parent_index
            && depth < document.instances.len()
        {
            depth += 1;
            index = parent;
        }
        depth
    };
    let depths = indices
        .iter()
        .map(|&index| depth(index))
        .collect::<Vec<_>>();
    let nearest = depths.iter().copied().min().unwrap_or(0);
    let shallow = indices
        .iter()
        .zip(&depths)
        .filter(|(_, depth)| **depth == nearest)
        .map(|(index, _)| *index)
        .collect::<Vec<_>>();
    if shallow.len() == 1 {
        shallow
    } else {
        indices.to_vec()
    }
}

pub(crate) fn parse_property_scope(raw: &str) -> Result<PropertyScope> {
    match raw.to_ascii_lowercase().as_str() {
        "auto" => Ok(PropertyScope::Auto),
        "metadata" | "meta" => Ok(PropertyScope::Metadata),
        "property" | "prop" => Ok(PropertyScope::Property),
        "attribute" | "attr" => Ok(PropertyScope::Attribute),
        other => bail!("Invalid property scope: {other}"),
    }
}

pub(crate) fn parse_property_predicates(raw: &[String]) -> Result<Vec<PropertyPredicate>> {
    raw.iter()
        .map(|item| {
            if let Some((name, value)) = item.split_once('=') {
                let value = serde_json::from_str(value).unwrap_or_else(|_| value.into());
                Ok(PropertyPredicate::equals(name.trim(), value))
            } else {
                Ok(PropertyPredicate::exists(item.trim()))
            }
        })
        .collect()
}

pub(crate) fn parse_property_assignments(raw: &[String]) -> Result<Map<String, Value>> {
    let mut out = Map::new();
    for item in raw {
        let Some((name, value)) = item.split_once('=') else {
            bail!("Expected NAME=JSON assignment: {item}");
        };
        let name = name.trim();
        if name.is_empty() {
            bail!("Property assignment name cannot be empty: {item}");
        }
        let value: Value = serde_json::from_str(value)
            .with_context(|| format!("Invalid assignment JSON value in {item}"))?;
        out.insert(name.to_string(), value);
    }
    Ok(out)
}
