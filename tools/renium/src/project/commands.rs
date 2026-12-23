use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::automation::commands::daemon_result;
use crate::automation::op;
use serde_json::{Value, json};
use walkdir::WalkDir;

use crate::app::mcp::checks::quoted;
use crate::app::output::print_json_output;
use crate::bytecode::edit::{
    LUAU_AT, bytecode_add_instance, bytecode_desync_package_link, bytecode_remove_instance,
    luau_target, stored_instance_path,
};
use crate::bytecode::target::{Target, leading_service, place_parent_words, place_project_words};
use crate::bytecode::{
    apply_file_mutations, bytecode_set_property, missing_service_store_error,
    parse_bracket_path_segments, placed_by_name, read_store, take_in_script_files,
};
use crate::cli::syntax::is_luau_source;
use crate::cli::{
    BridgeConnectionArgs, BytecodeAddInstanceArgs, BytecodeDesyncPackageLinkArgs,
    BytecodeExportModelArgs, BytecodeFileArgs, BytecodeImportModelArgs,
    BytecodeInstanceSelectorArgs, BytecodeParentArgs, BytecodeRemoveInstanceArgs,
    BytecodeSetPropertyArgs, CloneInstanceCommandArgs, CreateInstanceArgs, DestinationArgs,
    DesyncPackageLinkCommandArgs, ExportModelCommandArgs, ImportModelCommandArgs, ImportPathArgs,
    MoveInstanceArgs, NewNameArgs, ProjectInstanceArgs, ProjectSourceArgs, PushEditorChangesArgs,
    RemoveInstanceCommandArgs, RenameInstanceArgs,
};
use crate::editor::paths::{build_editor_instance_paths_for_indices, infer_source_script};
use crate::editor::sync::push_editor_changes_result;
use crate::editor::types::EditorInstancePath;
use crate::project::config;
use crate::project::layout::configured_project_layout;
use crate::project::package_links::build_loaded_project_link_enforcement;
use crate::project::sourcemap::path_to_sourcemap_relative;
use crate::project::structural::move_instance_between_service_stores;
use crate::rbx::model::{bytecode_export_model, bytecode_import_model};
use crate::roblox::services::DEFAULT_SYNC_SERVICES;
use crate::settings::bytecode::SettingsBytecode;
use crate::settings::tree::editor_service_root_index;
use crate::system::files::{
    absolutize_under, canonical_path, path_key, service_settings_path, strip_extended_prefix,
};
fn structural_source_root(
    project: Option<&Path>,
    project_root: &Path,
    src_root: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(project) = project {
        let loaded = config::load_project(Some(project), None)?;
        return Ok(loaded
            .root
            .join(src_root.unwrap_or(&loaded.project.source_root)));
    }
    let source_root = src_root.unwrap_or_else(|| Path::new("src"));
    let (project_root, source_root) = configured_project_layout(project_root, source_root)?;
    Ok(absolutize_under(&project_root, &source_root))
}

fn structural_project(
    project: Option<&Path>,
    project_root: &Path,
    src_root: Option<&Path>,
) -> Result<Option<config::LoadedProject>> {
    if src_root.is_some() {
        return Ok(None);
    }
    load_structural_project(project, project_root).map(Some)
}

pub(crate) fn load_structural_project(
    project: Option<&Path>,
    project_root: &Path,
) -> Result<config::LoadedProject> {
    let _span = crate::app::profile::span("structural project load");
    let given = crate::app::context::project_override();
    if let Some(project) = project.or(given.as_deref()) {
        return config::load_project(Some(project), None);
    }
    if let Some(loaded) = config::try_load_project(None, Some(project_root))? {
        return Ok(loaded);
    }
    let (root, source_root) = configured_project_layout(project_root, Path::new("src"))?;
    let project = config::ReniumProject {
        source_root,
        ..config::ReniumProject::default()
    };
    Ok(config::LoadedProject {
        path: root.join(config::PROJECT_FILE_NAME),
        root,
        project,
    })
}

/// The instances of each store a command resolves its targets in, without
/// their values, each store read once for all of them. They are freed on a
/// worker: nothing after them waits for that.
#[derive(Default)]
struct Structures(HashMap<String, SettingsBytecode>);

impl Structures {
    fn read(&mut self, settings_file: &Path) -> Result<&SettingsBytecode> {
        Ok(match self.0.entry(path_key(settings_file)) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(_) if !settings_file.is_file() => {
                return Err(missing_service_store_error(settings_file));
            }
            Entry::Vacant(entry) => entry.insert(read_store(settings_file)?.0),
        })
    }
}

impl Drop for Structures {
    fn drop(&mut self) {
        let documents = std::mem::take(&mut self.0);
        rayon::spawn(move || drop(documents));
    }
}

/// The project staged, with the stores of `services` read beside the staging,
/// which spends its time reading the project's folders. A project that needs
/// no temporary stage resolves its targets in those stores; the stores of
/// another are left to be read from its stage.
fn stage_reading(
    loaded: &config::LoadedProject,
    services: &[&str],
) -> Result<(config::ProjectionStage, Structures)> {
    let source_root = loaded.root.join(&loaded.project.source_root);
    let stores = (services.iter())
        .map(|service| service_settings_path(&source_root.join(service)))
        .filter(|store| store.is_file())
        .collect::<Vec<_>>();
    let (stage, read) = std::thread::scope(|scope| {
        let reading = scope.spawn(|| {
            (stores.iter())
                .filter_map(|store| Some((path_key(store), read_store(store).ok()?.0)))
                .collect::<HashMap<_, _>>()
        });
        let stage = config::stage_project(loaded);
        (stage, reading.join())
    });
    let read = read.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    let mut stage = stage?;
    let mut structures = Structures(read);
    if stage.is_temporary() {
        structures = Structures::default();
        // An edit finds an instance of the stage by its id in a store.
        let mut taken = false;
        for store in crate::project::storage::store_files(&loaded.root)? {
            if crate::project::storage::service_for_store(&source_root, &store)
                .is_some_and(|service| services.contains(&service.as_str()))
            {
                taken |= take_in_script_files(&store)?;
            }
        }
        if taken {
            stage = config::stage_project(loaded)?;
        }
    }
    Ok((stage, structures))
}

/// Returns the target's projected path plus the settings ID it resolved to,
/// so a dotted path given in place of an ID works everywhere an ID does.
fn projected_structural_target(
    stage: &config::ProjectionStage,
    service: &str,
    target: &Target<'_>,
    target_use: TargetUse,
    structures: &mut Structures,
) -> Result<(Vec<String>, Vec<usize>, Option<String>)> {
    let settings = service_settings_path(&stage.root().join(service));
    if !target.is_given() {
        return Ok((vec![service.to_string()], vec![1], None));
    }
    let _span = crate::app::profile::span("projected target resolve");
    let document = structures.read(&settings)?;
    let index = match target_use {
        TargetUse::Parent => target.find_as_parent(document, &settings)?,
        _ => target.find(document, &settings)?,
    };
    let settings_id = document.instances[index].settings_id.clone();
    let path = build_editor_instance_paths_for_indices(document, service, &[index])
        .remove(&index)
        .with_context(|| format!("Cannot resolve the projected path for '{settings_id}'"))?;
    Ok((path.path_segments, path.path_ordinals, Some(settings_id)))
}

/// What a structural command does with the instance it resolves.
#[derive(Clone, Copy, PartialEq)]
enum TargetUse {
    /// A new, copied or moved instance goes under it.
    Parent,
    /// It is copied, unlinked or searched under and stays where it is.
    Source,
    /// It is renamed, moved or removed, which also changes a read-only link
    /// it holds.
    Changed,
}

fn projected_structural_store(
    loaded: &config::LoadedProject,
    stage: &config::ProjectionStage,
    service: &str,
    target: &Target<'_>,
    target_use: TargetUse,
    override_packages: bool,
    structures: &mut Structures,
) -> Result<(PathBuf, Vec<String>, Option<String>)> {
    let _span = crate::app::profile::span("projected store resolve");
    let (target, target_ordinals, resolved_id) =
        projected_structural_target(stage, service, target, target_use, structures)?;
    let settings_id = resolved_id.as_deref();
    let links = build_loaded_project_link_enforcement(loaded, override_packages)?;
    if target_use == TargetUse::Changed {
        links.reject_read_only_package_subtree(service, &target, &target_ordinals)?;
    } else {
        links.reject_read_only_package_path(service, &target, &target_ordinals)?;
    }
    if settings_id.is_none() && target_ordinals.iter().any(|ordinal| *ordinal > 1) {
        bail!(
            "Projected path '{}' selects a duplicate sibling that cannot map to one filesystem owner",
            target.join(".")
        );
    }
    if stage.target_is_transformed(&target) {
        bail!(
            "Projected path '{}' is generated by a sync rule; edit its source file instead",
            target.join(".")
        );
    }
    if target_use != TargetUse::Parent
        && config::staged_target_is_declarative(loaded, stage, &target)?
    {
        bail!(
            "{} is defined in {}, not in a store; change it there or in its metadata file",
            target.join("."),
            loaded.path.file_name().unwrap_or_default().display()
        );
    }
    let store = if settings_id.is_none() {
        config::project_structural_store_path(loaded, &target)?
    } else {
        config::project_structural_store(loaded, &target)?
    };
    let canonical_id = settings_id
        .map(|settings_id| {
            if let Some((source, canonical_id)) = stage.canonical_identity(settings_id) {
                if path_key(source) != path_key(&store) {
                    bail!(
                        "Projected instance '{}' resolves to a different canonical store",
                        target.join(".")
                    );
                }
                Ok(canonical_id.to_string())
            } else {
                let document = structures.read(&store)?;
                if document
                    .instances
                    .iter()
                    .any(|instance| instance.settings_id == settings_id)
                {
                    Ok(settings_id.to_string())
                } else {
                    bail!(
                        "Projected instance '{}' exists only in project configuration and is not structurally writable",
                        target.join(".")
                    )
                }
            }
        })
        .transpose()?;
    let store = if store.exists() {
        canonical_path(&store)?
    } else {
        store
    };
    Ok((store, target, canonical_id))
}

fn projected_instance_store(
    project: Option<&Path>,
    target: &ProjectInstanceArgs,
    override_packages: bool,
) -> Result<(PathBuf, Option<String>)> {
    let loaded = load_structural_project(project, &target.project_root)?;
    let (stage, mut structures) = stage_reading(&loaded, &[&target.service])?;
    let (settings_file, _, settings_id) = projected_structural_store(
        &loaded,
        &stage,
        &target.service,
        &required(target)?,
        TargetUse::Changed,
        override_packages,
        &mut structures,
    )?;
    Ok((settings_file, settings_id))
}

/// Places the words of `rn` and `cp` on the instance they name, and gives the
/// new name, their last word unless it comes with `-n`.
fn placed_with_name(
    target: &mut ProjectInstanceArgs,
    given: NewNameArgs,
) -> Result<Option<String>> {
    let NewNameArgs { mut new_name, name } = given;
    place_project_words(target, name.is_none().then_some(&mut new_name))?;
    let name = new_name.or(name);
    let word = name.as_deref().unwrap_or_default();
    let is_service = |name: &str| DEFAULT_SYNC_SERVICES.contains(&name);
    let is_file = word.contains(['/', '\\']) && is_luau_source(Path::new(word));
    if is_file || leading_service(word, is_service).is_some_and(|service| service != word) {
        bail!(
            "{word} is a path, and the new name is one name alone; `rbx mv` and `rbx cp` take a new parent with -I PARENT"
        );
    }
    Ok(name)
}

/// Puts the path for a parent given to `cp` or `mv` by its file, or by a name
/// that nothing in `own`, the store of the instance, has.
fn place_parent(
    to: &mut DestinationArgs,
    parent: Option<&mut String>,
    project_root: &Path,
    own: &SettingsBytecode,
) -> Result<()> {
    if to.to_service.is_none()
        && let Some(parent) = parent.or(to.parent_settings_id.as_mut())
        && Target::id(parent).matches(own)?.is_empty()
        && let Some(path) = placed_by_name(&ProjectSourceArgs::at(project_root), parent)?
    {
        *parent = path;
    }
    Ok(())
}

/// The instance a command's words name, which the command cannot do without.
fn required(args: &ProjectInstanceArgs) -> Result<Target<'_>> {
    let target = Target::of_project(args);
    if !target.is_given() {
        bail!(
            "Say which instance: its path after the service, as in {}.Folder.Name",
            args.service
        );
    }
    Ok(target)
}

/// The words that name the target again in the next command.
fn target_words(args: &ProjectInstanceArgs) -> String {
    match (&args.target, &args.settings_id) {
        (Some(path), _) => {
            let own = format!("{}.", args.service);
            let path = path.strip_prefix(&own).unwrap_or(path);
            format!("{} {}", args.service, quoted(path))
        }
        (None, Some(id)) => format!("{} -i {}", args.service, quoted(id)),
        (None, None) => args.service.clone(),
    }
}

/// `upl` is refused inside a read-only link like any edit, except at the
/// root of a link whose package has no PackageLink there (`lkp --share`
/// strips it and asks the other places to unlink): removing a Roblox link
/// there brings the copy back to its package. That refusal comes back
/// deferred, to stand only when the unlink finds nothing to remove.
fn projected_unlink_store(
    project: Option<&Path>,
    target: &ProjectInstanceArgs,
    override_packages: bool,
) -> Result<(PathBuf, Option<String>, Option<anyhow::Error>)> {
    let loaded = load_structural_project(project, &target.project_root)?;
    let stage = config::stage_project(&loaded)?;
    let mut structures = Structures::default();
    let mut deferred = None;
    if !override_packages {
        let (path, ordinals, _) = projected_structural_target(
            &stage,
            &target.service,
            &required(target)?,
            TargetUse::Source,
            &mut structures,
        )?;
        let enforcement = build_loaded_project_link_enforcement(&loaded, false)?;
        let refusal = enforcement.reject_read_only_package_path(&target.service, &path, &ordinals);
        if enforcement.unlink_matches_package(&target.service, &path, &ordinals) {
            deferred = refusal.err();
        } else {
            refusal?;
        }
    }
    let (settings_file, _, settings_id) = projected_structural_store(
        &loaded,
        &stage,
        &target.service,
        &required(target)?,
        TargetUse::Source,
        true,
        &mut structures,
    )?;
    Ok((settings_file, settings_id, deferred))
}

/// The projected caller has already applied the read-only link check, with
/// its own `--override-packages`; the store edits it runs pass
/// `override_packages: true` for that reason.
fn metadata_property_change(
    settings_file: PathBuf,
    settings_id: Option<String>,
    property: &str,
    value: Option<String>,
    push: bool,
) -> BytecodeSetPropertyArgs {
    BytecodeSetPropertyArgs {
        slow_import: false,
        where_query: None,
        input: BytecodeFileArgs::settings_file(settings_file),
        selector: BytecodeInstanceSelectorArgs::by_settings_id(settings_id),
        property: vec![property.to_string()],
        value_json: None,
        value_str: value,
        value_num: None,
        value_bool: None,
        value_null: false,
        scope: "metadata".to_string(),
        override_packages: true,
        push,
        pretty: false,
    }
}

fn service_root_settings_id(document: &SettingsBytecode, service: &str) -> Result<String> {
    let root_index = editor_service_root_index(document, service)
        .with_context(|| format!("Service '{service}' has no root instance"))?;
    Ok(document.instances[root_index].settings_id.clone())
}

pub(crate) fn create_instance_command(
    mut args: CreateInstanceArgs,
    project: Option<&Path>,
) -> Result<()> {
    place_parent_words(&mut args.service, &mut args.parent, &args.project_root)?;
    let parent = Target {
        path: args.parent.as_deref(),
        id: args.parent_settings_id.as_deref(),
        ..Target::default()
    };
    let loaded_project = structural_project(project, &args.project_root, args.src_root.as_deref())?;
    let settings_file = if let Some(loaded) = loaded_project.as_ref() {
        let services = match parent.is_given() {
            true => vec![args.service.as_str()],
            false => Vec::new(),
        };
        let (stage, mut structures) = stage_reading(loaded, &services)?;
        let (settings_file, _, parent_settings_id) = projected_structural_store(
            loaded,
            &stage,
            &args.service,
            &parent,
            TargetUse::Parent,
            args.override_packages,
            &mut structures,
        )?;
        drop(structures);
        return bytecode_add_instance(BytecodeAddInstanceArgs {
            input: BytecodeFileArgs::settings_file(settings_file),
            service_hint: Some(args.service),
            name: Some(args.name),
            class_name: Some(args.class_name),
            settings_id: None,
            batch: None,
            push: false,
            parent: BytecodeParentArgs {
                parent_settings_id,
                ..Default::default()
            },
            properties: args.properties,
            attributes: args.attributes,
            override_packages: true,
            pretty: false,
        });
    } else {
        let src_root =
            structural_source_root(project, &args.project_root, args.src_root.as_deref())?;
        service_settings_path(&src_root.join(&args.service))
    };
    if !settings_file.is_file() {
        return Err(missing_service_store_error(&settings_file));
    }
    bytecode_add_instance(BytecodeAddInstanceArgs {
        input: BytecodeFileArgs::settings_file(settings_file),
        service_hint: Some(args.service),
        name: Some(args.name),
        class_name: Some(args.class_name),
        settings_id: None,
        batch: None,
        push: false,
        parent: BytecodeParentArgs {
            parent: args.parent,
            parent_settings_id: args.parent_settings_id,
            ..Default::default()
        },
        properties: args.properties,
        attributes: args.attributes,
        override_packages: args.override_packages,
        pretty: false,
    })
}

pub(crate) fn clone_instance_command(
    mut args: CloneInstanceCommandArgs,
    project: Option<&Path>,
) -> Result<()> {
    let mut target = args.target;
    let name = placed_with_name(&mut target, args.name)?;
    let loaded = load_structural_project(project, &target.project_root)?;
    let (stage, mut structures) = stage_reading(&loaded, &[&target.service])?;
    let (source_file, _, source_id) = projected_structural_store(
        &loaded,
        &stage,
        &target.service,
        &required(&target)?,
        TargetUse::Source,
        args.override_packages,
        &mut structures,
    )?;
    let source_id = source_id.context("Source instance has no canonical id")?;
    let source_store = service_settings_path(&stage.root().join(&target.service));
    let own = structures.read(&source_store)?;
    place_parent(&mut args.destination, None, &target.project_root, own)?;
    let beside;
    let (parent_service, parent) = if args.destination.is_given() {
        destination(&args.destination, None, &target.service, own)?
    } else {
        beside = parent_id(own, required(&target)?.find(own, &source_store)?)?;
        (target.service.as_str(), Target::id(&beside))
    };
    let (parent_file, _, parent_id) = projected_structural_store(
        &loaded,
        &stage,
        parent_service,
        &parent,
        TargetUse::Parent,
        args.override_packages,
        &mut structures,
    )?;
    let parent_id = match parent_id {
        Some(id) => id,
        None => service_root_settings_id(structures.read(&parent_file)?, parent_service)?,
    };
    drop(structures);
    let mut result = crate::bytecode::edit::clone_stored_instance(
        (&source_file, &target.service),
        &source_id,
        (&parent_file, parent_service),
        &parent_id,
        name.as_deref(),
    )?;
    let root_id = result
        .get("rootSettingsId")
        .and_then(Value::as_str)
        .map(str::to_string);
    if args.push {
        result["settingsId"] = json!(root_id);
        result["settingsFile"] = json!(parent_file);
        crate::bytecode::edit::push_stored_instance_reading(
            &mut result,
            &[],
            &[],
            crate::bytecode::edit::PushedScope::Subtree,
            false,
            None,
        )?;
    }
    let placed = match args.destination.is_given() {
        true => crate::automation::requires::placed_path(&result),
        false => crate::bytecode::edit::second_of_its_name(&result),
    };
    crate::automation::requires::note_requires(&mut result, &placed);
    crate::app::output::print_json_output(&result, false)
}

pub(crate) fn move_instance_command(args: MoveInstanceArgs, project: Option<&Path>) -> Result<()> {
    let mut target = args.target;
    let mut parent = args.parent;
    let mut to = args.destination;
    let last = to.parent_settings_id.is_none().then_some(&mut parent);
    place_project_words(&mut target, last)?;
    let source = required(&target)?;
    if parent.is_none() && !to.is_given() {
        bail!(
            "Say where it goes: rbx mv {} -I PARENT, where PARENT may start with another service",
            target_words(&target)
        );
    }
    let loaded_project =
        structural_project(project, &target.project_root, args.src_root.as_deref())?;
    if let Some(loaded) = loaded_project.as_ref() {
        let (stage, mut structures) = stage_reading(loaded, &[&target.service])?;
        let (source_file, _, source_id) = projected_structural_store(
            loaded,
            &stage,
            &target.service,
            &source,
            TargetUse::Changed,
            args.override_packages,
            &mut structures,
        )?;
        let source_id = source_id.context("Source instance has no canonical id")?;
        let own = structures.read(&service_settings_path(&stage.root().join(&target.service)))?;
        place_parent(&mut to, parent.as_mut(), &target.project_root, own)?;
        let (target_service, parent) = destination(&to, parent.as_deref(), &target.service, own)?;
        let (target_file, _, parent_id) = projected_structural_store(
            loaded,
            &stage,
            target_service,
            &parent,
            TargetUse::Parent,
            args.override_packages,
            &mut structures,
        )?;
        let parent_id = match parent_id {
            Some(id) => id,
            None => service_root_settings_id(structures.read(&target_file)?, target_service)?,
        };
        drop(structures);
        return move_stored_instance(
            (&source_file, &target.service),
            source_id,
            (&target_file, target_service),
            parent_id,
            args.push,
        );
    }
    let src_root = structural_source_root(project, &target.project_root, args.src_root.as_deref())?;
    let mut structures = Structures::default();
    let source_file = service_settings_path(&src_root.join(&target.service));
    let source_id = unprojected_id(&source_file, &source, &mut structures)?;
    let own = structures.read(&source_file)?;
    place_parent(&mut to, parent.as_mut(), &target.project_root, own)?;
    let (target_service, parent) = destination(&to, parent.as_deref(), &target.service, own)?;
    let target_file = service_settings_path(&src_root.join(target_service));
    let document = structures.read(&target_file)?;
    let index = parent.find_as_parent(document, &target_file)?;
    let parent_id = document.instances[index].settings_id.clone();
    drop(structures);
    move_stored_instance(
        (&source_file, &target.service),
        source_id,
        (&target_file, target_service),
        parent_id,
        args.push,
    )
}

/// The id of the instance that `target` names in a store, or of its service.
fn unprojected_id(
    store: &Path,
    target: &Target<'_>,
    structures: &mut Structures,
) -> Result<String> {
    let document = structures.read(store)?;
    let index = target.find_or_service(document, store)?;
    Ok(document.instances[index].settings_id.clone())
}

fn parent_id(document: &SettingsBytecode, index: usize) -> Result<String> {
    let parent = document.instances[index]
        .parent_index
        .context("A service cannot be copied")?;
    Ok(document.instances[parent].settings_id.clone())
}

fn move_stored_instance(
    source: (&Path, &str),
    source_id: String,
    target: (&Path, &str),
    parent_id: String,
    push: bool,
) -> Result<()> {
    if source.0 != target.0 {
        return move_between_stores(source, &source_id, target, &parent_id, push);
    }
    move_within_store(
        metadata_property_change(
            source.0.to_path_buf(),
            Some(source_id),
            "Parent",
            Some(parent_id),
            false,
        ),
        push,
    )
}

/// The service and the parent in it that `cp` and `mv` were given for an
/// instance of `service`, which holds the parent unless it is named or
/// starts with another service.
fn destination<'a>(
    destination: &'a DestinationArgs,
    parent: Option<&'a str>,
    service: &'a str,
    own: &SettingsBytecode,
) -> Result<(&'a str, Target<'a>)> {
    let target = Target {
        path: parent,
        id: destination.parent_settings_id.as_deref(),
        ..Target::default()
    };
    if let Some(service) = destination.to_service.as_deref() {
        return Ok((service, target));
    }
    let typed = target.path.or(target.id).unwrap_or_default();
    let known = |name: &str| DEFAULT_SYNC_SERVICES.contains(&name);
    let Some(other) = leading_service(typed, known).filter(|other| *other != service) else {
        return Ok((service, target));
    };
    if typed.starts_with("game.") || target.matches(own)?.is_empty() {
        return Ok((other, target));
    }
    bail!(
        "{typed} is in {service} and {other} is a service too; give {service}.{typed} or game.{typed}"
    )
}

/// Moves an instance from one service store, `(file, service)`, to another
/// and, with `--push`, reparents the same instance in the open place before a
/// scoped push syncs it under its new parent.
fn move_between_stores(
    source: (&Path, &str),
    settings_id: &str,
    target: (&Path, &str),
    parent_settings_id: &str,
    push: bool,
) -> Result<()> {
    let live = if push {
        let stored_path = |(file, _): (&Path, &str), id: &str| -> Result<_> {
            let (document, _) = read_store(file)?;
            let service = crate::bytecode::edit::bytecode_service_name(&document, file, "");
            Ok(stored_instance_path(&document, &service, id))
        };
        stored_path(source, settings_id)?.zip(stored_path(target, parent_settings_id)?)
    } else {
        None
    };
    let mut result = move_instance_between_service_stores(
        source.0,
        source.1,
        settings_id,
        target.0,
        target.1,
        parent_settings_id,
    )?;
    if push {
        result["settingsFile"] = result["targetSettingsFile"].clone();
        let (source, parent) = live.unzip();
        push_move(&mut result, source, parent.as_ref())?;
    }
    note_placed(&mut result);
    crate::app::output::print_json_output(&result, false)
}

/// Moves an instance inside one store and, with `--push`, reparents the
/// same instance in the open place before a scoped push syncs it there; a
/// scoped push alone would create a copy under the new parent and leave the
/// original where it was.
fn move_within_store(args: BytecodeSetPropertyArgs, push: bool) -> Result<()> {
    let settings_file = args
        .input
        .settings_file
        .clone()
        .context("A move names its store file")?;
    let settings_id = args.selector.settings_id.clone();
    let before = push
        .then(|| read_store(&settings_file).map(|(document, _)| document))
        .transpose()?;
    let mut result = crate::bytecode::bytecode_set_property_result(args)?;
    if push {
        let move_state =
            if let (Some(before), Some(settings_id)) = (&before, settings_id.as_deref()) {
                let after = SettingsBytecode::read_structure_file(&settings_file)?;
                moved_previous_path(&settings_file, before, &after, settings_id)
            } else {
                None
            };
        let previous_path = move_state.as_ref().and_then(Clone::clone);
        if result.get("settingsId").is_none() {
            result["settingsId"] = json!(settings_id);
        }
        result["settingsFile"] = json!(settings_file);
        push_move(&mut result, previous_path, None)?;
        if let Some(moved) = move_state
            && result["push"]["pushed"] != false
        {
            result["reparented"] = json!(if moved.is_some() {
                "moved"
            } else {
                "unchanged"
            });
        }
    }
    note_placed(&mut result);
    crate::app::output::print_json_output(&result, false)
}

/// Adds what the new place of a moved or copied instance does to the requires.
fn note_placed(result: &mut Value) {
    let placed = crate::automation::requires::placed_path(result);
    crate::automation::requires::note_requires(result, &placed);
}

fn push_move(
    result: &mut Value,
    source: Option<EditorInstancePath>,
    live_parent: Option<&EditorInstancePath>,
) -> Result<()> {
    let push = (|| {
        if let (Some(instance), Some(parent)) = (&source, live_parent) {
            result["reparented"] = reparent_live(instance, parent)?;
        }
        crate::bytecode::edit::push_stored_instance_reading(
            result,
            &[],
            &[],
            crate::bytecode::edit::PushedScope::Subtree,
            false,
            source.clone().filter(|_| live_parent.is_none()),
        )
    })();
    let (Err(error), Some(source)) = (&push, source) else {
        return push;
    };
    let id = result["settingsId"].as_str().unwrap_or_default();
    let file = Path::new(result["settingsFile"].as_str().unwrap_or_default());
    let document = SettingsBytecode::read_structure_file(file)?;
    let service = crate::bytecode::edit::bytecode_service_name(&document, file, "");
    let Some(destination) = stored_instance_path(&document, &service, id) else {
        return push;
    };
    let reason = if result["reparented"].is_string() {
        "Studio reparented the instance but the following push failed"
    } else {
        "Studio move outcome unknown"
    };
    bail!(
        "{reason} ({}). {}",
        error.root_cause(),
        move_verification(&source, &destination, id)
    )
}

/// The Edit window chunk that moves `instance` under `parent`; both are found
/// before the move.
pub(crate) fn reparent_luau(instance: &EditorInstancePath, parent: &EditorInstancePath) -> String {
    format!(
        "{LUAU_AT}local inst, parent = at({}), at({}) if not inst then return 'missing' end if not parent then return 'parent missing' end if inst.Parent == parent then return 'unchanged' end inst.Parent = parent return 'moved'",
        luau_target(instance),
        luau_target(parent),
    )
}

fn moved_previous_path(
    settings_file: &Path,
    before: &SettingsBytecode,
    after: &SettingsBytecode,
    settings_id: &str,
) -> Option<Option<EditorInstancePath>> {
    let parent_id = |document: &SettingsBytecode| {
        let instance = document
            .instances
            .iter()
            .find(|instance| instance.settings_id == settings_id)?;
        Some(
            document
                .instances
                .get(instance.parent_index?)?
                .settings_id
                .clone(),
        )
    };
    let (Some(old_parent), Some(new_parent)) = (parent_id(before), parent_id(after)) else {
        return None;
    };
    if old_parent == new_parent {
        return Some(None);
    }
    let service = crate::bytecode::edit::bytecode_service_name(before, settings_file, "");
    stored_instance_path(before, &service, settings_id).map(Some)
}

/// Runs the reparent chunk in the open place and returns what it reports.
fn reparent_live(instance: &EditorInstancePath, parent: &EditorInstancePath) -> Result<Value> {
    let status = crate::bytecode::edit::change_in_studio(&reparent_luau(instance, parent))?;
    match status.as_str() {
        Some("unchanged" | "moved") => Ok(status),
        _ if status["pushed"] == false => Ok(status),
        _ => bail!("Studio reported {status}"),
    }
}

pub(crate) fn move_verification(
    instance: &EditorInstancePath,
    destination: &EditorInstancePath,
    id: &str,
) -> String {
    let mut parent = destination.clone();
    parent.path_segments.pop();
    parent.path_ordinals.pop();
    let service = &destination.path_segments[0];
    let request = |code: String| json!({"args":["l","--edit",code]});
    let verify = request(format!(
        "{LUAU_AT}return {{source=at({})~=nil,destination=at({})~=nil}}",
        luau_target(instance),
        luau_target(destination),
    ));
    let redo = request(reparent_luau(instance, &parent));
    let push = json!({"args":["ps","-s",service,"-i",id]});
    format!(
        "The files already moved. Reconnect with `rbx ro` and check both paths with {verify}. If only source exists, redo the move with {redo} and check again. If only destination exists, finish the subtree push with {push}. If both or neither exist, inspect the paths before changing anything."
    )
}

pub(crate) fn rename_instance_command(
    args: RenameInstanceArgs,
    project: Option<&Path>,
) -> Result<()> {
    let mut target = args.target;
    let name = match args.where_query {
        Some(_) => place_project_words(&mut target, None).map(|()| None),
        None => placed_with_name(&mut target, args.name),
    }?;
    let loaded_project =
        structural_project(project, &target.project_root, args.src_root.as_deref())?;
    let (settings_file, settings_id) = if let Some(loaded) = loaded_project.as_ref() {
        let (stage, mut structures) = stage_reading(loaded, &[&target.service])?;
        // With --where the target is the scope searched under; each match is
        // checked when it is renamed.
        let target_use = if args.where_query.is_some() {
            TargetUse::Source
        } else {
            TargetUse::Changed
        };
        let scope = match args.where_query {
            Some(_) => Target::of_project(&target),
            None => required(&target)?,
        };
        let (settings_file, _, settings_id) = projected_structural_store(
            loaded,
            &stage,
            &target.service,
            &scope,
            target_use,
            args.override_packages,
            &mut structures,
        )?;
        (settings_file, settings_id)
    } else {
        let src_root =
            structural_source_root(project, &target.project_root, args.src_root.as_deref())?;
        let settings_file = service_settings_path(&src_root.join(&target.service));
        let target = Target::of_project(&target);
        let settings_id = unprojected_id(&settings_file, &target, &mut Structures::default())?;
        (settings_file, Some(settings_id))
    };
    if let Some(query) = args.where_query.as_deref() {
        let replace = args.replace.as_deref().unwrap_or_default();
        let (Some(from), Some(to)) = (replace.first(), replace.get(1)) else {
            bail!("--where needs --replace FROM TO");
        };
        return crate::bytecode::bytecode_rename_where(
            settings_file,
            settings_id,
            query,
            from,
            to,
            args.push,
            args.override_packages,
        );
    }
    let Some(name) = name else {
        bail!(
            "Give the new name last: rbx rn {} NEW",
            target_words(&target)
        );
    };
    bytecode_set_property(metadata_property_change(
        settings_file,
        settings_id,
        "Name",
        Some(name),
        args.push,
    ))
}

pub(crate) fn remove_instance_command(
    args: RemoveInstanceCommandArgs,
    project: Option<&Path>,
) -> Result<()> {
    let mut target = args.target;
    place_project_words(&mut target, None)?;
    let (settings_file, settings_id) =
        projected_instance_store(project, &target, args.override_packages)?;
    bytecode_remove_instance(BytecodeRemoveInstanceArgs {
        where_query: None,
        push: false,
        more_targets: Vec::new(),
        input: BytecodeFileArgs::settings_file(settings_file),
        selector: BytecodeInstanceSelectorArgs::by_settings_id(settings_id),
        no_recursive: args.no_recursive,
        override_packages: true,
        pretty: false,
    })
}

pub(crate) fn desync_package_link_command(
    args: DesyncPackageLinkCommandArgs,
    project: Option<&Path>,
) -> Result<()> {
    let mut target = args.target;
    place_project_words(&mut target, None)?;
    let (settings_file, settings_id, read_only_refusal) =
        projected_unlink_store(project, &target, args.override_packages)?;
    let store_path = stored_service_path(&settings_file, &target.service, settings_id.as_deref())?;
    let linked_in_store = store_has_package_link(&settings_file, settings_id.as_deref())?;
    let studio = match unlink_package_in_studio(project, &store_path) {
        Ok(studio) => studio,
        Err(error) => {
            if let Some(refusal) = read_only_refusal
                && !linked_in_store
                && format!("{error:#}").contains("is missing")
            {
                return Err(refusal);
            }
            return Err(error);
        }
    };
    if let Some(refusal) = read_only_refusal
        && !linked_in_store
        && studio
            .as_deref()
            .is_none_or(|studio| studio == "already unlinked")
    {
        return Err(refusal);
    }
    let live_sync = match &studio {
        Some(_) => live_sync_state(&daemon_result(
            op::STUDIO_STATUS,
            project,
            json!({ "all": false }),
            false,
            Some(&crate::cli::BridgeConnectionArgs::local(8.0)),
        )?),
        None => LiveSyncState::Off,
    };
    if let Some(studio) = &studio
        && live_sync == LiveSyncState::Writing
    {
        return crate::app::output::print_json_output(
            &json!({
                "ok": true,
                "studio": studio,
                "files": "Live Sync pulls the unlinked package into the project",
            }),
            false,
        );
    }
    let mut result = match &studio {
        Some(studio) if !linked_in_store => {
            json!({ "ok": true, "studio": studio, "files": "already unlinked" })
        }
        _ => crate::app::output::capture_json_output(|| {
            bytecode_desync_package_link(BytecodeDesyncPackageLinkArgs {
                input: BytecodeFileArgs::settings_file(settings_file),
                service: target.service,
                selector: BytecodeInstanceSelectorArgs::by_settings_id(settings_id),
                pretty: false,
            })
        })?,
    };
    if let Some(studio) = &studio {
        crate::app::output::log_global(
            3,
            format_args!("[renium] package unlinked in Studio: {studio}"),
        );
        result["studio"] = json!(studio);
    }
    if live_sync == LiveSyncState::Reviewing {
        result["liveSync"] = json!(compared_again_summary(
            crate::studio::automation::compare_live_sync_again(project)
        ));
    }
    crate::app::output::print_json_output(&result, false)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LiveSyncState {
    Off,
    Writing,
    /// Waiting for a decision on differences it found; not writing.
    Reviewing,
    /// Verify-only for another reason; not writing either.
    Holding,
}

fn live_sync_state(status: &Value) -> LiveSyncState {
    let live = &status["liveSync"];
    if live["running"].as_bool() != Some(true) {
        LiveSyncState::Off
    } else if live["resolutionRequired"].as_bool() == Some(true) {
        LiveSyncState::Reviewing
    } else if live["mode"].as_str() == Some("verify") {
        LiveSyncState::Holding
    } else {
        LiveSyncState::Writing
    }
}

/// What a second comparison made of the review the unlink answered.
fn compared_again_summary(compared: Result<Value>) -> String {
    match compared {
        Ok(result) if result.pointer("/daemon/resolutionRequired") == Some(&Value::Bool(true)) => {
            format!(
                "still waiting for a decision: {}",
                result["error"]
                    .as_str()
                    .unwrap_or("Studio and project files differ")
            )
        }
        Ok(result) if result["ok"] == Value::Bool(false) => format!(
            "compared again and stopped: {}",
            result["error"].as_str().unwrap_or("unknown error")
        ),
        Ok(_) => "compared again; the review cleared and Live Sync resumed".to_string(),
        Err(error) => format!("could not compare again: {error:#}; run rbx lon"),
    }
}

fn store_has_package_link(settings_file: &Path, settings_id: Option<&str>) -> Result<bool> {
    let document = SettingsBytecode::read_structure_file(settings_file)?;
    let Some(settings_id) = settings_id else {
        return Ok(false);
    };
    let Some(index) = document
        .instances
        .iter()
        .position(|instance| instance.settings_id == settings_id)
    else {
        return Ok(false);
    };
    Ok(document.instances.iter().any(|instance| {
        instance.parent_index == Some(index) && instance.class_name == "PackageLink"
    }))
}

/// The path of a stored instance from its service, which stands first under
/// its own name; the service alone without a settings id.
fn stored_service_path(
    settings_file: &Path,
    service: &str,
    settings_id: Option<&str>,
) -> Result<EditorInstancePath> {
    let service_root = EditorInstancePath {
        path_segments: vec![service.to_string()],
        path_ordinals: vec![1],
    };
    let Some(settings_id) = settings_id else {
        return Ok(service_root);
    };
    let document = SettingsBytecode::read_structure_file(settings_file)?;
    if !document
        .instances
        .iter()
        .any(|instance| instance.settings_id == settings_id)
    {
        bail!("{settings_id} is not in the {service} store");
    }
    let mut path = stored_instance_path(&document, service, settings_id).unwrap_or(service_root);
    path.path_segments[0] = service.to_string();
    Ok(path)
}

/// Destroys the PackageLink under the target in the connected edit Studio;
/// Studio does not let a plugin reparent a PackageLink, but destroying it is
/// how Unlink from Package works. None when no Studio holds the place.
fn unlink_package_in_studio(
    project: Option<&Path>,
    store_path: &EditorInstancePath,
) -> Result<Option<String>> {
    let code = format!(
        "{LUAU_AT}local target = {target} local inst = at(target) if not inst then return {{ found = false, missing = label(target) }} end local link = inst:FindFirstChildOfClass('PackageLink') if not link then return {{ found = true, link = false }} end link:Destroy() return {{ found = true, link = true, removed = inst:FindFirstChildOfClass('PackageLink') == nil, path = inst:GetFullName() }}",
        target = luau_target(store_path),
    );
    let bridge = crate::cli::BridgeConnectionArgs::local(8.0);
    let result = match daemon_result(
        op::LUAU,
        project,
        json!({
            "code": code,
            "edit": true,
            "changesPlace": true,
            "timeout": 30.0,
            "bridgeWaitSeconds": bridge.wait_seconds,
            "bridgePorts": bridge.ports,
        }),
        false,
        Some(&bridge),
    ) {
        Ok(result) => result,
        Err(error) => {
            if crate::automation::script_edit::no_studio(&error) {
                return Ok(None);
            }
            return Err(error);
        }
    };
    let outcome = result
        .get("results")
        .and_then(Value::as_array)
        .and_then(|results| results.first())
        .cloned()
        .unwrap_or(Value::Null);
    if outcome.get("found") == Some(&Value::Bool(false)) {
        bail!(
            "{} is missing in Studio; the files and Studio differ, run `rbx lst --details`",
            outcome
                .get("missing")
                .and_then(Value::as_str)
                .unwrap_or("The instance")
        );
    }
    if outcome.get("link") == Some(&Value::Bool(false)) {
        return Ok(Some("already unlinked".to_string()));
    }
    if outcome.get("removed") == Some(&Value::Bool(true)) {
        return Ok(Some(format!(
            "unlinked {}",
            outcome
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("the package")
        )));
    }
    bail!("Studio kept the PackageLink after Destroy: {outcome}")
}

pub(crate) fn import_model_command(
    mut args: ImportModelCommandArgs,
    project: Option<&Path>,
) -> Result<()> {
    place_parent_words(&mut args.service, &mut args.parent, &args.project_root)?;
    let loaded = load_structural_project(project, &args.project_root)?;
    let stage = config::stage_project(&loaded)?;
    let mut structures = Structures::default();
    let (settings_file, _, parent_settings_id) = projected_structural_store(
        &loaded,
        &stage,
        &args.service,
        &Target {
            path: args.parent.as_deref(),
            id: args.parent_settings_id.as_deref(),
            ..Target::default()
        },
        TargetUse::Parent,
        args.override_packages,
        &mut structures,
    )?;
    drop(structures);
    bytecode_import_model(BytecodeImportModelArgs {
        input: BytecodeFileArgs::settings_file(settings_file),
        service: args.service,
        model: args.model,
        parent: BytecodeParentArgs {
            parent_settings_id,
            ..Default::default()
        },
        pretty: false,
    })
}

pub(crate) fn export_model_command(
    args: ExportModelCommandArgs,
    project: Option<&Path>,
) -> Result<()> {
    let mut target = args.target;
    place_project_words(&mut target, None)?;
    let loaded = load_structural_project(project, &target.project_root)?;
    let stage = config::stage_project(&loaded)?;
    let mut structures = Structures::default();
    let settings_file = service_settings_path(&stage.root().join(&target.service));
    let (_, _, settings_id) = projected_structural_target(
        &stage,
        &target.service,
        &required(&target)?,
        TargetUse::Source,
        &mut structures,
    )?;
    drop(structures);
    bytecode_export_model(BytecodeExportModelArgs {
        input: BytecodeFileArgs::settings_file(settings_file),
        service: target.service,
        selector: BytecodeInstanceSelectorArgs::by_settings_id(settings_id),
        output: args.output,
        format: args.format,
        pretty: false,
    })
}

pub(crate) fn import_path_command(
    args: ImportPathArgs,
    global_project: Option<&Path>,
) -> Result<()> {
    let explicit_project = args.project.as_deref().or(global_project);
    let mut loaded = explicit_project
        .map(|project| config::load_project(Some(project), None))
        .transpose()?;
    let mut root = if let Some(loaded) = loaded.as_ref() {
        loaded.root.clone()
    } else if args.project_root.exists() {
        canonical_path(&args.project_root)?
    } else {
        args.project_root.clone()
    };
    let source = canonical_path(&args.source)
        .with_context(|| format!("Failed to resolve {}", args.source.display()))?;
    if args.path_json.is_some() && loaded.is_none() {
        let project = config::load_project(None, Some(&root))?;
        root = project.root.clone();
        loaded = Some(project);
    }
    let configured_src_dir = loaded.as_ref().map_or_else(
        || PathBuf::from("src"),
        |project| project.project.source_root.clone(),
    );
    let (destination, src_dir) = if let Some(path_json) = args.path_json.as_deref() {
        let loaded = loaded.as_ref().context("No Renium project was found")?;
        let destination = import_path_json_destination(&source, loaded, path_json)?;
        (destination, configured_src_dir)
    } else {
        let destination = args
            .destination
            .as_deref()
            .context("ip imports a script file with --path-json or a directory with --destination; import places with pi and models with mip")?;
        config::validate_relative_portable_path(destination, "destination")?;
        (root.join(destination), configured_src_dir)
    };
    let files = collect_import_path_files(&source, &destination)?;
    if args.push {
        if loaded.is_none() {
            loaded = Some(config::load_project(None, Some(&root))?);
        }
        let project = loaded.as_ref().context("No Renium project was found")?;
        let projection = config::stage_project(project)?;
        for (_, target) in &files {
            validate_import_destination_ownership(project, &projection, target)?;
        }
    }
    let PreparedImportPaths {
        writes,
        results: file_results,
        mut changed_paths,
    } = prepare_import_path_files(&root, &files)?;
    let mut result = json!({
        "ok": true,
        "source": source,
        "destination": destination,
        "files": file_results,
        "dryRun": args.dry_run,
    });
    if args.dry_run {
        return print_json_output(&result, false);
    }
    apply_file_mutations(&writes, &[])?;
    if let (Some(path_json), Some(project)) = (args.path_json.as_deref(), loaded.as_ref()) {
        match crate::bytecode::edit::register_imported_script(project, path_json, &destination) {
            Ok(Some(instance)) => {
                changed_paths.extend(
                    instance["changedPaths"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(PathBuf::from),
                );
                changed_paths.sort();
                changed_paths.dedup();
                result["storeInstance"] = instance;
            }
            Ok(None) => {}
            Err(error) => result["storeInstanceError"] = json!(format!("{error:#}")),
        }
    }
    if args.push && !changed_paths.is_empty() {
        let pushed = push_editor_changes_result(PushEditorChangesArgs {
            slow_import: args.slow_import,
            changed_paths,
            yes: true,
            ..PushEditorChangesArgs::new(
                ProjectSourceArgs {
                    project_root: root,
                    src_root: src_dir,
                },
                BridgeConnectionArgs::local(8.0),
            )
        });
        let pushed = crate::bytecode::edit::unless_closed(pushed)?;
        crate::app::output::print_json_result(&pushed, false)?;
    }
    print_json_output(&result, false)
}

fn validate_import_destination_ownership(
    loaded: &config::LoadedProject,
    projection: &config::ProjectionStage,
    destination: &Path,
) -> Result<()> {
    let relatives = config::project_source_to_staged_relatives(loaded, destination)?;
    if relatives.is_empty() {
        bail!(
            "{} is not owned by the active Renium project; use --path-json or choose a managed destination before --push",
            destination.display()
        );
    }
    let naming = config::project_script_naming(&loaded.project);
    for relative in relatives {
        let mut target = relative
            .components()
            .filter_map(|component| match component {
                std::path::Component::Normal(value) => value.to_str().map(str::to_string),
                _ => None,
            })
            .collect::<Vec<_>>();
        if let Some((_, leaf, _)) = target
            .last()
            .and_then(|file_name| infer_source_script(file_name, &naming))
        {
            target.pop();
            if let Some(leaf) = leaf {
                target.push(leaf);
            }
        }
        if target.is_empty() {
            bail!(
                "{} does not map to a Roblox instance",
                destination.display()
            );
        }
        if projection.target_is_transformed(&target) {
            bail!(
                "{} is shadowed by a sync rule at {}; import the rule source instead",
                destination.display(),
                target.join(".")
            );
        }
        if config::project_target_is_declarative(loaded, &target)? {
            bail!(
                "{} is shadowed by project configuration at {}; use --path-json or edit the project",
                destination.display(),
                target.join(".")
            );
        }
        let resolved =
            config::resolve_project_write_path(loaded, &target.iter().collect::<PathBuf>())?;
        if resolved.owner == "adapter" {
            bail!(
                "{} maps to an adapter; import its canonical source instead",
                destination.display()
            );
        }
        let source_root = strip_extended_prefix(resolved.source_root);
        let destination = strip_extended_prefix(destination.to_path_buf());
        if destination != source_root && !destination.starts_with(&source_root) {
            bail!(
                "{} is shadowed by the projected {} owner at {}",
                destination.display(),
                resolved.owner,
                source_root.display()
            );
        }
    }
    Ok(())
}

fn import_path_json_destination(
    source: &Path,
    loaded: &config::LoadedProject,
    raw: &str,
) -> Result<PathBuf> {
    let segments = parse_bracket_path_segments(raw)
        .context("--path-json must be a JSON string array or bracketed comma list")?;
    if segments.len() < 2 {
        bail!("--path-json must include a service and target name");
    }
    let mut relative = PathBuf::new();
    for segment in &segments {
        if segment.trim().is_empty()
            || segment == "."
            || segment == ".."
            || segment.contains(['/', '\\'])
        {
            bail!("--path-json contains an invalid path segment: {segment:?}");
        }
        relative.push(segment);
    }
    config::validate_relative_portable_path(&relative, "--path-json")?;
    let resolution = config::resolve_project_write_path(loaded, &relative)?;
    if resolution.owner == "adapter" {
        bail!("--path-json targets an adapter; edit or import its canonical source file instead");
    }
    let mut destination = resolution.path;
    if source.is_file() {
        let naming = config::project_script_naming(&loaded.project);
        let target_name = destination
            .file_name()
            .and_then(|value| value.to_str())
            .context("--path-json target name is not valid UTF-8")?;
        // The last segment is an instance name, which may contain dots.
        if infer_source_script(target_name, &naming).is_none() {
            let suffix = import_source_suffix(source, Some(&naming))?;
            destination.set_file_name(format!("{target_name}{suffix}"));
        }
    }
    Ok(destination)
}

struct PreparedImportPaths {
    writes: BTreeMap<PathBuf, Vec<u8>>,
    results: Vec<Value>,
    changed_paths: Vec<PathBuf>,
}

fn prepare_import_path_files(
    root: &Path,
    files: &[(PathBuf, PathBuf)],
) -> Result<PreparedImportPaths> {
    let mut writes = BTreeMap::new();
    let mut results = Vec::with_capacity(files.len());
    let mut changed_paths = Vec::with_capacity(files.len());
    for (source, destination) in files {
        let bytes =
            fs::read(source).with_context(|| format!("Failed to read {}", source.display()))?;
        let action = if destination.exists() {
            if fs::read(destination)
                .with_context(|| format!("Failed to read {}", destination.display()))?
                == bytes
            {
                "unchanged"
            } else {
                "overwrite"
            }
        } else {
            "create"
        };
        results.push(json!({
            "path": path_to_sourcemap_relative(root, destination),
            "action": action,
        }));
        if action != "unchanged" {
            writes.insert(destination.clone(), bytes);
            changed_paths.push(destination.clone());
        }
    }
    Ok(PreparedImportPaths {
        writes,
        results,
        changed_paths,
    })
}

fn import_source_suffix(
    source: &Path,
    naming: Option<&config::ProjectScriptNaming>,
) -> Result<String> {
    let name = source
        .file_name()
        .and_then(|value| value.to_str())
        .context("Import source file name is not valid UTF-8")?;
    let lower = name.to_ascii_lowercase();
    if let Some(naming) = naming
        && let Some((_, stem, _)) = infer_source_script(name, naming)
    {
        let prefix_len = stem.as_deref().map_or(4, str::len);
        return Ok(name[prefix_len..].to_string());
    }
    for suffix in [
        ".server.luau",
        ".server.lua",
        ".client.luau",
        ".client.lua",
        ".plugin.luau",
        ".plugin.lua",
        ".model.renium.jsonc",
        ".model.json",
        ".project.jsonc",
        ".project.json",
    ] {
        if lower.ends_with(suffix) {
            return Ok(suffix.to_string());
        }
    }
    source
        .extension()
        .and_then(|value| value.to_str())
        .map(|extension| format!(".{extension}"))
        .context("Import source file has no extension")
}

fn collect_import_path_files(source: &Path, destination: &Path) -> Result<Vec<(PathBuf, PathBuf)>> {
    if source.is_file() {
        let target = if destination.is_dir() {
            destination.join(
                source
                    .file_name()
                    .context("Import source file has no file name")?,
            )
        } else {
            destination.to_path_buf()
        };
        return Ok(vec![(source.to_path_buf(), target)]);
    }
    if !source.is_dir() {
        bail!(
            "Import source is not a file or directory: {}",
            source.display()
        );
    }
    let mut files = Vec::new();
    for entry in WalkDir::new(source).sort_by_file_name() {
        let entry = entry?;
        if entry.file_type().is_file() {
            files.push((
                entry.path().to_path_buf(),
                destination.join(entry.path().strip_prefix(source)?),
            ));
        }
    }
    Ok(files)
}
