use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};

use crate::editor::paths::document_instance_index_by_path_unique;
use crate::settings::bytecode::SettingsBytecode;
use crate::settings::instance::{
    self as instance_api, InstanceSelector, PropertyPredicate, PropertyScope,
};

pub(crate) fn bytecode_selector_specified(
    index: Option<usize>,
    settings_id: Option<&str>,
    name: Option<&str>,
    class_name: Option<&str>,
) -> bool {
    index.is_some()
        || settings_id.is_some_and(|value| !value.is_empty())
        || name.is_some_and(|value| !value.is_empty())
        || class_name.is_some_and(|value| !value.is_empty())
}

/// The name of the service a store describes: its single root instance.
pub(crate) fn document_root_service_name(document: &SettingsBytecode) -> &str {
    document
        .instances
        .iter()
        .find(|instance| instance.parent_index.is_none())
        .map_or("", |instance| instance.name.as_str())
}

/// Resolves the target form every store command accepts: an instance name
/// when it is unique in the store, otherwise a dotted path with optional
/// `Name[n]` ordinals or a JSON string array.
pub(crate) fn resolve_document_target(document: &SettingsBytecode, raw: &str) -> Result<usize> {
    let raw = raw.trim();
    if raw.is_empty() {
        bail!("Target cannot be empty");
    }
    let service = document_root_service_name(document);
    if let Some((segments, ordinals)) = target_path(raw, service)? {
        return document_instance_index_by_path_unique(document, &segments, &ordinals);
    }
    let named = document
        .instances
        .iter()
        .enumerate()
        .filter_map(|(index, instance)| (instance.name == raw).then_some(index))
        .collect::<Vec<_>>();
    let named = prefer_shallowest(document, &named);
    match named.len() {
        1 => Ok(named[0]),
        0 => bail!("No matching instance path: {service}.{raw}"),
        count => bail!(
            "{count} instances are named {raw:?}; give a dotted path such as Parent.{raw}, -i ID or -x INDEX"
        ),
    }
}

/// The names and numbers of a target that is a path, from `service` down;
/// None for one that is a single name.
pub(crate) fn target_path(raw: &str, service: &str) -> Result<Option<(Vec<String>, Vec<usize>)>> {
    let bracketed = raw.starts_with('[');
    if !bracketed && !raw.ends_with(']') && !raw.contains(['/', '\\', '.']) {
        return Ok(None);
    }
    let (names, mut ordinals) = if bracketed {
        (super::parse_bracket_path_segments(raw)?, Vec::new())
    } else {
        super::split_inline_ordinals(super::high_level_split_path(raw))
    };
    let segments = super::ensure_bytecode_service_path_segments(&names, service);
    if !ordinals.is_empty() && segments.len() > names.len() {
        ordinals.insert(0, 1);
    }
    Ok(Some((segments, ordinals)))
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

/// A settings ID (`editor:5b78`) or any target form `resolve_document_target` takes.
/// Resolves a store ID exactly as other commands print it, falling back to a
/// name or dotted path; IDs are plain hex in stores written by `pi`, so the
/// shape of the text cannot decide which it is.
pub(crate) fn resolve_document_id_or_target(
    document: &SettingsBytecode,
    raw: &str,
) -> Result<usize> {
    let raw = raw.trim();
    if let Some(index) = document
        .instances
        .iter()
        .position(|instance| instance.settings_id == raw)
    {
        return Ok(index);
    }
    if raw.contains(':') {
        bail!("No instance with id {raw}");
    }
    resolve_document_target(document, raw)
}

pub(crate) fn bytecode_selector<'a>(
    index: Option<usize>,
    settings_id: Option<&'a str>,
    name: Option<&'a str>,
    class_name: Option<&'a str>,
) -> Result<InstanceSelector<'a>> {
    let mut selector = None;
    let mut count = 0;
    if let Some(index) = index {
        selector = Some(InstanceSelector::Index(index));
        count += 1;
    }
    if let Some(settings_id) = settings_id.filter(|value| !value.is_empty()) {
        selector = Some(InstanceSelector::SettingsId(settings_id));
        count += 1;
    }
    match (
        name.filter(|value| !value.is_empty()),
        class_name.filter(|value| !value.is_empty()),
    ) {
        (Some(name), Some(class_name)) => {
            selector = Some(InstanceSelector::NameAndClassName(name, class_name));
            count += 1;
        }
        (Some(name), None) => {
            selector = Some(InstanceSelector::Name(name));
            count += 1;
        }
        (None, Some(class_name)) => {
            selector = Some(InstanceSelector::ClassName(class_name));
            count += 1;
        }
        (None, None) => {}
    }
    match (count, selector) {
        (1, Some(selector)) => Ok(selector),
        (0, _) => bail!(
            "Select the instance: a name or dotted path (Lobby.Door), -i ID, -x INDEX, -n NAME or -c CLASS"
        ),
        _ => bail!("Provide only one selector; --name and --class-name may be combined"),
    }
}

#[derive(Clone, Copy)]
pub(crate) struct BytecodeInstanceTarget<'a> {
    pub(crate) path_segments: Option<&'a [String]>,
    pub(crate) path_ordinals: &'a [usize],
    pub(crate) index: Option<usize>,
    pub(crate) settings_id: Option<&'a str>,
    pub(crate) name: Option<&'a str>,
    pub(crate) class_name: Option<&'a str>,
}

pub(crate) fn resolve_bytecode_instance_index(
    document: &SettingsBytecode,
    target: BytecodeInstanceTarget<'_>,
    not_found: &str,
) -> Result<usize> {
    if let Some(path_segments) = target.path_segments {
        if bytecode_selector_specified(
            target.index,
            target.settings_id,
            target.name,
            target.class_name,
        ) {
            bail!("--path-segments-json cannot be combined with another selector");
        }
        return document_instance_index_by_path_unique(
            document,
            path_segments,
            target.path_ordinals,
        );
    }
    let selector = bytecode_selector(
        target.index,
        target.settings_id,
        target.name,
        target.class_name,
    )?;
    instance_api::find_unique_instance_index(document, selector)?
        .ok_or_else(|| anyhow::anyhow!(not_found.to_string()))
}

pub(crate) fn bytecode_parent_index(
    document: &SettingsBytecode,
    no_parent: bool,
    index: Option<usize>,
    settings_id: Option<&str>,
    name: Option<&str>,
    class_name: Option<&str>,
) -> Result<Option<usize>> {
    let parent_target = settings_id.map(str::trim).filter(|value| !value.is_empty());
    if no_parent {
        if bytecode_selector_specified(index, parent_target, name, class_name) {
            bail!("--no-parent cannot be combined with a parent selector");
        }
        if document.instances.is_empty() {
            return Ok(None);
        }
    }
    if parent_target.is_some() && index.is_some() {
        bail!("Provide only one parent selector");
    }
    let resolved_parent = parent_target
        .map(|raw| resolve_document_id_or_target(document, raw))
        .transpose()?;
    let (index, settings_id) = if resolved_parent.is_some() {
        (resolved_parent, None)
    } else {
        (index, settings_id)
    };

    let specified = bytecode_selector_specified(index, settings_id, name, class_name);
    if specified {
        let selector = bytecode_selector(index, settings_id, name, class_name)?;
        return instance_api::find_unique_instance_index(document, selector)?
            .map(Some)
            .ok_or_else(|| anyhow::anyhow!("Parent instance was not found"));
    }

    document
        .instances
        .iter()
        .position(|instance| instance.parent_index.is_none())
        .map(Some)
        .ok_or_else(|| anyhow::anyhow!("Cannot infer parent for empty settings bytecode"))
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

#[cfg(test)]
mod selector_tests {
    use super::*;

    fn store(ids: &[(&str, &str, Option<usize>)]) -> SettingsBytecode {
        let mut document = SettingsBytecode {
            version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
            instances: Vec::new(),
        };
        for (id, name, parent) in ids {
            document
                .instances
                .push(crate::settings::bytecode::SettingsBytecodeInstance::new(
                    (*id).into(),
                    (*name).into(),
                    "Folder".into(),
                    *parent,
                ));
        }
        document
    }

    #[test]
    fn ids_resolve_exactly_before_names_and_paths() {
        let document = store(&[
            ("1", "ServerStorage", None),
            ("a8d7", "Cars", Some(0)),
            ("10b76", "Public", Some(0)),
            ("editor:3", "Cars", Some(2)),
        ]);
        assert_eq!(resolve_document_id_or_target(&document, "a8d7").unwrap(), 1);
        assert_eq!(
            resolve_document_id_or_target(&document, " 10b76 ").unwrap(),
            2
        );
        assert_eq!(
            resolve_document_id_or_target(&document, "editor:3").unwrap(),
            3
        );
        assert_eq!(
            resolve_document_id_or_target(&document, "Public").unwrap(),
            2
        );
        assert_eq!(
            resolve_document_id_or_target(&document, "Public.Cars").unwrap(),
            3
        );
        assert_eq!(resolve_document_id_or_target(&document, "Cars").unwrap(), 1);
        assert!(resolve_document_id_or_target(&document, "editor:9").is_err());
        assert!(resolve_document_id_or_target(&document, "ffff").is_err());
    }
}
