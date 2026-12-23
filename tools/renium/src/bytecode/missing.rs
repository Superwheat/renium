use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use rbx_dom_weak::types::VariantType;
use rbx_reflection::{DataType, PropertyKind, PropertySerialization};
use serde_json::json;

use super::edit::{luau_string_list, store_index_at_segments};
use super::query::document_root_service_name;
use super::target::{Target, last_on_the_way};
use super::{FolderSpellings, SourcePathsBefore};
use crate::editor::paths::{
    build_editor_instance_paths_for_indices, build_editor_source_paths_by_index,
};
use crate::project::config;
use crate::settings::bytecode::SettingsBytecode;
use crate::settings::instance::{self as instance_api, AddInstanceSpec};

/// Gives each of `paths` as the base64 text of a model with the instance in
/// it, or false where Studio has none. A container Studio makes itself is no
/// part of its model, which holds its children alone.
const SERIALIZED: &str = r"
local out = table.create(#paths, false)
for index, names in paths do
	local ok, inst = pcall(game.FindService, game, names[1])
	if not ok then inst = nil end
	for depth = 2, #names do
		local found
		for _, child in inst and inst:GetChildren() or {} do
			if child.Name ~= names[depth] then continue end
			if found then error(`{inst:GetFullName()} has several children named {child.Name}`, 0) end
			found = child
		end
		inst = found
	end
	if not inst then continue end
	local roots = if containers[index] then inst:GetChildren() else { inst }
	if containers[index] and (next(inst:GetAttributes()) or inst:GetTags()[1]) then
		error(`{inst:GetFullName()} has attributes or tags`, 0)
	end
	if #roots == 0 then continue end
	local inside = {}
	for _, root in roots do
		inside[root] = true
		for _, item in root:GetDescendants() do inside[item] = true end
	end
	for item in inside do
		if item.ClassName == 'PackageLink' then error(`{item.Parent:GetFullName()} is a package`, 0) end
		if not item.Archivable then error(`{item:GetFullName()} is not Archivable`, 0) end
		for class, properties in references do
			if not item:IsA(class) then continue end
			for _, property in properties do
				local ok, value = pcall(function() return item[property] end)
				if ok and value and not inside[value] then
					error(`{item:GetFullName()}.{property} leads outside it`, 0)
				end
			end
		end
	end
	local model = game:GetService('SerializationService'):SerializeInstancesAsync(roots)
	out[index] = buffer.tostring(game:GetService('EncodingService'):Base64Encode(model))
end
return out";

/// Adds to a store the instances that `parents`, paths of parents an edit
/// names, need and it lacks, as far as something else than the edit makes
/// them: the containers Studio makes in every place, and what the open place
/// has there, whole. Nothing the store or a script file holds changes. What
/// Studio cannot give whole is refused.
pub(crate) fn add_missing_parents(
    settings_file: &Path,
    parents: &[&str],
    pushes: bool,
) -> Result<()> {
    let document = if settings_file.exists() {
        SettingsBytecode::read_structure_file(settings_file)?
    } else {
        super::add_batch::new_store_document(settings_file, "")?
    };
    let missing = parents
        .iter()
        .filter_map(|parent| first_missing(&document, parent))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let Some(service) = missing.first().map(|path| path[0].as_str()) else {
        return Ok(());
    };
    let mapped = (crate::project::storage::project_of(settings_file))
        .map_or_else(Vec::new, |(root, ..)| {
            crate::project::storage::mapped_stores(&root)
        });
    let above = crate::project::storage::names_above(settings_file);
    let in_studio = (missing.iter())
        .map(|path| above.iter().chain(path).cloned().collect::<Vec<_>>())
        .collect::<Vec<_>>();
    for path in &in_studio {
        let folder = (mapped.iter())
            .find(|(target, _)| target.starts_with(path) || path.starts_with(target));
        if let Some((target, _)) = folder {
            bail!(
                "{} is not in this store; the project file maps {} to a folder with a store of its own. `rbx cp` and `rbx mv` put an instance there, `rbx pl -s {}` pulls what only Studio has",
                path.join("."),
                target.join("."),
                path[0]
            );
        }
    }
    let mut containers = Vec::with_capacity(missing.len());
    for path in &missing {
        let label = path.join(".");
        let container = config::engine_container_class(&label);
        if container.is_none()
            && path.len() == 2
            && crate::roblox::services::is_engine_managed_container(service, &path[1])
        {
            bail!("{label} is not in the project files; `rbx pl -s {service}` pulls it");
        }
        containers.push(container);
    }
    let unread = || {
        let labels = missing.iter().map(|path| path.join("."));
        format!(
            "{} is not in the project files and could not be read from Studio alone; `rbx pl -s {service}` pulls the service",
            labels.collect::<Vec<_>>().join(" or ")
        )
    };
    let models =
        models_in_studio(settings_file, &in_studio, &containers, pushes).with_context(unread)?;
    if containers.iter().all(Option::is_none) && models.iter().all(Option::is_none) {
        return Ok(());
    }

    super::ensure_service_store_exists(settings_file, service)?;
    let _lock = super::acquire_settings_file_lock(settings_file)?;
    // What the script files alone name comes from Studio whole here.
    let read = crate::settings::bytecode::property_edit::read_for_structural_edit(settings_file)?;
    let (mut document, mut stored) = super::with_script_contexts(read)?;
    let rows = (0..document.instances.len()).collect::<Vec<_>>();
    stored.give(&mut document, &rows, "UniqueId")?;
    let service_dir = crate::project::storage::source_directory(settings_file);
    let before = SourcePathsBefore::capture(
        &document,
        &build_editor_source_paths_by_index(&document, service, &service_dir),
    );
    let links = super::store_link_enforcement(settings_file, false)?;
    let mut sources = BTreeMap::new();
    let mut brought = Vec::new();
    for ((path, container), model) in missing.iter().zip(containers).zip(models) {
        let (mut parent, lacking) = store_index_at_segments(&document, &path[1..])?;
        if lacking.len() != 1
            || super::reject_read_only_link_edit(&links, &document, service, parent).is_err()
        {
            continue;
        }
        if let Some(class) = container {
            let spec = AddInstanceSpec::new(None, path[1].clone(), class.to_string(), Some(parent));
            parent = instance_api::add_instance(&mut document, spec)?.index;
        }
        if let Some(model) = model {
            let dom = rbx_binary::from_reader(model.as_slice()).with_context(unread)?;
            let imported = crate::rbx::model::import_rbx_dom_into_document(
                &mut document,
                Some(settings_file),
                service,
                &dom,
                Some(parent),
            )?;
            sources.extend(imported.source_by_settings_id);
            brought.push(path.join("."));
        }
    }
    let mut writes = BTreeMap::new();
    let mut removals = Vec::new();
    let paths = super::collect_source_path_updates(
        &before,
        &document,
        service,
        &service_dir,
        &mut writes,
        &mut removals,
    )?;
    let mut kept = 0;
    for (instance, path) in document.instances.iter().zip(paths) {
        let (Some(source), Some(path)) = (sources.remove(&instance.settings_id), path) else {
            continue;
        };
        if !path.exists() {
            writes.insert(path, source);
        } else if fs::read(&path).with_context(|| format!("Failed to read {}", path.display()))?
            != source
        {
            kept += 1;
        }
    }
    writes.insert(
        settings_file.to_path_buf(),
        stored.encode_restructured(&document)?,
    );
    FolderSpellings::respell(&writes, &removals, &[]).apply(&writes, &removals)?;
    if !brought.is_empty() {
        let kept = if kept == 0 {
            String::new()
        } else {
            format!(" and kept {kept} script file(s) that Studio has with other text")
        };
        eprintln!(
            "[renium] only Studio had {}; added it to the project files{kept}",
            brought.join(" and ")
        );
    }
    Ok(())
}

/// The names from the service down to the first instance on the way to `raw`
/// that the store lacks. None when it holds them all, and for a target that
/// is no plain path.
fn first_missing(document: &SettingsBytecode, raw: &str) -> Option<Vec<String>> {
    let raw = raw.trim();
    let named = Target::id(raw).matches(document).ok()?;
    if !named.is_empty() || !raw.starts_with('[') && raw.contains([':', '[']) {
        return None;
    }
    let (last, rest) = last_on_the_way(document, raw).ok()?;
    let service = document_root_service_name(document);
    let mut path = build_editor_instance_paths_for_indices(document, service, &[last]);
    let mut names = path.remove(&last)?.path_segments;
    names.push(rest.names().into_iter().next()?);
    Some(names)
}

/// The instances at `paths` as models from the open place, each None where it
/// has none or no Studio is connected. Without `pushes`, only a daemon that
/// runs already is asked.
fn models_in_studio(
    settings_file: &Path,
    paths: &[Vec<String>],
    containers: &[Option<&str>],
    pushes: bool,
) -> Result<Vec<Option<Vec<u8>>>> {
    if !crate::daemon::can_ask_daemon(pushes) {
        return Ok(vec![None; paths.len()]);
    }
    let project = config::try_load_project(None, settings_file.parent())?;
    let containers = containers.iter().map(Option::is_some).collect::<Vec<_>>();
    let answer = crate::daemon::daemon_control_request(
        crate::automation::op::LUAU,
        project.as_ref().map(|loaded| loaded.root.as_path()),
        json!({
            "code": serialize_luau(paths, &containers)?,
            "edit": true,
            "bridgeWaitSeconds": if pushes { 8.0 } else { 1.0 },
            "bridgePorts": "8781,8782",
        }),
        false,
    );
    let answer = match answer {
        Err(error) if crate::automation::script_edit::no_studio(&error) => {
            return Ok(vec![None; paths.len()]);
        }
        answer => answer?,
    };
    answer["results"][0]
        .as_array()
        .filter(|models| models.len() == paths.len())
        .context("Studio gave no answer")?
        .iter()
        .map(|model| model.as_str().map(base64::decode).transpose())
        .collect::<Result<_, _>>()
        .context("Studio sent a damaged model")
}

pub(crate) fn serialize_luau(paths: &[Vec<String>], containers: &[bool]) -> Result<String> {
    let database = rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
    let mut references = Vec::new();
    for (class, descriptor) in &database.classes {
        let names = descriptor
            .properties
            .values()
            .filter(|property| {
                matches!(property.data_type, DataType::Value(VariantType::Ref))
                    && matches!(
                        property.kind,
                        PropertyKind::Canonical {
                            serialization: PropertySerialization::Serializes
                                | PropertySerialization::SerializesAs(_)
                        }
                    )
            })
            .map(|property| property.name.to_string())
            .collect::<Vec<_>>();
        if !names.is_empty() {
            references.push(format!("{class} = {}", luau_string_list(&names)));
        }
    }
    let paths = paths.iter().map(|path| luau_string_list(path));
    let containers = containers.iter().map(bool::to_string);
    Ok(format!(
        "local paths, containers, references = {{{}}}, {{{}}}, {{{}}}{SERIALIZED}",
        paths.collect::<Vec<_>>().join(", "),
        containers.collect::<Vec<_>>().join(", "),
        references.join(", ")
    ))
}
