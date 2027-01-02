use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Context, Result, anyhow, bail};

use crate::automation::commands::daemon_result;
use crate::automation::op;
use crate::automation::requires::{note_requires, placed_path};
use serde_json::{Value, json};
use walkdir::WalkDir;

use crate::app::mcp::checks::quoted;
use crate::app::output::print_json_output;
use crate::bytecode::add_batch::{moves_between, parse_batch_ops, run_across_services, run_batch};
use crate::bytecode::answer::Refusals;
use crate::bytecode::edit::{
    EditPush, LUAU_AT, ReadBack, bytecode_add_instance, bytecode_desync_package_link,
    bytecode_remove_instance, luau_target, make_parent_folders, stored_instance_path,
};
use crate::bytecode::missing::add_engine_instances;
use crate::bytecode::target::{
    MappedStores, Shared, Target, leading_service, path_of_file, place_parent_words,
    place_project_target, place_project_words,
};
use crate::bytecode::{
    UnknownName, apply_file_mutations, bytecode_set_property, find_service_store, matched_to_move,
    missing_service_store_error, parse_path_segments, place_names, read_store_ahead,
    take_in_script_files,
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
use crate::project::experience::project_path;
use crate::project::layout::configured_project_layout;
use crate::project::localization;
use crate::project::package_links::build_loaded_package_enforcement;
use crate::project::sourcemap::path_to_sourcemap_relative;
use crate::rbx::design;
use crate::rbx::model::{bytecode_export_model, bytecode_import_model};
use crate::roblox::services::DEFAULT_SYNC_SERVICES;
use crate::settings::bytecode::property_edit::{RetainedPropertyColumns, keep_for_edit};
use crate::settings::bytecode::{SettingsBytecode, SettingsBytecodeInstance};
use crate::settings::tree::editor_service_root_index;
use crate::system::files::{
    absolutize_under, canonical_path, exact_path_key as path_slash, path_key,
    service_settings_path, strip_extended_prefix,
};
use crate::system::listing::list_again;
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
    let path = root.join(config::PROJECT_FILE_NAME);
    Ok(config::LoadedProject::new(path, root, project))
}

/// The instances of each store a command resolves its targets in, without
/// their values, each store read once for all of them and for the edit after.
#[derive(Default)]
struct Structures(HashMap<String, (SettingsBytecode, Option<RetainedPropertyColumns>)>);

impl Structures {
    fn read(&mut self, settings_file: &Path) -> Result<&SettingsBytecode> {
        let read = match self.0.entry(path_key(settings_file)) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                find_service_store(settings_file)?;
                entry.insert(read_store_ahead(settings_file)?)
            }
        };
        Ok(&read.0)
    }
}

impl Drop for Structures {
    fn drop(&mut self) {
        let read = std::mem::take(&mut self.0).into_values();
        keep_for_edit(
            read.filter_map(|(document, stored)| Some((document, stored?)))
                .collect(),
        );
    }
}

/// The project as a structural command reads it: each service is composed when
/// it is asked for, and each store read once.
struct Staged {
    loaded: config::LoadedProject,
    own: Rc<Option<config::OwnFiles>>,
    stages: HashMap<String, config::ProjectionStage>,
    structures: Structures,
}

impl Staged {
    fn of(loaded: config::LoadedProject) -> Result<Self> {
        Ok(Self {
            own: config::own_files(&loaded)?,
            loaded,
            stages: HashMap::new(),
            structures: Structures::default(),
        })
    }

    /// With the store of `service` read beside the look into the project's
    /// folders. A folder the project maps gets its store when one of the paths
    /// `named` leads into it.
    fn reading(loaded: config::LoadedProject, service: &str, named: &[&str]) -> Result<Self> {
        let source_root = loaded.root.join(&loaded.project.source_root);
        let mapped = MappedStores::of(&loaded.root);
        for (store, _) in (named.iter()).filter_map(|path| mapped.place(Some(service), path)) {
            // A folder without scripts is told of where a target is not found.
            let _ = find_service_store(&store);
        }
        // A service that stays without a store is told where a target is not found.
        let store = service_settings_path(&source_root.join(service));
        let is_there = find_service_store(&store).is_ok();
        let (own, read) = std::thread::scope(|scope| {
            let reading = scope.spawn(|| is_there.then(|| read_store_ahead(&store).ok()));
            (config::own_files(&loaded), reading.join())
        });
        let read = read.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        let mut read = read.flatten();
        if read.as_ref().is_some_and(|(_, stored)| stored.is_none()) {
            // A script file that moved gets its instance back first, whose id
            // the edit then finds.
            crate::automation::reconcile::locked_in_line(&[&store], || Ok(()))?;
            list_again();
            read = Some(read_store_ahead(&store)?);
        }
        let read = read.map(|read| (path_key(&store), read));
        let staged = Self {
            own: own?,
            loaded,
            stages: HashMap::new(),
            structures: Structures(read.into_iter().collect()),
        };
        if staged.composes(service) {
            // An edit finds an instance of the stage by its id in a store.
            for store in crate::project::storage::store_files(&staged.loaded.root)? {
                let of = crate::project::storage::service_for_store(&source_root, &store);
                if of.as_deref() == Some(service) {
                    take_in_script_files(&store)?;
                }
            }
        }
        Ok(staged)
    }

    /// For a command that puts something into `parent`, which is made where
    /// it is missing.
    fn for_parent(
        loaded: config::LoadedProject,
        service: &str,
        parent: &Target<'_>,
    ) -> Result<Self> {
        let mut staged = match parent.is_given() {
            true => Self::reading(loaded, service, parent.path.as_slice())?,
            false => Self::of(loaded)?,
        };
        let to_make = staged.ready_parent(service, service, parent)?;
        staged.make_parent(service, to_make)?;
        Ok(staged)
    }

    /// Whether `service` has more than its own folder and store.
    fn composes(&self, service: &str) -> bool {
        (self.own.as_ref().as_ref()).is_some_and(|own| !own.hold(service))
    }

    fn stage(&mut self, service: &str) -> Result<&config::ProjectionStage> {
        if !self.stages.contains_key(service) {
            let stage =
                config::stage_some(&self.loaded, self.own.as_ref().as_ref(), &[service], false)?;
            self.stages.insert(service.to_string(), stage);
        }
        Ok(&self.stages[service])
    }

    /// The instances of `service`, with the store they stand in.
    fn instances(&mut self, service: &str) -> Result<(PathBuf, &SettingsBytecode)> {
        let store = service_settings_path(&self.stage(service)?.root().join(service));
        let document = self.structures.read(&store)?;
        Ok((store, document))
    }

    /// Makes the parent that `ready_parent` found missing.
    fn make_parent(&mut self, service: &str, to_make: Option<(PathBuf, String)>) -> Result<()> {
        if let Some((store, path)) = to_make {
            make_parent_folders(&store, &path)?;
            self.read_again(service);
        }
        Ok(())
    }

    /// Forgets what was read before `service` changed, which is composed again
    /// in the same place.
    fn read_again(&mut self, service: &str) {
        list_again();
        self.stages.remove(service);
        self.structures = Structures::default();
    }

    /// Readies the store of `service` for the instances of `from` that a copy
    /// or a move puts into `parent`. Returns the store and the path of a parent
    /// that is still to be made.
    fn ready_parent(
        &mut self,
        from: &str,
        service: &str,
        parent: &Target<'_>,
    ) -> Result<Option<(PathBuf, String)>> {
        let path = parent.path.or(parent.id);
        if let Some(id) = path
            && self
                .stage(service)?
                .canonical_identity(service, id)
                .is_some()
        {
            return Ok(None);
        }
        let mapped = MappedStores::of(&self.loaded.root);
        let mapped = path.and_then(|path| mapped.place(Some(service), path));
        let (store, path) = match &mapped {
            Some((store, below)) => (store.clone(), Some(below.as_str())),
            None => (
                config::project_structural_store_path(&self.loaded, &[service.to_string()])?,
                path,
            ),
        };
        let written = || fs::metadata(&store).and_then(|store| store.modified()).ok();
        let before = written();
        add_engine_instances(&store, path.as_slice(), false)?;
        if self.composes(service) && (service != from || mapped.is_some()) {
            take_in_script_files(&store)?;
        }
        if written() != before {
            self.read_again(service);
        }
        let Some(path) = path.filter(|_| store.is_file()) else {
            return Ok(None);
        };
        let document = self.structures.read(&store)?;
        let is_missing = (Target::path(path).new_place(document, &store)).is_some();
        Ok(is_missing.then(|| (store, path.to_string())))
    }

    /// Returns the target's projected path plus the settings ID it resolved to,
    /// so a dotted path given in place of an ID works everywhere an ID does.
    fn resolve(
        &mut self,
        service: &str,
        target: &Target<'_>,
        target_use: TargetUse,
    ) -> Result<(Vec<String>, Vec<usize>, Option<String>)> {
        if !target.is_given() {
            return Ok((vec![service.to_string()], vec![1], None));
        }
        let _span = crate::app::profile::span("projected target resolve");
        let (settings, document) = self.instances(service)?;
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

    /// The store that holds the target, with its path and its id there.
    fn store_of(
        &mut self,
        service: &str,
        target: &Target<'_>,
        target_use: TargetUse,
        override_packages: bool,
    ) -> Result<(PathBuf, Vec<String>, Option<String>)> {
        let _span = crate::app::profile::span("projected store resolve");
        let (target, target_ordinals, resolved_id) = self.resolve(service, target, target_use)?;
        let settings_id = resolved_id.as_deref();
        let links = build_loaded_package_enforcement(&self.loaded, override_packages)?;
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
        self.stage(service)?;
        let (loaded, stage) = (&self.loaded, &self.stages[service]);
        let defined_elsewhere = || {
            let target = target.join(".");
            let tree = loaded.tree_file();
            let file = stage.source_of(&target).unwrap_or(&tree);
            anyhow!(
                "{target} is defined in {}, not in the {service} store; change it there",
                path_slash(file.strip_prefix(&loaded.root).unwrap_or(file))
            )
        };
        if stage.target_is_transformed(&target)
            || target_use != TargetUse::Parent
                && config::staged_target_is_declarative(loaded, stage, &target, false)?
        {
            return Err(defined_elsewhere());
        }
        let Some(settings_id) = settings_id else {
            let store = config::project_structural_store_path(loaded, &target)?;
            return Ok((real_store(store)?, target, None));
        };
        let store = config::project_structural_store(loaded, &target)?;
        let canonical_id = match stage.canonical_identity(&target[0], settings_id) {
            Some((source, _)) if path_key(source) != path_key(&store) => bail!(
                "Projected instance '{}' resolves to a different canonical store",
                target.join(".")
            ),
            Some((_, canonical_id)) => canonical_id.to_string(),
            None => {
                let document = self.structures.read(&store)?;
                let mut ids = document
                    .instances
                    .iter()
                    .map(|instance| &instance.settings_id);
                if !ids.any(|id| id == settings_id) {
                    return Err(defined_elsewhere());
                }
                settings_id.to_string()
            }
        };
        Ok((real_store(store)?, target, Some(canonical_id)))
    }
}

fn real_store(store: PathBuf) -> Result<PathBuf> {
    match store.exists() {
        true => Ok(canonical_path(&store)?),
        false => Ok(store),
    }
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

/// Where `mv`, `rn` and `rm` find what they are given: in the staged project,
/// or with `--src-root` in the stores of that folder.
struct ProjectStores {
    staged: Option<Staged>,
    src_root: PathBuf,
    override_packages: bool,
    structures: Structures,
}

impl ProjectStores {
    fn open(
        project: Option<&Path>,
        target: &ProjectInstanceArgs,
        targets: &[Target<'_>],
        src_root: Option<&Path>,
        override_packages: bool,
    ) -> Result<Self> {
        let loaded = structural_project(project, &target.project_root, src_root)?;
        let named = (targets.iter()).filter_map(|target| target.path);
        let named = named.collect::<Vec<_>>();
        Ok(Self {
            src_root: match &loaded {
                Some(_) => PathBuf::new(),
                None => structural_source_root(project, &target.project_root, src_root)?,
            },
            staged: loaded
                .map(|loaded| Staged::reading(loaded, &target.service, &named))
                .transpose()?,
            override_packages,
            structures: Structures::default(),
        })
    }

    /// The instances of `service` as the targets name them.
    fn read(&mut self, service: &str) -> Result<&SettingsBytecode> {
        if let Some(staged) = &mut self.staged {
            return Ok(staged.instances(service)?.1);
        }
        let store = service_settings_path(&self.src_root.join(service));
        self.structures.read(&store)
    }

    /// The store and the id of the instance `target` names, of the service
    /// where it names none.
    fn find(
        &mut self,
        service: &str,
        target: &Target<'_>,
        target_use: TargetUse,
    ) -> Result<(PathBuf, String)> {
        let Some(staged) = &mut self.staged else {
            let store = service_settings_path(&self.src_root.join(service));
            let document = self.structures.read(&store)?;
            let index = match target_use {
                TargetUse::Parent => target.find_as_parent(document, &store)?,
                _ => target.find_or_service(document, &store)?,
            };
            let id = document.instances[index].settings_id.clone();
            return Ok((store, id));
        };
        let (store, _, id) =
            staged.store_of(service, target, target_use, self.override_packages)?;
        let id = match id {
            Some(id) => id,
            None => service_root_settings_id(staged.structures.read(&store)?, service)?,
        };
        Ok((store, id))
    }

    /// The store and the ids of the instances of `service` that a command
    /// changes, or with `--where` of the one it searches under.
    fn find_changed(
        &mut self,
        service: &str,
        targets: &[Target<'_>],
        searches: bool,
    ) -> Result<(PathBuf, Vec<String>)> {
        if searches {
            let scope = match targets {
                [] => Target::default(),
                [scope] => scope.clone(),
                _ => bail!("--where takes what matches under one target; give one"),
            };
            let (store, id) = self.find(service, &scope, TargetUse::Source)?;
            return Ok((store, vec![id]));
        }
        let mut stores = Vec::new();
        let mut ids = Vec::new();
        let mut refusals = Refusals::default();
        for (position, target) in targets.iter().enumerate() {
            match self.find(service, target, TargetUse::Changed) {
                Ok((_, id)) if ids.contains(&id) => {}
                Ok((store, id)) => {
                    stores.push(store);
                    ids.push(id);
                }
                Err(error) => refusals.add(position, "", &error),
            }
        }
        refusals.check()?;
        stores.dedup();
        if stores.len() > 1 {
            bail!(
                "The targets are in {} stores of {service}; give those of each store in a call of their own",
                stores.len()
            );
        }
        let store = stores.pop().context("No target is given")?;
        Ok((store, ids))
    }
}

/// The targets a command was given: `-i` and the words after the service.
fn given_targets<'a>(target: &'a ProjectInstanceArgs, words: &'a [String]) -> Vec<Target<'a>> {
    (target.settings_id.as_deref().map(Target::id).into_iter())
        .chain(words.iter().map(|word| Target::path(word)))
        .collect()
}

/// Places the words of `rn` and `cp` on the instance they name, and gives the
/// new name, their last word unless it comes with `-n`.
fn placed_with_name(
    target: &mut ProjectInstanceArgs,
    given: NewNameArgs,
) -> Result<Option<String>> {
    let NewNameArgs { mut new_name, name } = given;
    place_project_target(target, name.is_none().then_some(&mut new_name))?;
    let name = new_name.or(name);
    let word = name.as_deref().unwrap_or_default();
    let is_service = |name: &str| DEFAULT_SYNC_SERVICES.contains(&name);
    let is_file = word.contains(['/', '\\']) && is_luau_source(Path::new(word));
    if is_file || leading_service(word, is_service).is_some_and(|service| service != word) {
        bail!(
            "{word} is a path, and the new name is one name alone; `rbx mv SOURCE PARENT` moves it elsewhere"
        );
    }
    Ok(name)
}

/// Puts the path for a parent given to `cp` or `mv` by its file, or by a name
/// that nothing in `own`, the store of the instance, has. One that nothing at
/// all has stays, for the store to say what it lacks.
fn place_parent(
    to: &mut DestinationArgs,
    parent: Option<&mut String>,
    project_root: &Path,
    own: &SettingsBytecode,
) -> Result<()> {
    let Some(parent) = parent.or(to.parent_settings_id.as_mut()) else {
        return Ok(());
    };
    let target = Target::id(parent);
    let found = target.matches(own, Shared::Refused)?;
    let in_own = found.iter().any(|found| target.is_as_typed(own, *found));
    if to.to_service.is_none()
        && !in_own
        && let Err(error) = place_names(
            &ProjectSourceArgs::at(project_root),
            std::slice::from_mut(parent),
            false,
        )
        && !error.is::<UnknownName>()
    {
        return Err(error);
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
    let mut staged = Staged::of(load_structural_project(project, &target.project_root)?)?;
    let mut deferred = None;
    if !override_packages {
        let (path, ordinals, _) =
            staged.resolve(&target.service, &required(target)?, TargetUse::Source)?;
        let enforcement = build_loaded_package_enforcement(&staged.loaded, false)?;
        let refusal = enforcement.reject_read_only_package_path(&target.service, &path, &ordinals);
        if enforcement.unlink_matches_package(&target.service, &path, &ordinals) {
            deferred = refusal.err();
        } else {
            refusal?;
        }
    }
    let (settings_file, _, settings_id) =
        staged.store_of(&target.service, &required(target)?, TargetUse::Source, true)?;
    Ok((settings_file, settings_id, deferred))
}

/// The projected caller has already applied the read-only link check, with
/// its own `--override-packages`; the store edits it runs pass
/// `override_packages: true` for that reason.
fn metadata_property_change(
    settings_file: PathBuf,
    mut settings_ids: Vec<String>,
    property: &str,
    value: Option<String>,
    push: bool,
) -> BytecodeSetPropertyArgs {
    let settings_id = match settings_ids.len() {
        1 => settings_ids.pop(),
        _ => None,
    };
    BytecodeSetPropertyArgs {
        more_targets: settings_ids,
        ground: false,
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
    let settings_file = if let Some(loaded) = loaded_project {
        let mut staged = Staged::for_parent(loaded, &args.service, &parent)?;
        let (settings_file, _, parent_settings_id) = staged.store_of(
            &args.service,
            &parent,
            TargetUse::Parent,
            args.override_packages,
        )?;
        drop(staged);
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

/// The word of `cp` that is the parent the copy goes under: the one after the
/// source, where it starts with a service or is a folder of one.
fn parent_word(target: &mut ProjectInstanceArgs, name: &mut Option<String>) -> Option<String> {
    let is_service = |name: &str| DEFAULT_SYNC_SERVICES.contains(&name);
    let is_whole = target.settings_id.is_some()
        || leading_service(&target.service, is_service) != Some(target.service.as_str());
    let word = match is_whole && target.target.is_some() {
        true => &mut target.target,
        false => name,
    };
    let path = path_of_file(&target.project_root, word.as_deref()?);
    let path = path.as_ref().or(word.as_ref())?;
    leading_service(path, is_service)?;
    let path = path.clone();
    *word = None;
    Some(path)
}

pub(crate) fn clone_instance_command(
    mut args: CloneInstanceCommandArgs,
    project: Option<&Path>,
) -> Result<()> {
    let mut target = args.target;
    let mut parent = match args.destination.is_given() {
        true => None,
        false => parent_word(&mut target, &mut args.name.new_name),
    };
    let name = placed_with_name(&mut target, args.name)?;
    let loaded = load_structural_project(project, &target.project_root)?;
    let mut staged = Staged::reading(loaded, &target.service, target.target.as_deref().as_slice())?;
    let (source_file, _, source_id) = staged.store_of(
        &target.service,
        &required(&target)?,
        TargetUse::Source,
        args.override_packages,
    )?;
    let source_id = source_id.context("Source instance has no canonical id")?;
    let (source_store, own) = staged.instances(&target.service)?;
    place_parent(
        &mut args.destination,
        parent.as_mut(),
        &target.project_root,
        own,
    )?;
    let is_elsewhere = parent.is_some() || args.destination.is_given();
    let beside;
    let (parent_service, parent) = if is_elsewhere {
        destination(&args.destination, parent.as_deref(), &target.service, own)?
    } else {
        beside = parent_id(own, required(&target)?.find(own, &source_store)?)?;
        (target.service.as_str(), Target::id(&beside))
    };
    let to_make = staged.ready_parent(&target.service, parent_service, &parent)?;
    staged.make_parent(parent_service, to_make)?;
    let (parent_file, _, parent_id) = staged.store_of(
        parent_service,
        &parent,
        TargetUse::Parent,
        args.override_packages,
    )?;
    let parent_id = match parent_id {
        Some(id) => id,
        None => service_root_settings_id(staged.structures.read(&parent_file)?, parent_service)?,
    };
    drop(staged);
    let (mut result, document) = crate::bytecode::edit::clone_stored_instance(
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
            &document,
            &ReadBack::default(),
            EditPush::default(),
        )?;
    }
    rayon::spawn(move || drop(document));
    let placed = match is_elsewhere {
        true => placed_path(&mut result, true),
        false => crate::bytecode::edit::second_of_its_name(&mut result),
    };
    note_requires(&mut result, &placed, args.push)?;
    crate::app::output::print_json_output(&result, false)
}

pub(crate) fn move_instances_command(args: MoveInstanceArgs, project: Option<&Path>) -> Result<()> {
    let mut target = args.target;
    let mut to = args.destination;
    let mut more = args.more;
    let query = args.where_query.as_deref();
    let takes_parent = to.parent_settings_id.is_none();
    // With --where the service alone is a target, so the word after it is
    // the parent.
    let mut parent = None;
    if takes_parent && query.is_some() {
        parent = more.pop();
        if parent.is_none() && to.to_service.is_none() {
            parent = target.target.take();
        }
    }
    let takes_last = takes_parent && query.is_none();
    let (words, last) = place_project_words(&mut target, more, takes_last, true)?;
    let mut parent = parent.or(last);
    target.target = words.first().cloned();
    if query.is_none() {
        required(&target)?;
    }
    if parent.is_none() && !to.is_given() {
        bail!(
            "Say where it goes: rbx mv {} -I PARENT, where PARENT may start with another service",
            target_words(&target)
        );
    }
    let service = target.service.as_str();
    if query.is_none()
        && let Some(path) = parent.as_deref().or(to.parent_settings_id.as_deref())
    {
        let path = match to.to_service.as_deref() {
            Some(service) => format!("{service}.{path}"),
            None => path.to_string(),
        };
        let across = run_across_services(
            Some(service),
            &words,
            |target| json!({ "op": "move", "path": target, "parent": path }),
            (args.push, args.override_packages),
        )?;
        if let Some(result) = across {
            return crate::app::output::print_json_output(&result, false);
        }
    }
    let src_root = args.src_root.as_deref();
    let targets = given_targets(&target, &words);
    let mut stores =
        ProjectStores::open(project, &target, &targets, src_root, args.override_packages)?;
    let (source_file, mut ids) = stores.find_changed(service, &targets, query.is_some())?;
    let own = stores.read(service)?;
    place_parent(&mut to, parent.as_mut(), &target.project_root, own)?;
    let (target_service, parent) = destination(&to, parent.as_deref(), service, own)?;
    let to_make = match &mut stores.staged {
        Some(staged) => staged.ready_parent(service, target_service, &parent)?,
        None => None,
    };
    let is_new = to_make.is_some();
    let (target_file, parent_id) = match to_make {
        Some(place) => place,
        None => stores.find(target_service, &parent, TargetUse::Parent)?,
    };
    drop(stores);
    if source_file == target_file && !is_new {
        let change =
            metadata_property_change(target_file, ids, "Parent", Some(parent_id), args.push);
        return bytecode_set_property(BytecodeSetPropertyArgs {
            override_packages: query.is_none() || args.override_packages,
            where_query: args.where_query,
            ..change
        });
    }
    if let Some(query) = query {
        ids = matched_to_move(&source_file, &ids[0], query, args.override_packages)?;
    }
    let [from, to] = [&source_file, &target_file].map(|store| store.to_string_lossy());
    let ops = moves_between((&from, &ids), (&to, &parent_id));
    let mut result = run_batch(ops, None, Path::new("."), args.push, args.override_packages)?;
    if let Some(object) = result.as_object_mut() {
        object.remove("stores");
        let ops = object.remove("ops");
        let mut ops = ops.as_ref().and_then(Value::as_array).into_iter().flatten();
        let moved = ops.clone().filter(|op| op["op"] == "move");
        let moved = moved.flat_map(|op| match &op["path"] {
            Value::Array(paths) => paths.clone(),
            path => vec![path.clone()],
        });
        let moved = moved.collect::<Vec<_>>();
        match &moved[..] {
            [path] => object.insert("path".to_string(), path.clone()),
            _ => object.insert("instances".to_string(), json!(moved)),
        };
        if let Some(made) = ops.find(|op| op["op"] == "parent") {
            object.insert("createdFolder".to_string(), made["path"].clone());
        }
    }
    if let Some(query) = query {
        result["where"] = json!(query);
        result["matched"] = json!(ids.len());
    }
    crate::app::output::print_json_result(&result, false)
}

fn parent_id(document: &SettingsBytecode, index: usize) -> Result<String> {
    let parent = document.instances[index]
        .parent_index
        .context("A service cannot be copied")?;
    Ok(document.instances[parent].settings_id.clone())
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
    if typed.starts_with("game.") || target.matches(own, Shared::Refused)?.is_empty() {
        return Ok((other, target));
    }
    bail!(
        "{typed} is in {service} and {other} is a service too; give {service}.{typed} or game.{typed}"
    )
}

pub(crate) fn rename_instance_command(
    args: RenameInstanceArgs,
    project: Option<&Path>,
) -> Result<()> {
    let mut target = args.target;
    let name = match args.where_query {
        Some(_) => place_project_target(&mut target, None).map(|()| None),
        None => placed_with_name(&mut target, args.name),
    }?;
    let src_root = args.src_root.as_deref();
    let mut stores = ProjectStores::open(
        project,
        &target,
        &[Target::of_project(&target)],
        src_root,
        args.override_packages,
    )?;
    let (settings_file, settings_id) = match args.where_query {
        Some(_) => stores.find(
            &target.service,
            &Target::of_project(&target),
            TargetUse::Source,
        )?,
        None => stores.find(&target.service, &required(&target)?, TargetUse::Changed)?,
    };
    drop(stores);
    if let Some(query) = args.where_query.as_deref() {
        let replace = args.replace.as_deref().unwrap_or_default();
        let (Some(from), Some(to)) = (replace.first(), replace.get(1)) else {
            bail!("--where needs --replace FROM TO");
        };
        return crate::bytecode::bytecode_rename_where(
            settings_file,
            Some(settings_id),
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
        vec![settings_id],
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
    let (words, _) = place_project_words(&mut target, args.more, false, true)?;
    target.target = words.first().cloned();
    let searches = args.where_query.is_some();
    if !searches {
        required(&target)?;
    }
    let targets = given_targets(&target, &words);
    let mut stores = ProjectStores::open(project, &target, &targets, None, args.override_packages)?;
    let (settings_file, ids) = stores.find_changed(&target.service, &targets, searches)?;
    drop(stores);
    bytecode_remove_instance(BytecodeRemoveInstanceArgs {
        input: BytecodeFileArgs::settings_file(settings_file),
        selector: BytecodeInstanceSelectorArgs::by_settings_id(None),
        more_targets: ids,
        where_query: args.where_query,
        push: args.push,
        no_recursive: args.no_recursive,
        override_packages: !searches || args.override_packages,
        pretty: false,
    })
}

pub(crate) fn desync_package_link_command(
    args: DesyncPackageLinkCommandArgs,
    project: Option<&Path>,
) -> Result<()> {
    let mut target = args.target;
    place_project_target(&mut target, None)?;
    let (settings_file, settings_id, read_only_refusal) =
        projected_unlink_store(project, &target, args.override_packages)?;
    let store_path = stored_service_path(&settings_file, &target.service, settings_id.as_deref())?;
    let linked_in_store = store_has_package_link(&settings_file, settings_id.as_deref())?;
    let studio = match unlink_package_in_studio(project, &store_path, linked_in_store) {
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

#[cfg(test)]
#[test]
fn a_second_comparison_is_told_by_what_it_left_open() {
    for (compared, told) in [
        (
            Ok(
                json!({ "ok": false, "error": "two differ", "daemon": { "resolutionRequired": true } }),
            ),
            "still waiting for a decision: two differ",
        ),
        (
            Ok(json!({ "ok": false, "error": "no Studio" })),
            "compared again and stopped: no Studio",
        ),
        (
            Ok(json!({ "ok": true })),
            "compared again; the review cleared and Live Sync resumed",
        ),
        (
            Err(anyhow::anyhow!("no daemon")),
            "could not compare again: no daemon; run rbx lon",
        ),
    ] {
        assert_eq!(compared_again_summary(compared), told);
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
        ..Default::default()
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
    Ok(stored_instance_path(&document, settings_file, settings_id).unwrap_or(service_root))
}

/// Destroys the PackageLink under the target in the connected edit Studio;
/// Studio does not let a plugin reparent a PackageLink, but destroying it is
/// how Unlink from Package works. None when no Studio holds the place, or the
/// package is in the files alone.
fn unlink_package_in_studio(
    project: Option<&Path>,
    store_path: &EditorInstancePath,
    linked_in_store: bool,
) -> Result<Option<String>> {
    let code = format!(
        "local placed {LUAU_AT}local target = {target} local inst = at(target) if not inst then return {{ found = false, missing = label(target) }} end local link = inst:FindFirstChildOfClass('PackageLink') if not link then return {{ found = true, link = false }} end link:Destroy() return {{ found = true, link = true, removed = inst:FindFirstChildOfClass('PackageLink') == nil, path = inst:GetFullName() }}",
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
            let unasked = crate::automation::script_edit::why_not_asked(&error).is_some();
            return if unasked { Ok(None) } else { Err(error) };
        }
    };
    let outcome = result
        .get("results")
        .and_then(Value::as_array)
        .and_then(|results| results.first())
        .cloned()
        .unwrap_or(Value::Null);
    if outcome.get("found") == Some(&Value::Bool(false)) {
        if linked_in_store {
            return Ok(None);
        }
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
    if design::is_page(&args.model) {
        return import_page(&args);
    }
    if localization::is_table(&args.model) {
        return import_table(&args);
    }
    let loaded = load_structural_project(project, &args.project_root)?;
    let parent = Target {
        path: args.parent.as_deref(),
        id: args.parent_settings_id.as_deref(),
        ..Target::default()
    };
    let mut staged = Staged::for_parent(loaded, &args.service, &parent)?;
    let (settings_file, _, parent_settings_id) = staged.store_of(
        &args.service,
        &parent,
        TargetUse::Parent,
        args.override_packages,
    )?;
    drop(staged);
    bytecode_import_model(BytecodeImportModelArgs {
        input: BytecodeFileArgs::settings_file(settings_file),
        service: args.service,
        model: args.model,
        parent: BytecodeParentArgs {
            parent_settings_id,
            ..Default::default()
        },
        push: args.push,
        pretty: false,
    })
}

/// An imported file goes by its name below the parent: that name, the
/// parent's path, and what stands there already.
fn named_after_file(
    args: &ImportModelCommandArgs,
) -> Result<(String, String, Option<SettingsBytecodeInstance>)> {
    let file = args.model.file_stem().unwrap_or_default().to_string_lossy();
    let words = file.split(|c: char| !c.is_alphanumeric());
    let name = words
        .filter_map(|word| {
            let mut letters = word.chars();
            letters
                .next()
                .map(|first| first.to_uppercase().chain(letters).collect::<String>())
        })
        .collect::<String>();
    let below = args.parent_settings_id.as_ref().or(args.parent.as_ref());
    let parent = match below {
        Some(below) => format!("{}.{below}", args.service),
        None => args.service.clone(),
    };
    let path = format!("{parent}.{name}");
    let store = configured_project_layout(&args.project_root, Path::new("src"))?;
    let store = service_settings_path(&absolutize_under(&store.0, &store.1).join(&args.service));
    let mut held = None;
    if store.is_file() {
        let document = SettingsBytecode::read_file(&store)?;
        let found = Target::path(&path).matches(&document, Shared::Nearest);
        let found = found.unwrap_or_default().first().copied();
        held = found.map(|row| document.instances[row].clone());
    }
    Ok((name, parent, held))
}

/// Puts the rows of a CSV file into the LocalizationTable named after it.
fn import_table(args: &ImportModelCommandArgs) -> Result<()> {
    let (name, parent, held) = named_after_file(args)?;
    let path = format!("{parent}.{name}");
    let csv = fs::read_to_string(&args.model)
        .with_context(|| format!("Failed to read {}", args.model.display()))?;
    if let Some(other) = held
        .as_ref()
        .filter(|held| held.class_name != "LocalizationTable")
    {
        bail!(
            "{path} is a {}. Give the CSV file another name: the table is named after it",
            other.class_name
        );
    }
    let contents = held
        .as_ref()
        .and_then(|held| held.properties.get("Contents"));
    let table = localization::merged(&csv, contents)?;
    let op = json!({
        "op": "upsert", "parent": parent, "name": name, "class": "LocalizationTable",
        "props": { "Contents": table.contents },
    });
    imported(
        args,
        &path,
        vec![op],
        json!({ "texts": table.entries, "languages": table.languages, "notes": table.notes }),
    )
}

/// Builds an HTML page as Roblox UI, a ScreenGui named after the file.
fn import_page(args: &ImportModelCommandArgs) -> Result<()> {
    let (name, parent, held) = named_after_file(args)?;
    let path = format!("{parent}.{name}");
    if held.is_some() {
        bail!("{path} exists. To build the design anew, remove it first with `rbx rm {path}`");
    }
    let design::Built { ops, notes } = design::build(&args.model, &name, &parent)?;
    let told = json!({ "instances": ops.len(), "notes": notes });
    imported(args, &path, ops, told)
}

/// Applies the ops an imported file came to, and tells `told` of it.
fn imported(args: &ImportModelCommandArgs, path: &str, ops: Vec<Value>, told: Value) -> Result<()> {
    let ops = parse_batch_ops(&Value::from(ops).to_string())?;
    let mut result = run_batch(
        ops,
        None,
        &args.project_root,
        args.push,
        args.override_packages,
    )?;
    if let Some(result) = result.as_object_mut() {
        for told in ["ops", "applied", "truncated", "stores"] {
            result.remove(told);
        }
    }
    result["path"] = json!(path);
    for (key, value) in told.as_object().into_iter().flatten() {
        result[key] = value.clone();
    }
    print_json_output(&result, false)
}

fn export_model_of_play(args: &ExportModelCommandArgs) -> Result<()> {
    anyhow::ensure!(
        args.output.extension().is_some_and(|kind| kind == "rbxm"),
        "A running test gives a .rbxm file"
    );
    let path = [
        Some(args.target.service.as_str()),
        args.target.target.as_deref(),
    ];
    let path = path.into_iter().flatten().collect::<Vec<_>>().join(".");
    let answer = crate::automation::commands::daemon_result(
        crate::automation::op::PLAY_MODEL,
        None,
        json!({
            "path": path,
            "client": args.client,
            "output": std::path::absolute(&args.output)?,
        }),
        false,
        None,
    )?;
    print_json_output(&answer, false)
}

pub(crate) fn export_model_command(
    args: ExportModelCommandArgs,
    project: Option<&Path>,
) -> Result<()> {
    if args.server || args.client {
        return export_model_of_play(&args);
    }
    let mut target = args.target;
    place_project_target(&mut target, None)?;
    let mut staged = Staged::of(load_structural_project(project, &target.project_root)?)?;
    let (_, _, settings_id) =
        staged.resolve(&target.service, &required(&target)?, TargetUse::Source)?;
    let settings_file =
        service_settings_path(&staged.stage(&target.service)?.root().join(&target.service));
    staged.structures = Structures::default();
    if localization::is_table(&args.output) {
        let document = SettingsBytecode::read_file(&settings_file)?;
        let mut held = document.instances.iter();
        let contents = held
            .find(|held| Some(&held.settings_id) == settings_id.as_ref())
            .filter(|held| held.class_name == "LocalizationTable")
            .context("Only a LocalizationTable is written as a CSV file")?
            .properties
            .get("Contents");
        let before = fs::read_to_string(&args.output).unwrap_or_default();
        let contents = contents.and_then(Value::as_str).unwrap_or("[]");
        let csv = config::localization_json_to_csv(contents, &before)?;
        fs::write(&args.output, &csv)
            .with_context(|| format!("Failed to write {}", args.output.display()))?;
        return print_json_output(&json!({ "ok": true, "output": args.output }), false);
    }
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
    let place = args.path_json.as_deref().map(parse_path_segments);
    let place = place.transpose()?;
    let (destination, src_dir) = if let Some(place) = &place {
        let loaded = loaded.as_ref().context("No Renium project was found")?;
        let destination = import_path_json_destination(&source, loaded, place)?;
        (destination, configured_src_dir)
    } else {
        let destination = args
            .destination
            .as_deref()
            .context("ip imports a script file with --path-json or a directory with --destination; import places with pi and models with mip")?;
        let destination = PathBuf::from(project_path(&root, &destination.to_string_lossy()));
        config::validate_relative_portable_path(&destination, "destination")?;
        (root.join(destination), configured_src_dir)
    };
    let files = collect_import_path_files(&source, &destination)?;
    if args.push {
        if loaded.is_none() {
            loaded = Some(config::load_project(None, Some(&root))?);
        }
        let project = loaded.as_ref().context("No Renium project was found")?;
        let services = (files.iter())
            .map(|(_, target)| config::services_of_source(project, target))
            .collect::<Result<Vec<_>>>()?;
        let services = services.into_iter().flatten().collect();
        let projection = config::stage_to_read(project, Some(&services))?;
        for (_, target) in &files {
            validate_import_destination_ownership(project, &projection, target)?;
        }
    }
    let PreparedImportPaths {
        writes,
        named,
        mut changed_paths,
    } = prepare_import_path_files(&root, &files, &destination)?;
    let mut result = json!({ "ok": true });
    if files.iter().any(|(_, target)| *target != destination) {
        result["destination"] = json!(path_to_sourcemap_relative(&root, &destination));
    }
    for (action, mut names) in named {
        let more = names.len().saturating_sub(IMPORTED_LISTED);
        if more > 0 && action != "overwrite" {
            names.truncate(IMPORTED_LISTED);
            names.push(format!("+{more} more"));
        }
        result[action] = json!(names);
    }
    if args.dry_run {
        result["dryRun"] = json!(true);
        return print_json_output(&result, false);
    }
    apply_file_mutations(&writes, &[])?;
    if let (Some(place), Some(project)) = (&place, loaded.as_ref()) {
        match crate::bytecode::edit::register_imported_script(project, place, &destination) {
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
                result["settingsId"] = instance["settingsId"].clone();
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
        if config::staged_target_is_declarative(loaded, projection, &target, true)? {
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
    segments: &[String],
) -> Result<PathBuf> {
    if segments.len() < 2 {
        bail!("--path-json must include a service and target name");
    }
    let mut relative = PathBuf::new();
    for segment in segments {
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

/// So many files of an imported folder are named one by one.
pub(crate) const IMPORTED_LISTED: usize = 20;

struct PreparedImportPaths {
    writes: BTreeMap<PathBuf, Vec<u8>>,
    /// The files by what the import does to them, those of a folder by their
    /// paths in it.
    named: BTreeMap<&'static str, Vec<String>>,
    changed_paths: Vec<PathBuf>,
}

fn prepare_import_path_files(
    root: &Path,
    files: &[(PathBuf, PathBuf)],
    folder: &Path,
) -> Result<PreparedImportPaths> {
    let mut writes = BTreeMap::new();
    let mut named = BTreeMap::<_, Vec<_>>::new();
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
        let below = if destination == folder { root } else { folder };
        let name = path_to_sourcemap_relative(below, destination);
        named.entry(action).or_default().push(name);
        if action != "unchanged" {
            writes.insert(destination.clone(), bytes);
            changed_paths.push(destination.clone());
        }
    }
    Ok(PreparedImportPaths {
        writes,
        named,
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
        ".model.jsonc",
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
