use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use rbx_dom_weak::types::VariantType;
use rbx_reflection::{DataType, PropertyKind, PropertySerialization};
use serde_json::{Value, json};

use super::edit::{luau_string_list, store_index_at_segments};
use super::query::document_root_service_name;
use super::target::{Route, Shared, Target, last_on_the_way};
use super::{FolderSpellings, HeldStores, SourcePathsBefore};
use crate::editor::paths::{
    build_editor_instance_paths_for_indices, build_editor_source_paths_by_index,
};
use crate::project::config;
use crate::roblox::services::container_class;
use crate::settings::bytecode::SettingsBytecode;
use crate::settings::bytecode::property_edit::{RetainedPropertyColumns, read_for_structural_edit};
use crate::settings::instance::{self as instance_api, AddInstanceSpec};
use crate::system::files::is_gone;

/// Gives each of `paths` as the base64 text of a model with the instance in
/// it, or false where Studio has none, or why it cannot, in `refused`. A
/// container Studio makes itself is no part of its model, which holds its
/// children alone.
const SERIALIZED: &str = r"
local function hasOwnValues(container)
	for _, property in game:GetService('ReflectionService'):GetPropertiesOfClass(container.ClassName) do
		local ok, modified = pcall(container.IsPropertyModified, container, property.Name)
		if ok and modified and property.Name ~= 'Parent' then return true end
	end
	return next(container:GetAttributes()) or container:GetTags()[1] or container:IsA('Terrain') and container:CountCells() > 0
end
local out = table.create(#paths, false)
local ok, refused = pcall(function()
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
		if containers[index] and hasOwnValues(inst) then
			error(`{inst:GetFullName()} has values of its own`, 0)
		end
		if #roots == 0 then continue end
		local inside = {}
		for _, root in roots do
			inside[root] = true
			for _, item in root:GetDescendants() do inside[item] = true end
		end
		for item in inside do
			if item.ClassName == 'PackageLink' then error(`{item.Parent:GetFullName()} is a package`, 0) end
			-- A Humanoid gets its Status from the engine, and no file holds it.
			if not item.Archivable and item.ClassName ~= 'Status' then error(`{item:GetFullName()} is not Archivable`, 0) end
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
end)
return if ok then out else { refused = refused }";

/// A store under its lock, as an edit of its instances reads it.
pub(crate) type OpenStore = (HeldStores, (SettingsBytecode, RetainedPropertyColumns));

/// `add_missing` of the parents an edit names, which tells what came in.
pub(crate) fn add_missing_parents(
    settings_file: &Path,
    parents: &[&str],
    pushes: bool,
) -> Result<()> {
    if let Some(added) = add_missing(settings_file, parents, pushes)? {
        eprintln!("[renium] only Studio had {added}");
    }
    Ok(())
}

/// Locks the store that gets an instance under `parent`, and reads it as
/// `read_store_for_structure` does. A parent it lacks is made before.
pub(crate) fn open_for_child(
    settings_file: &Path,
    service_hint: &str,
    parent: Option<&str>,
    pushes: bool,
) -> Result<OpenStore> {
    let open = || -> Result<OpenStore> {
        let lock = super::lock_or_create_service_store(settings_file, service_hint)?;
        Ok((lock, read_for_structural_edit(settings_file)?))
    };
    let mut store = match parent {
        Some(_) if is_gone(settings_file) => None,
        _ => Some(open()?),
    };
    let lacks = |(_, (document, _)): &OpenStore, parent: &str| {
        let found = Target::id(parent.trim()).matches(document, Shared::Refused);
        found.map_or(true, |found| found.is_empty())
    };
    if let Some(parent) = parent
        && store.as_ref().is_none_or(|store| lacks(store, parent))
    {
        drop(store.take());
        add_missing_parents(settings_file, &[parent], pushes)?;
        super::edit::make_parent_folders(settings_file, parent)?;
    }
    let (lock, read) = store.map_or_else(open, Ok)?;
    Ok((lock, super::read_store_for_edit(settings_file, read)?))
}

/// Whether every place has what `raw` leads to in `service`: the service
/// itself, or a container Roblox makes in it.
pub(crate) fn stands_in_every_place(service: &str, raw: &str) -> bool {
    let path = Route::of(raw.trim());
    let below = path.below(service).unwrap_or(Some(path));
    below.is_none_or(|path| {
        let first = path.names().into_iter().next();
        first.is_some_and(|name| container_class(service, &name) != "Folder")
    })
}

/// Refuses a new instance under the name of a container that Roblox makes in
/// the service `parent`: a second one of that name runs nothing.
pub(crate) fn reject_second_container(
    document: &SettingsBytecode,
    parent: usize,
    name: &str,
    class_name: &str,
) -> Result<()> {
    let service = document.instances[parent].class_name.as_str();
    let container = container_class(service, name);
    if service != "Workspace"
        && container != "Folder"
        && ["Folder", container].contains(&class_name)
    {
        bail!(
            "Every place has {service}.{name} already: `rbx ba {service}.{name} -n NAME -c CLASS` puts an instance into it"
        );
    }
    Ok(())
}

/// Readies a store for an edit of `targets`, or of the service where there
/// are none, as far as those stand in every place: a project that began as
/// files lacks them until then.
pub(crate) fn add_engine_instances(
    settings_file: &Path,
    targets: &[&str],
    pushes: bool,
) -> Result<()> {
    let service = crate::project::storage::store_service_name(settings_file).unwrap_or_default();
    let everywhere = |target: &&str| stands_in_every_place(&service, target);
    let (inside, others) = (targets.iter().copied()).partition::<Vec<_>, _>(everywhere);
    if !inside.is_empty() {
        add_missing_parents(settings_file, &inside, pushes)?;
    }
    let Some(other) = others.first() else {
        return match is_gone(settings_file) {
            true => super::lock_or_create_service_store(settings_file, &service).map(drop),
            false => Ok(()),
        };
    };
    let of_service = crate::project::storage::service_of_store(settings_file);
    if super::find_service_store(settings_file).is_err()
        && of_service.is_some_and(|service| super::check_service(&service).is_ok())
    {
        let document = super::add_batch::new_store_document(settings_file, "")?;
        return Err(Target::path(other).missing(&document, settings_file));
    }
    Ok(())
}

/// Adds to a store the instance a command just made at `path` in the open
/// place.
pub(crate) fn add_from_studio(settings_file: &Path, path: &str) -> Result<()> {
    if path.ends_with(']') {
        let service = crate::project::storage::service_of_store(settings_file);
        bail!(
            "{path} has a sibling of its name; `rbx pl -s {}` brings it into the project files",
            service.unwrap_or_default()
        );
    }
    add_missing(settings_file, &[path], true).map(drop)
}

/// Adds to a store the instances that `paths` name and it lacks, or the first
/// ones on the way to them, as far as something else than an edit makes them:
/// the containers Studio makes in every place, and what the open place has
/// there, whole. Nothing the store or a script file holds changes. What
/// Studio cannot give whole is refused. Says what came from Studio.
fn add_missing(settings_file: &Path, paths: &[&str], pushes: bool) -> Result<Option<String>> {
    let document = if is_gone(settings_file) {
        super::add_batch::new_store_document(settings_file, "")?
    } else {
        SettingsBytecode::read_structure_file(settings_file)?
    };
    let missing = paths
        .iter()
        .filter_map(|path| first_missing(&document, path))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let Some(service) = missing.first().map(|path| path[0].as_str()) else {
        return Ok(None);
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
        let folder = (mapped.iter()).find(|(target, _)| {
            target.starts_with(path) || path.starts_with(target) && target.len() > above.len() + 1
        });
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
    for path in &in_studio {
        containers.push(config::engine_container_class(&path.join(".")));
    }
    let unread = || {
        let labels = in_studio.iter().map(|path| path.join("."));
        format!(
            "{} is not in the project files and could not be read from Studio alone; `rbx pl -s {}` pulls the service",
            labels.collect::<Vec<_>>().join(" or "),
            in_studio[0][0]
        )
    };
    let models =
        models_in_studio(settings_file, &in_studio, &containers, pushes).with_context(unread)?;
    if containers.iter().all(Option::is_none) && models.iter().all(Option::is_none) {
        return Ok(None);
    }

    let _lock = super::lock_or_create_service_store(settings_file, service)?;
    // What the script files alone name comes from Studio whole here.
    let read = read_for_structural_edit(settings_file)?;
    let (mut document, stored) = super::with_script_contexts(read)?;
    let held = stored.unique_ids(&document)?;
    let service_dir = crate::project::storage::source_directory(settings_file);
    let before = SourcePathsBefore::capture(
        &document,
        &build_editor_source_paths_by_index(&document, service, &service_dir),
    );
    let links = super::store_link_enforcement(settings_file, false)?;
    let mut sources = BTreeMap::new();
    let mut brought = Vec::new();
    for (((path, container), model), place) in
        missing.iter().zip(containers).zip(models).zip(&in_studio)
    {
        let (mut parent, lacking) = store_index_at_segments(&document, &path[1..])?;
        if lacking.len() != 1
            || super::reject_read_only_link_edit(&links, &document, settings_file, parent).is_err()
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
                (Some(settings_file), service),
                &dom,
                Some(parent),
                held.clone(),
            )?;
            sources.extend(imported.source_by_settings_id);
            brought.push(place.join("."));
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
        if is_gone(&path) {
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
    let kept = if kept == 0 {
        String::new()
    } else {
        format!(" and kept {kept} script file(s) that Studio has with other text")
    };
    Ok((!brought.is_empty()).then(|| {
        format!(
            "{}; added it to the project files{kept}",
            brought.join(" and ")
        )
    }))
}

/// The names from the service down to the first instance on the way to `raw`
/// that the store lacks. None when it holds them all, and for a target that
/// is no plain path.
fn first_missing(document: &SettingsBytecode, raw: &str) -> Option<Vec<String>> {
    let raw = raw.trim();
    let named = Target::id(raw).matches(document, Shared::Refused).ok()?;
    if !named.is_empty() || !raw.starts_with('[') && raw.contains([':', '[']) {
        return None;
    }
    let (last, rest) = last_on_the_way(document, raw, true).ok()?;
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
    let containers = containers.iter().map(Option::is_some).collect::<Vec<_>>();
    let code = || serialize_luau(paths, &containers);
    let Some(answer) = edit_answer(settings_file.parent(), code, pushes)? else {
        return Ok(vec![None; paths.len()]);
    };
    if let Some(refused) = answer["refused"].as_str() {
        bail!("{refused}");
    }
    answer
        .as_array()
        .filter(|models| models.len() == paths.len())
        .context("Studio gave no answer")?
        .iter()
        .map(|model| model.as_str().map(base64::decode).transpose())
        .collect::<Result<_, _>>()
        .context("Studio sent a damaged model")
}

/// What `code` returns in the Edit window of the project around `folder`, None
/// where no Studio is connected. Without `pushes`, only a daemon that runs
/// already is asked.
pub(crate) fn edit_answer(
    folder: Option<&Path>,
    code: impl FnOnce() -> Result<String>,
    pushes: bool,
) -> Result<Option<Value>> {
    if !crate::daemon::can_ask_daemon(pushes) {
        return Ok(None);
    }
    let project = config::try_load_project(None, folder)?;
    let answer = crate::daemon::daemon_control_request(
        crate::automation::op::LUAU,
        project.as_ref().map(|loaded| loaded.root.as_path()),
        json!({
            "code": code()?,
            "edit": true,
            "queues": pushes,
            "timeout": if pushes { super::add_batch::LONGEST_PUSH_SECONDS } else { 60 },
            "bridgeWaitSeconds": if pushes { 8.0 } else { 1.0 },
            "bridgePorts": "8781,8782",
        }),
        false,
    );
    match answer {
        Err(error) if crate::automation::script_edit::no_studio(&error) => Ok(None),
        answer => Ok(Some(answer?["results"][0].take())),
    }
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
