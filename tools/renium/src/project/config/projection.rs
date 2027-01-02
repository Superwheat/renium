use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, Once};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use globset::escape as escape_glob;
use rayon::prelude::*;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

use crate::bytecode::fold_derived_property;
use crate::editor::document::change_class;
use crate::editor::paths::{
    build_editor_source_paths_by_index, has_own_text, infer_source_script, run_context_name,
    script_of_folder, source_context,
};
use crate::editor::sync::is_lua_source_class;
use crate::editor::twins::{self, Sibling};
use crate::project::sourcemap::path_to_sourcemap_relative;
use crate::rbx::encode::{normalize_project_typed_value, saved_property};
use crate::rbx::model::is_service_class;
use crate::roblox::services::container_class;
use crate::settings::bytecode::{
    SettingsBytecode, SettingsBytecodeInstance, is_reference_object, reindex_reference_indices,
};
use crate::settings::equivalence::migrate_legacy_property;
use crate::settings::instance::{PropertyScope, remap_ref_indices};
use crate::settings::tree::{editor_child_stems, settings_children_by_parent};
use crate::system::contents::note_own;
use crate::system::files::{
    FILES_PER_TASK, FOLDERS_PER_TASK, KEPT_STAGE_PREFIX, atomic_write_file, canonical_path,
    clear_directory, create_unique_directory, exact_path_key, hex, is_spelled_otherwise,
    make_folder, normalized_child_stem_key, path_extension_is, reach, retry_denied,
    service_settings_path, sha256_hex, sweep_abandoned, unless_gone,
    validate_filesystem_instance_name,
};
use crate::system::listing::{Listing, held_once, is_folder, is_private, link_refusal, list_again};
use crate::system::text::few;

use super::adapter_format::{
    AdapterFormat, adapter_format, format_of_file, localization_csv_to_json, render_adapter,
    validate_adapter_source,
};
use super::model_json::{contains_reference_value, stage_model_json};
use super::parts::{
    has_some_services, note_told_services, noted_as_told, remembered_projects, syncs_parts,
};
use super::projection_references::{
    ReferenceIndex, canonicalize_projection_references, complete_outward_references,
    rojo_references,
};
use super::syncback::{
    extract_projection_subtree, is_nested_project_path, owners_in, projection_copy,
    projection_instance_path_parts, reverse_owners, stabilize_reference_indices_with_paths,
};
use super::validation::{validate_nested_project, validate_project};
use super::write_back::Lookup;
use super::{
    AdapterDirection, AdapterSpec, CachedProjection, CompiledProjection, FilterAction,
    FilterDirection, FilterRule, FilterScope, LoadedProject, MetadataSidecar, MountOwnership,
    NESTED_STAGE_STACK, OwnedFilterCandidate, PROJECT_SCHEMA_VERSION, PROJECTION_CACHE,
    ProjectMount, ProjectNode, ProjectScriptNaming, ProjectTarget, ProjectionEntry,
    ProjectionFieldOwner, ProjectionInputStamp, ProjectionInputs, ProjectionStage,
    ProjectionTransform, ReverseOwner, ScriptExtensionPolicy, StageRecord, StageRoot, StagedPlaces,
    SyncRule, absolute_path, active_target_ordinals, cache_nested_script_naming,
    cache_script_naming, compile_glob, default_project_in, default_projects_of,
    filter_allows_scope, filter_path_segments, folder_project, is_default_project,
    keep_stage_document, left_copy, lent, load_nested_project, mapped_sources,
    maps_folder_projects, name_and_row, names_alone, names_of, nested_project_name, note_stage,
    path_key, path_segments, path_slash, project_script_naming, project_source_to_staged_relative,
    project_source_to_staged_relatives, project_tree_nodes, projection_path_key,
    read_metadata_sidecar, record_projection_identity, recording_stage,
    remove_cached_script_naming, resolve_project_write_path, rojo_default_sync_rules,
    script_namings_below, source_owner_relative_path, staged_apart, take_script_namings,
    take_stage_document, validate_instance_target, with_project_target, with_row,
    with_target_parts,
};
use crate::system::LockRecover;

pub(super) fn compile_projection(loaded: &LoadedProject) -> CompiledProjection {
    let mut entries = Vec::new();
    for (target, node) in project_tree_nodes(&loaded.project.tree) {
        if let Some(path) = node.path.as_deref() {
            entries.push(projection_entry(
                "tree",
                &path_slash(path),
                &target.join("."),
                None,
                None,
            ));
        }
    }
    for mount in &loaded.project.mounts {
        let target = mount.target.key();
        entries.push(projection_entry(
            "mount",
            &path_slash(&mount.source),
            &target,
            Some(mount.ownership),
            None,
        ));
    }
    for adapter in &loaded.project.adapters {
        let target = adapter.target.key();
        entries.push(projection_entry(
            "adapter",
            &path_slash(&adapter.source),
            &target,
            None,
            Some(adapter.direction),
        ));
    }
    for rule in &loaded.project.sync_rules {
        entries.push(projection_entry(
            "sync-rule",
            &rule.pattern,
            &rule.middleware,
            None,
            None,
        ));
    }
    for pattern in &loaded.project.glob_ignore_paths {
        entries.push(projection_entry("ignore", pattern, "", None, None));
    }
    entries.sort_by(|a, b| (&a.target, &a.source).cmp(&(&b.target, &b.source)));
    CompiledProjection {
        schema_version: PROJECT_SCHEMA_VERSION,
        project: loaded.path.display().to_string(),
        entries,
    }
}

/// The files and folders of the project that hold a service: its own, those
/// mapped into it, and the project file.
pub(crate) fn files_of_service(loaded: &LoadedProject, service: &str) -> Vec<PathBuf> {
    let folder = loaded.root.join(&loaded.project.source_root).join(service);
    let below = format!("{service}.");
    let mapped = compile_projection(loaded)
        .entries
        .into_iter()
        .filter(|entry| {
            matches!(entry.kind.as_str(), "tree" | "mount" | "adapter")
                && (entry.target == service || entry.target.starts_with(&below))
        });
    let mut files = (mapped.map(|entry| loaded.root.join(entry.source))).collect::<Vec<_>>();
    let store = service_settings_path(&folder);
    files.extend([store.with_extension(""), store, folder]);
    files.extend(loaded.own_files());
    files
}

fn projection_entry(
    kind: &str,
    source: &str,
    target: &str,
    ownership: Option<MountOwnership>,
    direction: Option<AdapterDirection>,
) -> ProjectionEntry {
    let mut digest = Sha256::new();
    digest.update(kind.as_bytes());
    digest.update([0]);
    digest.update(source.as_bytes());
    digest.update([0]);
    digest.update(target.as_bytes());
    let id = format!("projection:{}", hex(&digest.finalize()));
    ProjectionEntry {
        id,
        kind: kind.to_string(),
        source: source.to_string(),
        target: target.to_string(),
        ownership,
        direction,
    }
}

pub fn project_requires_temporary_stage(loaded: &LoadedProject) -> Result<bool> {
    if !loaded.project.mounts.is_empty()
        || !loaded.project.adapters.is_empty()
        || syncs_parts(loaded)
        || remembered_projects(&loaded.root).is_dir()
    {
        return Ok(true);
    }
    let source_root = loaded.root.join(&loaded.project.source_root);
    if !source_root.is_dir() {
        return Ok(noted_as_told(&loaded.root).is_some_and(|told| !told.is_empty()));
    }
    let listing = Listing::of(&source_root);
    let of_all = (source_root.as_path(), &*listing);
    let to_told = (source_root.as_path(), Some(&*listing));
    let mut files = listing.all_under(&source_root)?.iter();
    Ok(files.any(|file| is_metadata_sidecar(file))
        || source_files_require_stage(loaded, of_all)?
        || !services_told_by_the_copy(loaded, to_told, &BTreeSet::new())?.is_empty())
}

/// The services but `others` in `source_root` that `is_told_by_the_copy`, with
/// the `listing` of that where there is one.
fn services_told_by_the_copy(
    loaded: &LoadedProject,
    (source_root, listing): (&Path, Option<&Listing>),
    others: &BTreeSet<String>,
) -> Result<Vec<String>> {
    if !loaded.shares_with_rojo() {
        return Ok(Vec::new());
    }
    let look = || {
        let mut told = Vec::new();
        let level = match listing {
            Some(_) => None,
            None => Some(Listing::level(source_root)?),
        };
        let folders = listing.or(level.as_ref()).into_iter();
        let folders = folders.flat_map(|listing| listing.folders_under(source_root));
        for folder in folders.filter(|folder| folder.parent() == Some(source_root)) {
            let Some(service) = folder.file_name().and_then(OsStr::to_str) else {
                continue;
            };
            // To know a class can take the whole database of them, and a look
            // into a folder that is not listed all of its files.
            let holds_service = || crate::project::storage::holds_service(folder);
            let by_name = listing.is_none() || !service.starts_with(char::is_uppercase);
            if (!by_name || holds_service())
                && is_told_by_the_copy(loaded, folder, listing)?
                && (by_name || holds_service())
            {
                told.push(service.to_string());
            }
        }
        Ok(told)
    };
    let mut told = match noted_as_told(&loaded.root) {
        Some(noted) => noted,
        None if is_private(source_root) => look()?,
        None => held_once(AskedTold(loaded.path.clone()), |_| true, look)?,
    };
    told.retain(|service| !others.contains(service));
    Ok(told)
}

#[derive(PartialEq)]
struct AskedTold(PathBuf);

/// Has the copy at `root` of a project, or of some of its files, be read as the
/// project itself is.
pub(crate) fn note_how_read(root: &Path, loaded: &LoadedProject) -> Result<()> {
    let source_root = loaded.root.join(&loaded.project.source_root);
    let told = match source_root.is_dir() {
        true => services_told_by_the_copy(loaded, (&source_root, None), &BTreeSet::new())?,
        false => Vec::new(),
    };
    note_told_services(root, &told)
}

/// Whether only the copy of a project tells what `folder` of it holds, or did
/// since this started: files of one name are an instance each where Rojo reads
/// them too, and so is a folder with nothing in it.
fn is_told_by_the_copy(
    loaded: &LoadedProject,
    folder: &Path,
    listing: Option<&Listing>,
) -> Result<bool> {
    static TOLD: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
    if !loaded.shares_with_rojo() {
        return Ok(false);
    }
    if let Some(noted) = noted_as_told(&loaded.root) {
        let service = folder.file_name().and_then(OsStr::to_str);
        return Ok(noted.iter().any(|noted| Some(noted.as_str()) == service));
    }
    if TOLD.lock_recover().contains(folder) {
        return Ok(true);
    }
    let own = listing.is_none().then(|| Listing::of(folder));
    let listing = listing.or(own.as_deref()).context("No listing")?;
    let _span = crate::app::profile::span("files of one name looked for");
    let naming = super::project_script_naming(&loaded.project);
    let (mut names, mut filled) = (ahash::AHashSet::new(), ahash::AHashSet::new());
    let mut is_told = false;
    // The text of a path is compared faster than its parts.
    fn above(path: &Path) -> Option<&OsStr> {
        path.parent().map(Path::as_os_str)
    }
    for file in listing.all_under(folder)? {
        filled.insert(above(file));
        let name = file.file_name().and_then(OsStr::to_str);
        let script = name.and_then(|name| infer_source_script(name, &naming));
        if let Some((_, name, _)) = script {
            let name = name.map(|name| name.to_lowercase());
            is_told |= !names.insert((above(file), name));
        }
    }
    let below = listing.folders_under(folder).iter();
    let below = below.filter(|below| *below != folder).collect::<Vec<_>>();
    filled.extend(below.iter().map(|below| above(below)));
    is_told |= below.iter().any(|below| {
        let name = below.file_name().and_then(OsStr::to_str);
        !filled.contains(&Some(below.as_os_str()))
            || names.contains(&(above(below), name.map(str::to_lowercase)))
    });
    if is_told {
        TOLD.lock_recover().insert(folder.to_path_buf());
    }
    Ok(is_told)
}

pub(super) fn project_tree_requires_stage(loaded: &LoadedProject) -> bool {
    let mut tree = loaded.project.tree.iter();
    tree.any(|(service, node)| node_requires_stage(loaded, service, node))
}

fn node_requires_stage(loaded: &LoadedProject, service: &str, node: &ProjectNode) -> bool {
    let direct_source = loaded.root.join(&loaded.project.source_root).join(service);
    node.path
        .as_deref()
        .is_some_and(|path| absolute_path(&loaded.root.join(path)) != absolute_path(&direct_source))
        || node_declares_more_than_a_path(node)
}

/// Whether a service has its instances in its own folder and store alone, as
/// in a project that maps nothing.
pub(crate) struct OwnFiles {
    source_root: PathBuf,
    /// The services that something else gives instances or values, and those
    /// whose folders hold what belongs elsewhere or describes instances.
    mapped: BTreeSet<String>,
    /// Those of them whose folders hold what belongs elsewhere, or that a file
    /// beside these describes or makes.
    shared: BTreeSet<String>,
    /// The project maps the folder of all services.
    none: bool,
    /// The project says of whole classes or names that they do not sync.
    filtered: bool,
}

impl OwnFiles {
    pub(crate) fn of(loaded: &LoadedProject) -> Result<Self> {
        let source_root = absolute_path(&loaded.root.join(&loaded.project.source_root));
        let ignores_unknown = loaded.project.root.ignore_unknown_instances == Some(true);
        let mut own = Self {
            none: false,
            filtered: ignores_unknown || !loaded.project.filters.is_empty(),
            mapped: BTreeSet::new(),
            shared: BTreeSet::new(),
            source_root,
        };
        let ruled = !loaded.project.sync_rules.is_empty();
        let ignoring = !loaded.project.glob_ignore_paths.is_empty();
        for (service, node) in &loaded.project.tree {
            if node_requires_stage(loaded, service, node) {
                own.mapped.insert(service.clone());
                let nodes = project_tree_nodes(&BTreeMap::from([(service.clone(), node.clone())]));
                let folder = own.source_root.join(service);
                for path in nodes.into_iter().filter_map(|(_, node)| node.path) {
                    let source = absolute_path(&loaded.root.join(path));
                    if source != folder {
                        own.leave_out(&source);
                    }
                }
            }
        }
        for mount in &loaded.project.mounts {
            (own.mapped).extend(target_segments(&mount.target)?.into_iter().next());
            own.leave_out(&loaded.root.join(&mount.source));
        }
        for adapter in &loaded.project.adapters {
            (own.mapped).extend(target_segments(&adapter.target)?.into_iter().next());
            let output = adapter.output.as_deref();
            for path in std::iter::once(adapter.source.as_path()).chain(output) {
                own.leave_out(&loaded.root.join(path));
            }
        }
        if own.none || !own.source_root.is_dir() {
            return Ok(own);
        }
        let listing = Listing::of(&own.source_root);
        for file in listing.all_under(&own.source_root)? {
            let relative = file.strip_prefix(&own.source_root)?;
            let mut parts = relative.components();
            let first = parts.next().and_then(|part| part.as_os_str().to_str());
            let elsewhere = if parts.next().is_none() {
                let service = service_of_root_file(loaded, file)?;
                own.shared.extend(service.clone());
                service
            } else if first.is_some_and(|service| !own.mapped.contains(service))
                && (is_metadata_sidecar(file)
                    || ruled && matching_sync_rule(loaded, relative, file)?.is_some()
                    || ignoring && path_is_ignored(loaded, file)?)
            {
                first.map(str::to_string)
            } else {
                None
            };
            own.mapped.extend(elsewhere);
        }
        let told =
            services_told_by_the_copy(loaded, (&own.source_root, Some(&listing)), &own.mapped)?;
        own.mapped.extend(told);
        Ok(own)
    }

    fn leave_out(&mut self, source: &Path) {
        let source = absolute_path(source);
        self.none |= self.source_root.starts_with(&source);
        let below = source.strip_prefix(&self.source_root).ok();
        let service = below.and_then(|below| below.components().next());
        let service = service.and_then(|service| service.as_os_str().to_str());
        self.mapped.extend(service.map(str::to_string));
        self.shared.extend(service.map(str::to_string));
    }

    pub(crate) fn hold(&self, service: &str) -> bool {
        let filtered = self.filtered && !self.mapped.is_empty();
        !self.none && !filtered && !self.mapped.contains(service)
    }

    /// Where in a service something other than its stores and scripts tells
    /// what the files hold, or none where that is not told.
    pub(crate) fn places_in(
        &self,
        loaded: &LoadedProject,
        service: &str,
    ) -> Result<Option<Vec<ToldPlace>>> {
        if self.none || self.filtered || self.shared.contains(service) {
            return Ok(None);
        }
        let mut places = Vec::new();
        let of_service = self.source_root.join(service);
        places_of_files(loaded, (&self.source_root, &of_service), &[], &mut places)?;
        places_of_project(loaded, &[], Some(service), &mut places)?;
        Ok(Some(places))
    }
}

/// An instance that something other than a store or a script tells of.
#[derive(Clone)]
pub(crate) struct ToldPlace {
    pub(crate) target: Vec<String>,
    /// It tells values of that instance, which are in no store then.
    pub(crate) with_values: bool,
    /// It tells of the instances in it as well.
    pub(crate) with_below: bool,
    /// What it does not know stays in Studio alone.
    pub(crate) ignores_unknown: bool,
}

/// Those that the project `loaded` gives of the instance at `above`, or of one
/// service `only`.
fn places_of_project(
    loaded: &LoadedProject,
    above: &[String],
    only: Option<&str>,
    places: &mut Vec<ToldPlace>,
) -> Result<()> {
    let wanted = |inside: &[String]| only.is_none_or(|service| inside[0] == service);
    for (inside, node) in project_tree_nodes(&loaded.project.tree) {
        if wanted(&inside) {
            let mut place = ToldPlace {
                target: [above, &inside].concat(),
                with_values: node.path.is_none() || node_declares_more_than_a_path(&node),
                with_below: false,
                ignores_unknown: node.ignore_unknown_instances.unwrap_or(false),
            };
            if let Some(path) = &node.path {
                places_of_source(loaded, path, above.is_empty(), (&mut place, places))?;
            }
            places.push(place);
        }
    }
    for mount in &loaded.project.mounts {
        let inside = target_segments(&mount.target)?;
        if wanted(&inside) {
            let is_shared = mount.ownership != MountOwnership::Exclusive;
            let mut place = ToldPlace {
                target: [above, &inside].concat(),
                with_values: is_shared,
                with_below: is_shared,
                ignores_unknown: is_shared,
            };
            let source = &mount.source;
            places_of_source(loaded, source, above.is_empty(), (&mut place, places))?;
            places.push(place);
        }
    }
    for adapter in &loaded.project.adapters {
        let inside = target_segments(&adapter.target)?;
        if wanted(&inside) {
            places.push(ToldPlace {
                target: [above, &inside].concat(),
                with_values: true,
                with_below: true,
                ignores_unknown: adapter.direction != AdapterDirection::ToProject,
            });
        }
    }
    Ok(())
}

/// Those in the file or folder that the instance at `place` is made of: of a
/// library, what its own project says.
fn places_of_source(
    loaded: &LoadedProject,
    path: &Path,
    outermost: bool,
    (place, places): (&mut ToldPlace, &mut Vec<ToldPlace>),
) -> Result<()> {
    let source = absolute_path(&loaded.root.join(path));
    let library = folder_project(loaded, &source)?;
    match &library {
        Some(library) if outermost && library.project.filters.is_empty() => {
            let root = &library.project.root;
            place.with_values |= node_declares_more_than_a_path(root);
            place.with_below |= root.class_name.as_deref() == Some("DataModel");
            place.ignores_unknown |= root.ignore_unknown_instances.unwrap_or(false);
            let folder = absolute_path(&library.root.join(&library.project.source_root));
            places_of_files(library, (&folder, &folder), &place.target, places)?;
            places_of_project(library, &place.target, None, places)
        }
        None if source.is_dir() => {
            places_of_files(loaded, (&source, &source), &place.target, places)
        }
        _ => {
            place.with_below = true;
            Ok(())
        }
    }
}

/// Those that the files under `below` give, but for scripts that are what
/// their names say. It is or stands in `source`, the folder of the instance at
/// `target`.
fn places_of_files(
    loaded: &LoadedProject,
    (source, below): (&Path, &Path),
    target: &[String],
    places: &mut Vec<ToldPlace>,
) -> Result<()> {
    if !below.is_dir() {
        return Ok(());
    }
    let naming = project_script_naming(&loaded.project);
    let folder = target.iter().collect::<PathBuf>();
    for file in Listing::of(below).all_under(below)? {
        let relative = file.strip_prefix(source)?;
        if is_metadata_sidecar(file) {
            places.push(ToldPlace {
                target: metadata_sidecar_target(loaded, &folder.join(relative))?,
                with_values: true,
                with_below: false,
                ignores_unknown: reach(file, |at| fs::read_to_string(at))?
                    .contains("gnoreUnknownInstances"),
            });
            continue;
        }
        let file_name = file.file_name().and_then(OsStr::to_str).unwrap_or_default();
        let rule = matching_sync_rule(loaded, relative, file)?;
        let is_ignored =
            !loaded.project.glob_ignore_paths.is_empty() && path_is_ignored(loaded, file)?;
        let mut parent = path_segments(relative.parent().unwrap_or(Path::new("")));
        let name = match (infer_source_script(file_name, &naming), rule) {
            (Some((_, leaf, _)), rule) if is_ignored || rule.is_some() => leaf,
            (None, Some(rule)) if !is_ignored && makes_an_instance(rule) => {
                if file.parent().and_then(default_project_in).as_ref() == Some(file) {
                    parent.pop();
                }
                Some(sync_rule_instance_name(rule, relative, file)?)
            }
            _ => continue,
        };
        parent.extend(name.filter(|name| name != "init"));
        places.push(ToldPlace {
            target: [target, &parent].concat(),
            with_values: true,
            with_below: true,
            ignores_unknown: false,
        });
    }
    Ok(())
}

fn source_files_require_stage(
    loaded: &LoadedProject,
    (source_root, listing): (&Path, &Listing),
) -> Result<bool> {
    if loaded.project.sync_rules.is_empty() && loaded.project.glob_ignore_paths.is_empty() {
        return Ok(false);
    }
    for file in listing.all_under(source_root)? {
        let relative = file.strip_prefix(source_root)?;
        if matching_sync_rule(loaded, relative, file)?.is_some()
            || (!loaded.project.glob_ignore_paths.is_empty() && path_is_ignored(loaded, file)?)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn fresh_projection_stage(parent: &Path, prefix: &str) -> Result<PathBuf> {
    create_unique_directory(parent, prefix)
}

/// A project whose source root is read as it stands.
fn unstaged_project(loaded: &LoadedProject) -> ProjectionStage {
    let root = loaded.root.join(&loaded.project.source_root);
    cache_script_naming(&root, loaded);
    ProjectionStage {
        root,
        copy: None,
        services: BTreeMap::new(),
        own: HashMap::new(),
        dated: BTreeMap::new(),
        kept: None,
    }
}

/// The filters that keep some of what Studio has from the files.
pub(crate) fn filters_from_files(loaded: &LoadedProject) -> impl Iterator<Item = &FilterRule> {
    (loaded.project.filters.iter()).filter(|rule| {
        rule.action == FilterAction::Ignore && rule.direction != FilterDirection::FilesToStudio
    })
}

/// `stage_project` for what Studio has, which goes through a copy also where
/// only filters ask for it.
pub fn stage_captured(loaded: &LoadedProject) -> Result<ProjectionStage> {
    stage_project_if(loaded, filters_from_files(loaded).next().is_some())
}

pub fn stage_project(loaded: &LoadedProject) -> Result<ProjectionStage> {
    stage_project_if(loaded, false)
}

fn stage_project_if(loaded: &LoadedProject, is_needed: bool) -> Result<ProjectionStage> {
    let _span = crate::app::profile::span("project stage");
    let validating = crate::app::profile::span("project validate");
    validate_project(loaded)?;
    drop(validating);
    let needed = crate::app::profile::span("project stage needed");
    let temporary = is_needed || project_requires_temporary_stage(loaded)?;
    drop(needed);
    if !temporary {
        return Ok(unstaged_project(loaded));
    }
    let copy = projection_copy(loaded)?;
    let services = stage_services(loaded, &copy.0, staged_services(loaded)?, false)?;
    let whole = !has_some_services(&loaded.root);
    complete_outward_references(&services, (&copy.0, &copy.0), whole)?;
    Ok(ProjectionStage::of_copy(copy, services))
}

/// A folder read the way Rojo reads one that a project maps.
pub(crate) struct FolderInstances {
    pub(crate) instances: SettingsBytecode,
    pub(crate) scripts: Vec<FolderScript>,
    _copy: StageRoot,
}

pub(crate) struct FolderScript {
    /// Where it belongs below the folder, under its name in Rojo.
    pub(crate) place: PathBuf,
    pub(crate) file: PathBuf,
    pub(crate) class_name: &'static str,
    pub(crate) leaf_name: Option<String>,
    pub(crate) run_context: Option<String>,
}

impl FolderScript {
    /// The place of its instance in the folder.
    pub(crate) fn instance(&self) -> PathBuf {
        match &self.leaf_name {
            Some(name) => self.place.with_file_name(name),
            None => self
                .place
                .parent()
                .map_or_else(PathBuf::new, Path::to_path_buf),
        }
    }
}

/// What `folder` holds as the instance `name` of `service`.
pub(crate) fn read_folder(
    project_root: &Path,
    folder: &Path,
    service: &str,
    name: &str,
) -> Result<FolderInstances> {
    let path = project_root.join("default.project.json");
    let tree = json!({ "tree": { service: { name: { "$path": folder } } } });
    let mut project = super::convert_rojo_value(&path, &tree)?;
    project.source_root = Path::new(".renium").join("no-services");
    let loaded = LoadedProject::new(path, project_root.to_path_buf(), project);
    let copy = projection_copy(&loaded)?;
    let of_service = vec![(service.to_string(), HashSet::new())];
    stage_services_over(&loaded, &copy.0, of_service, (true, true))?;

    let service_dir = copy.0.join(service);
    let mut document = SettingsBytecode::read_file(&service_settings_path(&service_dir))?;
    let source_paths = build_editor_source_paths_by_index(&document, service, &service_dir);
    for (instance, path) in document.instances.iter_mut().zip(source_paths) {
        if is_lua_source_class(&instance.class_name)
            && let Some(Value::String(text)) = instance.properties.remove("Source")
            && let Some(path) = path.filter(|path| !lent::stands(path))
        {
            make_folder(path.parent().unwrap_or(&service_dir))?;
            reach(path, |at| fs::write(at, &text))?;
        }
    }
    let root = find_document_target(&document, &[service.to_string(), name.to_string()])?;
    let staged = service_dir.join(name);
    let mut files = lent::below(&staged);
    for entry in WalkDir::new(&staged) {
        let entry = entry?;
        if entry.file_type().is_file() && is_script_file(entry.path()) {
            let place = entry.path().strip_prefix(&staged)?.to_path_buf();
            files.push((entry.into_path(), place));
        }
    }
    let scripts = files.into_iter().filter_map(|(file, place)| {
        let naming = super::cached_script_naming(staged.join(&place).parent()?);
        let (class_name, leaf_name, run_context) =
            infer_source_script(place.file_name()?.to_str()?, &naming)?;
        let told = || {
            let names = place.parent()?.iter().map(OsStr::to_str);
            let mut target = vec![service.to_string(), name.to_string()];
            target.extend(
                names
                    .chain(leaf_name.as_deref().map(Some))
                    .flatten()
                    .map(str::to_string),
            );
            let index = find_document_target_optional(&document, &target).ok()??;
            let context = document.instances[index].properties.get("RunContext")?;
            Some(run_context_name(context)?.to_string())
        };
        // A metadata file tells what the name of a script leaves open.
        let run_context = match class_name {
            "Script" => told().or(run_context.map(str::to_string)),
            _ => None,
        };
        Some(FolderScript {
            place,
            file,
            class_name,
            leaf_name,
            run_context,
        })
    });
    Ok(FolderInstances {
        instances: extract_projection_subtree(&document, root)?,
        scripts: scripts.collect(),
        _copy: copy,
    })
}

/// Which services of the project have their instances in their own folder and
/// store alone; none where all do. The reads of a command look into the files
/// for it together (`ListedOnce`).
pub(crate) fn own_files(loaded: &LoadedProject) -> Result<Rc<Option<OwnFiles>>> {
    #[derive(PartialEq)]
    struct AskedOwn(PathBuf);
    held_once(
        AskedOwn(loaded.path.clone()),
        |_| true,
        || {
            let validating = crate::app::profile::span("project validate");
            validate_project(loaded)?;
            drop(validating);
            let _span = crate::app::profile::span("services without mapped files found");
            let own = match project_requires_temporary_stage(loaded)? {
                true => Some(OwnFiles::of(loaded)?),
                false => None,
            };
            Ok(Rc::new(own))
        },
    )
}

/// `stage_project` for what asks the stage where each service stands
/// (`service_folders`): those with their instances in their own folders and
/// stores are read there. Of `only` some services, the others may be missing.
pub(crate) fn stage_to_read(
    loaded: &LoadedProject,
    only: Option<&BTreeSet<String>>,
) -> Result<ProjectionStage> {
    stage_reading(loaded, only, false)
}

/// `stage_to_read` for a build or a sourcemap, which finds the scripts at
/// their sources (`lent`).
pub(crate) fn stage_to_build(loaded: &LoadedProject) -> Result<ProjectionStage> {
    let loaded = without_unnamed_sources(loaded)?;
    stage_reading(&loaded, None, true)
}

/// The project as Rojo builds it, without services in the usual source root
/// that its tree does not name. With a project file of its own, or once it has
/// written instances there, Renium has those services in the project too.
fn without_unnamed_sources(loaded: &LoadedProject) -> Result<Cow<'_, LoadedProject>> {
    use crate::project::storage::{service_directories, service_store};
    let folder = absolute_path(&loaded.root.join(&loaded.project.source_root));
    let is_named_alone = loaded.project.names_its_sources
        && folder.is_dir()
        && !loaded.root.join("instances").is_dir();
    if !is_named_alone {
        return Ok(Cow::Borrowed(loaded));
    }
    let services = service_directories(&folder)?;
    if services
        .iter()
        .any(|service| service_store(service).is_file())
    {
        return Ok(Cow::Borrowed(loaded));
    }
    let nodes = project_tree_nodes(&loaded.project.tree).into_iter();
    let named = nodes.filter_map(|(_, node)| Some(absolute_path(&loaded.root.join(node.path?))));
    let at_their_place = &loaded.project.at_their_place;
    let there = at_their_place.iter();
    let there = there.map(|target| target_fs_path(&folder, target));
    let named = named.chain(there).collect::<HashSet<_>>();
    let mut is_unnamed = services.iter().any(|service| !named.contains(service));
    for entry in reach(&folder, |at| fs::read_dir(at))? {
        let path = entry?.path();
        is_unnamed |= !named.contains(&path)
            && (is_metadata_sidecar(&path) || service_of_root_file(loaded, &path)?.is_some());
    }
    if !is_unnamed {
        return Ok(Cow::Borrowed(loaded));
    }
    let mut alone = loaded.clone();
    for target in at_their_place {
        let source = target_fs_path(&loaded.project.source_root, target);
        let Some((service, below)) = target.split_first() else {
            continue;
        };
        let Some(node) = alone.project.tree.get_mut(service) else {
            continue;
        };
        let Some((first, below)) = below.split_first() else {
            node.path = Some(source);
            continue;
        };
        let mut node = node.children.get_mut(first);
        for name in below {
            node = node.and_then(|node| node.get_mut(name));
        }
        if let Some(node) = node {
            node["$path"] = json!(source);
        }
    }
    alone.project.source_root = PathBuf::from(super::SOURCES_APART);
    Ok(Cow::Owned(alone))
}

fn stage_reading(
    loaded: &LoadedProject,
    only: Option<&BTreeSet<String>>,
    lends: bool,
) -> Result<ProjectionStage> {
    let _span = crate::app::profile::span("project stage");
    let own = own_files(loaded)?;
    let Some(own) = own.as_ref() else {
        return Ok(unstaged_project(loaded));
    };
    let mut services = staged_services(loaded)?;
    services.retain(|service| only.is_none_or(|only| only.contains(service)));
    let (held, composed) =
        (services.into_iter()).partition::<Vec<_>, _>(|service| own.hold(service));
    let composed = composed.iter().map(String::as_str).collect::<Vec<_>>();
    let mut stage = stage_some(loaded, Some(own), &composed, lends)?;
    if stage.is_temporary() {
        let folder = |service: String| (service.clone(), own.source_root.join(service));
        stage.own = held.into_iter().map(folder).collect();
    }
    Ok(stage)
}

/// `stage_project` for what reads this service alone.
pub fn stage_one_service(loaded: &LoadedProject, service: &str) -> Result<ProjectionStage> {
    let _span = crate::app::profile::span("project stage");
    stage_some(
        loaded,
        own_files(loaded)?.as_ref().as_ref(),
        &[service],
        false,
    )
}

/// `stage_project` for what reads these services alone, and writes nothing
/// into them: they stand as in the whole project, in the copy that is kept
/// for the next read, and nothing is composed that they do not name. Where
/// they have their instances in their own folders and stores, they are read
/// there. One that `lends` leaves the scripts at their sources.
pub(crate) fn stage_some(
    loaded: &LoadedProject,
    own: Option<&OwnFiles>,
    services: &[&str],
    lends: bool,
) -> Result<ProjectionStage> {
    let Some(own) = own.filter(|own| !services.iter().all(|service| own.hold(service))) else {
        return Ok(unstaged_project(loaded));
    };
    #[derive(PartialEq)]
    struct AskedInputs(PathBuf);
    let inputs = || projection_inputs(loaded).map(Arc::new);
    let inputs = held_once(AskedInputs(loaded.path.clone()), |_| true, inputs)?;
    let wanted = services
        .iter()
        .filter(|service| validate_filesystem_instance_name(service, "service").is_ok())
        .map(|service| service.to_string())
        .collect::<BTreeSet<_>>();
    // Another read may want the copy while this one composes, and may even be
    // what a thread of this one does meanwhile: it makes its own.
    let (entry, project) = (
        projection_cache_entry(&kept_under(loaded)),
        hash_of(loaded)?,
    );
    let kept = entry.try_lock().ok().and_then(|mut kept| kept.take());
    let kept = kept.filter(|kept| kept.is_of(&project));
    let kept = kept.or_else(|| left_copy::take(loaded, &kept_under(loaded), &project));
    let kept = kept.and_then(|kept| kept.for_one_that(lends, loaded));
    let (mut kept, _) = CachedProjection::now(loaded, project, kept, inputs, &[])?;
    kept.lends = lends;
    kept.compose(loaded, &wanted, |named| own.hold(named), &own.source_root)?;
    let stage = kept.stage(&entry, |service| wanted.contains(service));
    if let Ok(mut slot) = entry.try_lock() {
        slot.get_or_insert(kept);
    }
    Ok(stage)
}

/// The services the project fills, by a folder or a store of their own or by
/// what it maps into them.
fn staged_services(loaded: &LoadedProject) -> Result<BTreeSet<String>> {
    let source_root = absolute_path(&loaded.root.join(&loaded.project.source_root));
    let mut services = crate::project::storage::service_directories(&source_root)?
        .iter()
        .filter_map(|folder| folder.file_name()?.to_str().map(str::to_string))
        .collect::<BTreeSet<_>>();
    if source_root.is_dir() {
        for entry in reach(&source_root, |at| fs::read_dir(at))? {
            services.extend(service_of_root_file(loaded, &entry?.path())?);
        }
    }
    services.extend(loaded.project.tree.keys().cloned());
    for mount in &loaded.project.mounts {
        services.extend(target_segments(&mount.target)?.into_iter().next());
    }
    for adapter in &loaded.project.adapters {
        if adapter.direction != AdapterDirection::FromProject {
            services.extend(target_segments(&adapter.target)?.into_iter().next());
        }
    }
    Ok(services)
}

/// The service a file beside the service folders describes or makes.
fn service_of_root_file(loaded: &LoadedProject, path: &Path) -> Result<Option<String>> {
    let Some(name) = path.file_name().filter(|_| path.is_file()).map(Path::new) else {
        return Ok(None);
    };
    if path_is_ignored(loaded, path)? {
        return Ok(None);
    }
    if is_metadata_sidecar(path) {
        return Ok(metadata_sidecar_target(loaded, name)?.into_iter().next());
    }
    match matching_sync_rule(loaded, name, path)? {
        // Any other name is no place for an instance, as of a wally.toml.
        Some(rule) if makes_an_instance(rule) => {
            let name = sync_rule_instance_name(rule, name, path)?;
            Ok(Some(name).filter(|name| crate::rbx::model::is_service_class(name)))
        }
        _ => Ok(None),
    }
}

/// The services that hold what the project makes of the file or folder at
/// `source`.
pub(crate) fn services_of_source(loaded: &LoadedProject, source: &Path) -> Result<Vec<String>> {
    let mut services = BTreeSet::new();
    for relative in project_source_to_staged_relatives(loaded, source)? {
        let of_file = match relative.components().count() {
            1 => service_of_root_file(loaded, source)?,
            _ => None,
        };
        let folder = || path_segments(&relative).into_iter().next();
        services.extend(of_file.or_else(folder));
    }
    Ok(services.into_iter().collect())
}

/// The services that hold what the project makes of the files and folders at
/// `sources`; none where one may belong to any.
pub(crate) fn services_of_sources(
    loaded: &LoadedProject,
    sources: &[PathBuf],
) -> Result<Option<BTreeSet<String>>> {
    let roots = super::project_source_roots(loaded)?;
    let mut places = StagedPlaces::of(loaded)?;
    let mut services = BTreeSet::new();
    for source in sources {
        let is_folder = source.is_dir();
        let inner = roots.iter().filter(|root| {
            is_folder && root.starts_with(source) && absolute_path(root) != absolute_path(source)
        });
        for source in std::iter::once(source).chain(inner) {
            let relatives = places.of_source(source)?;
            if relatives.is_empty() {
                return Ok(None);
            }
            for relative in relatives {
                let mut segments = path_segments(&relative).into_iter();
                let service = match (segments.next(), segments.next()) {
                    (Some(_), None) if !is_folder => service_of_root_file(loaded, source)?,
                    (service, _) => service,
                };
                let Some(service) = service else {
                    return Ok(None);
                };
                services.insert(service);
            }
        }
    }
    Ok(Some(services))
}

pub(super) fn stage_services(
    loaded: &LoadedProject,
    stage: &Path,
    services: BTreeSet<String>,
    lends: bool,
) -> Result<BTreeMap<String, Arc<StageRecord>>> {
    let services = services.into_iter();
    let services = services.map(|service| (service, HashSet::new())).collect();
    stage_services_over(loaded, stage, services, (lends, false))
}

/// `stage_services` where some of their scripts stand in the stage already.
fn stage_services_over(
    loaded: &LoadedProject,
    stage: &Path,
    services: Vec<(String, HashSet<PathBuf>)>,
    (lends, sends): (bool, bool),
) -> Result<BTreeMap<String, Arc<StageRecord>>> {
    cache_script_naming(stage, loaded);
    let root = SourceRoot::of(loaded)?;
    let staged = |(service, standing): (String, HashSet<PathBuf>)| {
        let record = stage_service(loaded, stage, &root, (&service, standing, lends, sends))
            .with_context(|| format!("Failed to stage {service}"))?;
        Ok((service, Arc::new(record)))
    };
    (services.into_par_iter().with_max_len(1))
        .map(|service| staged_apart(|| staged(service)))
        .collect()
}

/// Stages one service. Each store of the project is read once, and the staged
/// store is changed in memory; a service the project maps nothing into keeps
/// the bytes of its store.
fn stage_service(
    loaded: &LoadedProject,
    stage: &Path,
    root: &SourceRoot,
    (service, standing, lends, sends): (&str, HashSet<PathBuf>, bool, bool),
) -> Result<StageRecord> {
    let _span = crate::app::profile::span("service composed");
    let ((), mut record) = recording_stage(|| {
        note_stage(|record| {
            (record.standing, record.lends, record.sends) = (standing, lends, sends);
            record.apart = loaded.shares_with_rojo();
        });
        let target = std::slice::from_ref(&service.to_string()).to_vec();
        let of_service = |target: &ProjectTarget| -> Result<bool> {
            Ok(target_segments(target)?.first().map(String::as_str) == Some(service))
        };
        lent::name_scripts_of_rows(&stage.join(service), BTreeMap::new());
        let folder = root.folder.join(service);
        let store = crate::project::storage::service_store(&folder);
        if store.is_file() && crate::project::storage::source_directory(&store) == folder {
            merge_settings_document_at_target(stage, &target, &store, None)?;
        }
        root.stage(loaded, stage, service)?;
        if is_told_by_the_copy(loaded, &folder, None)? {
            note_stage(|record| record.composed = true);
        }
        for mount in &loaded.project.mounts {
            if of_service(&mount.target)? {
                note_stage(|record| record.composed = true);
                stage_mount(loaded, stage, mount)?;
            }
        }
        if let Some(node) = loaded.project.tree.get(service) {
            if node_declares_more_than_a_path(node) {
                note_stage(|record| record.composed = true);
            }
            stage_tree_node(loaded, stage, &target, node)?;
        }
        for adapter in &loaded.project.adapters {
            if adapter.direction != AdapterDirection::FromProject && of_service(&adapter.target)? {
                note_stage(|record| record.composed = true);
                stage_adapter(loaded, stage, adapter)?;
            }
        }
        let composed = note_stage(|record| record.composed || !record.documents.is_empty());
        if composed == Some(true) && stage.join(service).is_dir() {
            let folder = stage.join(service);
            let made = refresh_stage_service_settings(&folder)?;
            note_stage(|record| -> Option<()> {
                let document = record.documents.get(&service_settings_path(&folder))?;
                record.scripts = scripts_of_other_names(document, service, &folder, made);
                Some(())
            });
        }
        Ok(())
    })?;
    record.standing = HashSet::new();
    for (settings, mut document) in std::mem::take(&mut record.documents) {
        record.composed = true;
        let ((), found) = recording_stage(|| canonicalize_projection_references(&mut document))?;
        record.outward.extend(found.outward);
        record.outward_by_id |= found.outward_by_id;
        document.write_file(&settings)?;
    }
    Ok(record)
}

/// Those of `scripts` that the names of their rows in `document` do not lead
/// to, by the ids of these, each with its place in the folder.
fn scripts_of_other_names(
    document: &SettingsBytecode,
    service: &str,
    folder: &Path,
    scripts: Vec<(usize, PathBuf)>,
) -> lent::ScriptsOfRows {
    let (rows, files): (Vec<_>, Vec<_>) = scripts.into_iter().unzip();
    let there = (files.iter())
        .map(PathBuf::as_path)
        .collect::<ahash::AHashSet<_>>();
    let is_file = |path: &Path| there.contains(path);
    let by_name =
        crate::editor::paths::source_paths_among(document, service, folder, &rows, &is_file, false);
    let has_another_context = |row: usize, file: &Path| {
        let held = document.instances[row].properties.get("RunContext");
        held.and_then(run_context_name).is_some_and(|held| {
            let naming = super::cached_script_naming(file.parent().unwrap_or(folder));
            let name = file.file_name().and_then(OsStr::to_str);
            let told = name.and_then(|name| infer_source_script(name, &naming)?.2);
            told.is_some_and(|told| !told.eq_ignore_ascii_case(held))
        })
    };
    let others = (rows.iter().zip(&files).zip(by_name)).filter(|((row, file), named)| {
        named.as_ref() != Some(*file) || has_another_context(**row, file)
    });
    let others = others.filter_map(|((row, file), _)| {
        let below = file.strip_prefix(folder).ok()?.to_path_buf();
        Some((document.instances[*row].settings_id.clone(), below))
    });
    others.collect()
}

fn projection_cache_entry(key: &Path) -> super::ProjectionCacheEntry {
    let cache = PROJECTION_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    cache
        .lock_recover()
        .entry(key.to_path_buf())
        .or_default()
        .clone()
}

/// What a project's kept copy goes by.
pub(super) fn kept_under(loaded: &LoadedProject) -> PathBuf {
    fs::canonicalize(&loaded.path).unwrap_or_else(|_| absolute_path(&loaded.path))
}

fn hash_of(loaded: &LoadedProject) -> Result<String> {
    Ok(sha256_hex(&serde_json::to_vec(&loaded.project)?))
}

/// `stage_project` in a copy that is kept for the next call. It follows the
/// files on disk: the caller names what it is about to use, and what a pull
/// or an editor rewrote since is refreshed with that.
pub fn stage_project_cached(
    loaded: &LoadedProject,
    changed_sources: &[PathBuf],
) -> Result<ProjectionStage> {
    stage_kept(
        loaded,
        &kept_under(loaded),
        (changed_sources, || Ok(None)),
        |_, _| Ok(()),
    )
}

/// `stage_project` for a push of what the project at `authored` holds, which
/// lies in a folder of its own for each. The copy is kept for the next one,
/// which composes the services anew whose files say something else. Of
/// `only` some services, the others may be missing. The look at the files has
/// told by then what projects are among them.
pub(crate) fn stage_pushed(
    loaded: &LoadedProject,
    authored: &Path,
    only: impl FnOnce() -> Result<Option<BTreeSet<String>>>,
) -> Result<ProjectionStage> {
    let _span = crate::app::profile::span("project stage");
    let key = pushed_under(loaded, authored);
    stage_kept(loaded, &key, (&[], only), |inputs, last| {
        digest_inputs(loaded, inputs, last)
    })
}

/// What the kept copy of a push goes by: pushes of one service and of another
/// do not take each other's.
fn pushed_under(loaded: &LoadedProject, authored: &Path) -> PathBuf {
    let key = fs::canonicalize(authored).unwrap_or_else(|_| absolute_path(authored));
    let services = super::parts::noted_services(&loaded.root).unwrap_or_else(|| {
        let services = loaded.project.tree.keys().map(String::as_str);
        services.collect::<Vec<_>>().join("+")
    });
    key.join(services)
}

/// Has the stamps of files tell what these hold, from `last` where the files
/// have their times from before.
fn digest_inputs(
    loaded: &LoadedProject,
    inputs: &mut ProjectionInputs,
    last: Option<&ProjectionInputs>,
) -> Result<()> {
    let _span = crate::app::profile::span("source files digested");
    let ProjectionInputs {
        taken,
        roots,
        stamps,
        digested,
    } = inputs;
    // The source root is there when a push sends something of it.
    let source_root = loaded.root.join(&loaded.project.source_root);
    stamps.retain(|(root, below), _| !below.as_os_str().is_empty() || roots[root] != source_root);
    let files = stamps.iter();
    let files = files.filter(|(_, stamp)| matches!(stamp, ProjectionInputStamp::File(..)));
    *digested = files.map(|(at, stamp)| (at.clone(), *stamp)).collect();
    // The copy has the times of the files it is of.
    let settled = |stamp: &ProjectionInputStamp| match stamp {
        ProjectionInputStamp::File(_, Some(written)) => *written + left_copy::SETTLED < *taken,
        _ => false,
    };
    let known = |at: &(String, PathBuf), stamp: &ProjectionInputStamp| {
        let last = last.filter(|last| last.digested.get(at) == Some(stamp))?;
        let digest = last.stamps.get(at)?;
        settled(stamp).then_some(*digest)
    };
    let stamps = stamps.iter_mut().collect::<Vec<_>>().into_par_iter();
    let unread = stamps.with_min_len(4096).filter_map(|(at, stamp)| {
        if let Some(digest) = known(at, stamp) {
            *stamp = digest;
            return None;
        }
        matches!(stamp, ProjectionInputStamp::File(..)).then_some((at, stamp))
    });
    let unread = unread.collect::<Vec<_>>().into_par_iter();
    unread.try_for_each(|((root, below), stamp)| {
        let file = match below.as_os_str().is_empty() {
            true => roots[root].clone(),
            false => roots[root].join(below),
        };
        *stamp =
            ProjectionInputStamp::Holds(Sha256::digest(reach(file, |at| fs::read(at))?).into());
        Ok(())
    })
}

/// The stores of `services` from the copy that the last push of the project at
/// `authored` left, where that has what `loaded` would with the files that
/// `before` names as they were, or without those it has nothing of. None where
/// anything else differs.
pub(super) fn left_by_last_push(
    loaded: &LoadedProject,
    authored: &Path,
    services: &[String],
    before: &BTreeMap<&Path, Option<&[u8]>>,
) -> Result<Option<HashMap<String, SettingsBytecode>>> {
    let _span = crate::app::profile::span("services of the last push");
    let (mut was, mut files) = (loaded.clone(), Vec::new());
    for (path, bytes) in before {
        if let Some((file, service)) = super::project_part(path) {
            if loaded.root.join(file) != loaded.tree_file() {
                return Ok(None);
            }
            super::parts::tree_with_part(&mut was.project.tree, service, *bytes)?;
        } else {
            files.push((loaded.root.join(path), *bytes));
        }
    }
    let entry = projection_cache_entry(&pushed_under(&was, authored));
    let project = hash_of(&was)?;
    let cache = entry.lock_recover();
    let Some(kept) = cache.as_ref().filter(|kept| kept.is_of(&project)) else {
        return Ok(None);
    };
    if !services.iter().all(|name| kept.services.contains_key(name)) {
        return Ok(None);
    }
    let mut inputs = projection_inputs(loaded)?;
    digest_inputs(loaded, &mut inputs, Some(&kept.inputs))?;
    let (last, now) = (&kept.inputs.stamps, &inputs.stamps);
    let mut others = (now
        .iter()
        .filter(|(at, stamp)| last.get(*at) != Some(*stamp)))
    .map(|(at, _)| at)
    .chain(last.keys().filter(|at| !now.contains_key(*at)))
    .collect::<HashSet<_>>();
    let own = loaded.own_files();
    // A folder comes with its first file and goes with its last one.
    let around = |at: &(String, PathBuf)| {
        let is_folder = [last, now].iter().any(|stamps| {
            (stamps.get(at)).is_some_and(|stamp| matches!(stamp, ProjectionInputStamp::Directory))
        });
        let folder = inputs.roots.get(&at.0).map(|root| root.join(&at.1));
        is_folder
            && folder.is_some_and(|folder| files.iter().any(|(path, _)| path.starts_with(&folder)))
    };
    others.retain(|at| !around(at));
    for (path, bytes) in files {
        let place = (inputs.roots.iter())
            .find_map(|(root, at)| Some((root.clone(), path.strip_prefix(at).ok()?.to_path_buf())));
        let Some(place) = place.filter(|_| !own.contains(&path)) else {
            return Ok(None);
        };
        let holds = bytes.map(|bytes| ProjectionInputStamp::Holds(Sha256::digest(bytes).into()));
        if last.get(&place) != holds.as_ref() {
            return Ok(None);
        }
        others.remove(&place);
    }
    if !others.is_empty() {
        return Ok(None);
    }
    let mut documents = HashMap::new();
    for service in services {
        let store = service_settings_path(&kept.copy.0.join(service));
        if store.is_file() {
            documents.insert(service.clone(), SettingsBytecode::read_file(&store)?);
        }
    }
    Ok(Some(documents))
}

/// The project in the copy that is kept under `key`.
fn stage_kept(
    loaded: &LoadedProject,
    key: &Path,
    (changed_sources, only): (
        &[PathBuf],
        impl FnOnce() -> Result<Option<BTreeSet<String>>>,
    ),
    look_into: impl FnOnce(&mut ProjectionInputs, Option<&ProjectionInputs>) -> Result<()>,
) -> Result<ProjectionStage> {
    let (entry, project) = (projection_cache_entry(key), hash_of(loaded)?);
    let mut cache = entry.lock_recover();
    let kept = cache.take().filter(|kept| kept.is_of(&project));
    // One that needed the copy may need none since a data file went.
    if !project_requires_temporary_stage(loaded)? {
        drop(cache);
        validate_project(loaded)?;
        return Ok(unstaged_project(loaded));
    }
    let kept = kept.or_else(|| left_copy::take(loaded, key, &project));
    let kept = kept.and_then(|kept| kept.for_one_that(false, loaded));
    let mut inputs = projection_inputs(loaded)?;
    look_into(&mut inputs, kept.as_ref().map(|kept| &*kept.inputs))?;
    let (mut kept, other_files) =
        CachedProjection::now(loaded, project, kept, Arc::new(inputs), changed_sources)?;
    if other_files {
        validate_project(loaded)?;
    }
    let present = staged_services(loaded)?;
    kept.services.retain(|service, _| present.contains(service));
    let copy = kept.copy.0.clone();
    let wanted = only()?.map_or_else(|| present.clone(), |only| &only & &present);
    kept.compose(loaded, &wanted, |named| !present.contains(named), &copy)?;
    let stage = kept.stage(&entry, |_| true);
    *cache = Some(kept);
    Ok(stage)
}

/// Writes staged stores as a command changed them, and has the next staging
/// make their services again from the project's files.
pub(crate) fn rewrite_staged_stores(
    stage: &ProjectionStage,
    stores: BTreeMap<String, Vec<u8>>,
) -> Result<()> {
    let mut kept = stage.kept.as_ref().map(|entry| entry.lock_recover());
    for (service, bytes) in stores {
        let kept = kept.as_mut().and_then(|kept| kept.as_mut());
        if let Some(kept) = kept.filter(|kept| kept.copy.0 == stage.root) {
            if let Some(record) = kept.services.remove(&service) {
                kept.rewritten.insert(service.clone(), record.made.clone());
            }
            kept.left_files = None;
        }
        let store = service_settings_path(&stage.root.join(&service));
        reach(&store, |store| fs::write(store, &bytes))?;
        note_own(&store, &bytes);
    }
    Ok(())
}

fn fresh_kept_stage() -> Result<PathBuf> {
    static SWEPT: Once = Once::new();
    let parent = env::temp_dir();
    SWEPT.call_once(|| sweep_abandoned(parent.clone()));
    Ok(canonical_path(&fresh_projection_stage(
        &parent,
        KEPT_STAGE_PREFIX,
    )?)?)
}

impl CachedProjection {
    fn is_of(&self, project_hash: &str) -> bool {
        self.project_hash == project_hash && self.copy.0.is_dir()
    }

    /// The copy for a command that `lends`, or one that works on the files in
    /// it. None where a script is gone.
    fn for_one_that(mut self, lends: bool, loaded: &LoadedProject) -> Option<Self> {
        if (!lends || self.root != loaded.root) && lent::write_out(&self.copy.0).ok()? {
            self.left_files = None;
        }
        if lends {
            (self.services).retain(|_, record| !record.leaves_folders);
        }
        self.lends = lends;
        Some(self)
    }

    /// What `kept` holds that still is as the files are, which `inputs` tells
    /// and `changed_sources`; and whether files or folders came or went since,
    /// or nothing was kept.
    fn now(
        loaded: &LoadedProject,
        project_hash: String,
        kept: Option<Self>,
        inputs: Arc<ProjectionInputs>,
        changed_sources: &[PathBuf],
    ) -> Result<(Self, bool)> {
        let fresh = |inputs| {
            let kept = Self {
                copy: Arc::new(StageRoot::of(loaded, fresh_kept_stage()?)),
                root: loaded.root.clone(),
                project_hash,
                inputs,
                services: BTreeMap::new(),
                standing: BTreeMap::new(),
                rewritten: BTreeMap::new(),
                left_files: None,
                lends: false,
            };
            Ok((kept, true))
        };
        let Some(mut kept) = kept else {
            return fresh(inputs);
        };
        kept.move_to(loaded);
        let inputs = kept.with_elsewhere(loaded, inputs);
        let (changed, other_files) = match Arc::ptr_eq(&kept.inputs, &inputs) {
            true => (Vec::new(), false),
            false => stale_projection_inputs(loaded, &kept.inputs, &inputs),
        };
        let Some(mut touched) = kept.touched(loaded, &inputs, changed, changed_sources)? else {
            return fresh(inputs);
        };
        let changed = (!touched.projects).then_some(&touched.changed[..]);
        kept.renew(loaded, touched.stale, &touched.moved, changed)?;
        touched
            .grown
            .retain(|service| kept.services.contains_key(service));
        let mut stale = BTreeSet::new();
        for service in touched.grown {
            let folder = kept.copy.0.join(&service);
            if lacks_rows(&folder, &service, loaded.shares_with_rojo())? {
                stale.insert(service);
            }
        }
        kept.renew(loaded, stale, &[], Some(&[]))?;
        kept.inputs = inputs;
        Ok((kept, other_files))
    }

    /// `inputs` with what the projects in mapped folders take in from other
    /// places, which only composing them tells.
    fn with_elsewhere(
        &self,
        loaded: &LoadedProject,
        inputs: Arc<ProjectionInputs>,
    ) -> Arc<ProjectionInputs> {
        let elsewhere = self.services.values().flat_map(|record| &record.elsewhere);
        let is_new = |source: &&PathBuf| !inputs.roots.values().any(|it| source.starts_with(it));
        let mut elsewhere = elsewhere.filter(is_new).cloned().collect::<Vec<_>>();
        if elsewhere.is_empty() {
            return inputs;
        }
        elsewhere.sort_unstable();
        elsewhere.dedup_by(|source, above| source.starts_with(above));
        let mut inputs = Arc::unwrap_or_clone(inputs);
        for source in elsewhere {
            inputs.look_at(loaded, &source, false);
        }
        Arc::new(inputs)
    }

    /// Has the copy be one of `loaded`, the same project in a folder that may
    /// be another one. A service that a command still reads stays behind.
    fn move_to(&mut self, loaded: &LoadedProject) {
        if self.root == loaded.root {
            return;
        }
        let from = std::mem::replace(&mut self.root, loaded.root.clone());
        self.services.retain(|_, record| {
            Arc::get_mut(record)
                .map(|record| record.move_files(&from, &loaded.root))
                .is_some()
        });
        self.copy.is_now_of(loaded);
    }

    /// What the files changed since do to the copy. None where one may belong
    /// to any service.
    fn touched(
        &self,
        loaded: &LoadedProject,
        inputs: &ProjectionInputs,
        mut changed: Vec<PathBuf>,
        changed_sources: &[PathBuf],
    ) -> Result<Option<Touched>> {
        let _span = crate::app::profile::span("changed sources placed");
        let own = loaded.own_files().into_iter();
        let own = own
            .map(|file| projection_path_key(&file))
            .collect::<Vec<_>>();
        changed.extend_from_slice(changed_sources);
        changed.retain(|source| !own.contains(&projection_path_key(source)));
        changed.sort();
        changed.dedup();
        let mut touched = Touched::default();
        let is_text = |path: &Path| path_extension_is(path, &["lua", "luau"]);
        let mut spellings = HashMap::<String, usize>::new();
        let in_any_case = |path: &Path| path.to_string_lossy().to_lowercase();
        for source in &changed {
            *spellings.entry(in_any_case(source)).or_default() += 1;
        }
        let mut places = StagedPlaces::of(loaded)?;
        let mut elsewhere = self.services.values().flat_map(|record| &record.elsewhere);
        if !elsewhere.any(|taken| changed.iter().any(|source| source.starts_with(taken))) {
            places.elsewhere = Some(Arc::default());
        }
        for source in changed {
            let has_twin = spellings[&in_any_case(&source)] > 1;
            let stands = |root: &Path, at: &Path| {
                let is_old = is_spelled_otherwise(root, at) || lent::is_named_otherwise(at);
                match has_twin && is_old {
                    true => Stands::Nowhere,
                    false => Stands::at(at),
                }
            };
            let relatives = places.of_source(&source)?;
            if relatives.is_empty() {
                return Ok(None);
            }
            let root = (inputs.roots.iter())
                .filter(|(_, root)| source.starts_with(root))
                .max_by_key(|(_, root)| root.components().count());
            let is = stands(root.map_or(&source, |(_, root)| root), &source);
            // Where it was not, the copy has the script of another file.
            let was_there = root.is_none_or(|(key, root)| {
                let below = source.strip_prefix(root).unwrap_or(&source);
                let at = (key.clone(), below.to_path_buf());
                self.inputs.stamps.contains_key(&at)
            });
            let below_a_root = !inputs.roots.values().any(|root| *root == source);
            let goes_by_its_name = below_a_root && loaded.project.sync_rules.is_empty();
            for relative in relatives {
                let staged = stands(&self.copy.0, &self.copy.0.join(&relative));
                let depth = relative.components().count();
                let service = match relative.components().next() {
                    Some(Component::Normal(service)) => service.to_str().unwrap_or_default(),
                    _ => return Ok(None),
                };
                let text = is_text(&source) && is_text(&relative);
                let is_store = path_extension_is(&source, &["renium"]);
                touched.projects |= is_nested_project_path(&source);
                // A project inside may have rules of its own.
                let known = (self.services.get(service))
                    .filter(|record| {
                        !record
                            .transforms
                            .iter()
                            .any(ProjectionTransform::is_project)
                    })
                    .filter(|_| goes_by_its_name);
                let follows = match (is, staged) {
                    (Stands::File, Stands::File) => text && was_there,
                    (Stands::File, Stands::Nowhere) => text && depth > 1 && known.is_some(),
                    (Stands::Folder, Stands::Nowhere) => known.is_some(),
                    // Its row goes with it where no store holds that.
                    (Stands::Nowhere, Stands::File | Stands::Folder) => {
                        (text || staged == Stands::Folder)
                            && known.is_some_and(|record| record.adopted.is_empty())
                    }
                    _ => false,
                };
                if follows {
                    if staged == Stands::Nowhere {
                        touched.grown.insert(service.to_string());
                    }
                    let source = (is != Stands::Nowhere).then(|| source.clone());
                    touched.moved.push((source, relative));
                } else if depth > 1 || is != Stands::File && staged != Stands::File {
                    touched.stale.insert(service.to_string());
                    if !is_store {
                        touched.changed.push(relative);
                    }
                } else {
                    return Ok(None);
                }
            }
        }
        Ok(Some(touched))
    }

    /// Takes the `stale` services out of the copy with those that refer into
    /// them, and has the scripts and folders that `moved` stand there as they
    /// do at their sources. Of the stale ones all scripts stay but those
    /// `changed`, unless that is not told.
    fn renew(
        &mut self,
        loaded: &LoadedProject,
        mut stale: BTreeSet<String>,
        moved: &[(Option<PathBuf>, PathBuf)],
        changed: Option<&[PathBuf]>,
    ) -> Result<()> {
        let refers =
            |record: &StageRecord| record.outward_by_id || !record.outward.is_disjoint(&stale);
        let refers = (self.services.iter())
            .filter(|(_, record)| refers(record))
            .map(|(service, _)| service.clone())
            .collect::<Vec<_>>();
        stale.extend(refers);
        let holds = |service: &String| {
            self.services.contains_key(service)
                || self.standing.contains_key(service)
                || self.rewritten.contains_key(service)
        };
        if moved.is_empty() && !stale.iter().any(holds) {
            return Ok(());
        }
        self.left_files = None;
        self.leave_to_readers(loaded, &stale)?;
        let _span = crate::app::profile::span("changed sources copied");
        for (source, relative) in moved {
            let staged = self.copy.0.join(relative);
            lent::take_back(&staged);
            lent::take_back_below(&staged);
            let stays = source.as_ref().is_some_and(|source| source.is_file())
                && !self.lends
                && !is_spelled_otherwise(&self.copy.0, &staged);
            match staged.is_dir() {
                true => reach(&staged, |staged| fs::remove_dir_all(staged))?,
                // A script is written over where it stands.
                false if stays => {}
                false => {
                    reach(&staged, |staged| unless_gone(fs::remove_file(staged)))?;
                }
            }
        }
        for (source, relative) in moved {
            let staged = self.copy.0.join(relative);
            match source {
                Some(folder) if folder.is_dir() => {
                    reach(&staged, |staged| fs::create_dir_all(staged))?;
                }
                Some(file) if file.is_file() => {
                    make_folder(staged.parent().unwrap_or(&self.copy.0))?;
                    match self.lends && is_script_file(&staged) {
                        true => lent::lend([(file.clone(), staged)]),
                        false => copy_source_file(file, &staged)?,
                    }
                }
                _ => {}
            }
        }
        for service in stale {
            let held = self.services.remove(&service);
            let held = held.map(|record| record.made.clone());
            let earlier = (self.standing.remove(&service)).map(|_| BTreeSet::new());
            let made = held.or(self.rewritten.remove(&service)).or(earlier);
            let staged = self.copy.0.join(&service);
            if staged.exists() {
                remove_cached_script_naming(&staged);
                if let Some((changed, made)) = changed.zip(made) {
                    let places = changed.iter().chain(&made);
                    let standing = scripts_left(&self.copy.0, &staged, places)?;
                    self.standing.insert(service, standing);
                } else {
                    lent::take_back_below(&staged);
                    clear_directory(&staged, self.copy.0.parent().unwrap_or(&self.copy.0))?;
                }
            }
        }
        Ok(())
    }

    /// Composes those of `wanted` that the copy lacks, and the services that
    /// these name by a path, but for those `apart`, whose stores stand in
    /// `rest`.
    fn compose(
        &mut self,
        loaded: &LoadedProject,
        wanted: &BTreeSet<String>,
        apart: impl Fn(&str) -> bool,
        rest: &Path,
    ) -> Result<()> {
        let mut composed = BTreeMap::new();
        let mut next = wanted.clone();
        loop {
            let has = |service: &String| {
                self.services.contains_key(service) || composed.contains_key(service)
            };
            next.retain(|service| !has(service));
            if next.is_empty() {
                break;
            }
            self.left_files = None;
            let mut services = Vec::with_capacity(next.len());
            for service in next {
                let mut standing = self.standing.remove(&service);
                if let Some(made) = self.rewritten.remove(&service) {
                    let staged = self.copy.0.join(&service);
                    standing = Some(scripts_left(&self.copy.0, &staged, made.iter())?);
                }
                if standing.is_none() {
                    // What a failed command began is not there for the next one.
                    let begun = self.copy.0.join(&service);
                    lent::take_back_below(&begun);
                    reach(&begun, |begun| unless_gone(fs::remove_dir_all(begun)))?;
                }
                services.push((service, standing.unwrap_or_default()));
            }
            let staged =
                stage_services_over(loaded, &self.copy.0, services, (self.lends, self.lends))?;
            next = (staged.values().flat_map(|record| &record.outward))
                .filter(|named| !apart(named))
                .filter(|named| validate_filesystem_instance_name(named, "service").is_ok())
                .cloned()
                .collect::<BTreeSet<_>>();
            if staged.values().any(|record| record.outward_by_id) {
                let services = staged_services(loaded)?;
                next.extend(services.into_iter().filter(|service| !apart(service)));
            }
            composed.extend(staged);
        }
        if !composed.is_empty() {
            let whole = !has_some_services(&loaded.root);
            complete_outward_references(&composed, (&self.copy.0, rest), whole)?;
            self.services.extend(composed);
            self.inputs = self.with_elsewhere(loaded, Arc::clone(&self.inputs));
        }
        Ok(())
    }

    fn stage(
        &self,
        entry: &super::ProjectionCacheEntry,
        wanted: impl Fn(&str) -> bool,
    ) -> ProjectionStage {
        let services = (self.services.iter())
            .filter(|(service, _)| wanted(service))
            .map(|(service, record)| (service.clone(), Arc::clone(record)));
        let services = services.collect();
        super::name_scripts_of_rows(&self.copy, &services);
        ProjectionStage {
            root: self.copy.0.clone(),
            copy: Some(Arc::clone(&self.copy)),
            services,
            own: HashMap::new(),
            dated: BTreeMap::new(),
            kept: Some(Arc::clone(entry)),
        }
    }

    /// Goes on in a folder of its own where a command still reads this one,
    /// with all services but those that are staged again anyway.
    fn leave_to_readers(&mut self, loaded: &LoadedProject, stale: &BTreeSet<String>) -> Result<()> {
        if Arc::strong_count(&self.copy) == 1 {
            return Ok(());
        }
        let copy = StageRoot::of(loaded, fresh_kept_stage()?);
        for service in self.services.keys().filter(|name| !stale.contains(*name)) {
            let staged = self.copy.0.join(service);
            if staged.is_dir() {
                copy_directory_tree(&staged, &copy.0.join(service))?;
                let lent = lent::below(&staged).into_iter();
                let there = copy.0.join(service);
                lent::lend(lent.map(|(source, script)| (source, there.join(script))));
            }
        }
        take_script_namings(&copy.0, script_namings_below(&self.copy.0));
        self.copy = Arc::new(copy);
        self.standing.clear();
        self.rewritten.clear();
        Ok(())
    }
}

/// What changed files do to a staged copy.
#[derive(Default)]
struct Touched {
    /// The services to compose anew.
    stale: BTreeSet<String>,
    /// The scripts and folders to have there as they are now, each with its
    /// place in the copy. Those without a source are gone.
    moved: Vec<(Option<PathBuf>, PathBuf)>,
    /// The services that get one of these which the copy lacks.
    grown: BTreeSet<String>,
    /// The other scripts and folders that changed, by their places there.
    changed: Vec<PathBuf>,
    /// Whether a project inside changed, which places scripts.
    projects: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Stands {
    File,
    Folder,
    Nowhere,
}

impl Stands {
    fn at(path: &Path) -> Self {
        match fs::metadata(path) {
            Ok(found) if found.is_dir() => Self::Folder,
            Ok(_) => Self::File,
            Err(_) if lent::stands(path) => Self::File,
            Err(_) => Self::Nowhere,
        }
    }
}

/// Takes everything but its folders and scripts out of the folder `staged` of
/// `copy`, and what stands at the places `changed` in the copy. Returns the
/// scripts left.
fn scripts_left<'a>(
    copy: &Path,
    staged: &Path,
    changed: impl Iterator<Item = &'a PathBuf>,
) -> Result<HashSet<PathBuf>> {
    let changed = (changed.map(|below| copy.join(below))).collect::<HashSet<_>>();
    for path in &changed {
        lent::take_back(path);
        lent::take_back_below(path);
    }
    let lent = lent::below(staged).into_iter();
    let mut left = lent
        .map(|(_, script)| staged.join(script))
        .collect::<HashSet<_>>();
    let mut entries = walkdir::WalkDir::new(staged).into_iter();
    while let Some(entry) = entries.next() {
        let entry = entry?;
        let is_folder = entry.file_type().is_dir();
        if is_folder && changed.contains(entry.path()) {
            entries.skip_current_dir();
            reach(entry.path(), |folder| fs::remove_dir_all(folder))?;
        } else if !is_folder {
            if path_extension_is(entry.path(), &["lua", "luau"]) && !changed.contains(entry.path())
            {
                left.insert(entry.into_path());
            } else {
                reach(entry.path(), crate::system::files::remove_file)?;
            }
        }
    }
    // A folder that stands at no source was made for the files in it.
    for path in &changed {
        let above = path.ancestors().skip(1);
        let mut above = above.take_while(|folder| folder.starts_with(staged));
        let _ = above.try_for_each(|folder| match lent::names_in(folder).is_empty() {
            true => fs::remove_dir(folder),
            false => Err(ErrorKind::DirectoryNotEmpty.into()),
        });
    }
    Ok(left)
}

/// Whether the folder of a staged service has a script or a folder that its
/// store has no row for.
fn lacks_rows(folder: &Path, service: &str, apart: bool) -> Result<bool> {
    let _span = crate::app::profile::span("staged rows looked up");
    let made = crate::rbx::model::source_rows(folder, service, None)?;
    let store = service_settings_path(folder);
    if !store.is_file() {
        return Ok(true);
    }
    let mut store = SettingsBytecode::read_structure_file(&store)?;
    let held = store.instances.len();
    merge_source_only_document(&mut store, &made, (apart, false));
    Ok(store.instances.len() > held)
}

/// The files and folders a staged copy reads. A source that is one file
/// counts as that file alone, not as the folder it sits in.
pub(super) fn projection_input_roots(
    loaded: &LoadedProject,
    roots: &mut BTreeSet<PathBuf>,
    store_roots: &mut BTreeSet<PathBuf>,
    visited: &mut BTreeSet<PathBuf>,
) -> Result<()> {
    if !visited.insert(absolute_path(&loaded.path)) {
        return Ok(());
    }
    roots.insert(loaded.root.join(&loaded.project.source_root));
    roots.insert(loaded.root.join("instances"));
    store_roots.insert(loaded.root.join("instances"));
    let tree_sources = project_tree_nodes(&loaded.project.tree)
        .into_iter()
        .filter_map(|(_, node)| node.path);
    let mount_sources = loaded
        .project
        .mounts
        .iter()
        .map(|mount| mount.source.clone());
    let adapter_sources = loaded
        .project
        .adapters
        .iter()
        .filter(|adapter| adapter.direction != AdapterDirection::FromProject)
        .map(|adapter| adapter.source.clone());
    for source in tree_sources.chain(mount_sources).chain(adapter_sources) {
        let path = loaded.root.join(source);
        if path.is_file() {
            if is_nested_project_path(&path) {
                projection_input_roots(&load_nested_project(&path)?, roots, store_roots, visited)?;
            }
            roots.extend(metadata_beside(loaded, &path));
        }
        roots.insert(path);
    }
    Ok(())
}

fn projection_inputs(loaded: &LoadedProject) -> Result<ProjectionInputs> {
    let _span = crate::app::profile::span("source files looked at");
    let mut roots = BTreeSet::new();
    let mut store_roots = BTreeSet::new();
    projection_input_roots(loaded, &mut roots, &mut store_roots, &mut BTreeSet::new())?;
    let mut inputs = ProjectionInputs {
        taken: SystemTime::now(),
        roots: HashMap::new(),
        stamps: HashMap::default(),
        digested: HashMap::default(),
    };
    for root in &roots {
        if roots
            .iter()
            .any(|other| other != root && root.starts_with(other))
        {
            continue;
        }
        // The store folder also holds lock and temporary files while a push
        // or a pull writes; only the stores are read.
        inputs.look_at(loaded, root, store_roots.contains(root));
    }
    Ok(inputs)
}

impl ProjectionInputs {
    fn look_at(&mut self, loaded: &LoadedProject, root: &Path, stores_only: bool) {
        // A root is named by its place in the project, which stays the same
        // when the root is deleted or the project folder is spelled another way.
        let root_key = root
            .strip_prefix(&loaded.root)
            .map_or_else(|_| projection_path_key(root), path_slash);
        self.roots.insert(root_key.clone(), root.to_path_buf());
        let (found, links) = stamps_and_links_below(root);
        let files = found.iter().map(|(path, _)| path);
        Listing::saw(vec![root.to_path_buf()], files, &links);
        for (path, stamp) in found {
            let is_folder = matches!(stamp, ProjectionInputStamp::Directory);
            if stores_only && !is_folder && !path_extension_is(&path, &["renium"]) {
                continue;
            }
            let relative = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
            self.stamps.insert((root_key.clone(), relative), stamp);
        }
    }
}

/// What stands at and below `root`, but for the private folders of git and
/// Renium. An entry that cannot be read is left to the staging pass to report.
pub(super) fn stamps_below(root: &Path) -> Vec<(PathBuf, ProjectionInputStamp)> {
    stamps_and_links_below(root).0
}

/// `stamps_below`, and the links among them.
fn stamps_and_links_below(root: &Path) -> (Vec<(PathBuf, ProjectionInputStamp)>, Vec<PathBuf>) {
    let stamp = |path: PathBuf, metadata: fs::Metadata| match metadata.is_dir() {
        true => (path, ProjectionInputStamp::Directory),
        false => {
            let file = ProjectionInputStamp::File(metadata.len(), metadata.modified().ok());
            (path, file)
        }
    };
    let root = fs::metadata(root).map(|metadata| stamp(root.to_path_buf(), metadata));
    let mut found = root.into_iter().collect::<Vec<_>>();
    let (mut level, mut links) = (0, Vec::new());
    while level < found.len() {
        let folders = (found[level..].iter())
            .filter(|(_, stamp)| matches!(stamp, ProjectionInputStamp::Directory));
        let folders = folders.map(|(folder, _)| folder).collect::<Vec<_>>();
        let folders = folders.par_iter().with_min_len(FOLDERS_PER_TASK);
        let below = folders.map(|folder| {
            let entries = fs::read_dir(folder).into_iter().flatten().flatten();
            let entries = entries.filter(|entry| {
                let name = entry.file_name();
                name != ".git" && name != ".renium"
            });
            let entries = entries.filter_map(|entry| Some((entry.path(), entry.metadata().ok()?)));
            entries.partition::<Vec<_>, _>(|(_, metadata)| metadata.is_symlink())
        });
        let below = below.collect::<Vec<_>>();
        level = found.len();
        for (linked, own) in below {
            links.extend(linked);
            found.extend(
                own.into_iter()
                    .map(|(path, metadata)| stamp(path, metadata)),
            );
        }
    }
    for (link, own) in &links {
        if is_folder(link) {
            let behind = Listing::anew(link);
            let places = [behind.under(link), behind.folders_under(link)].concat();
            let stamps = places.into_par_iter();
            let stamps = stamps.filter_map(|at| Some(stamp(at.clone(), fs::metadata(at).ok()?)));
            found.par_extend(stamps);
        } else {
            let file = fs::metadata(link).ok().filter(fs::Metadata::is_file);
            let metadata = file.unwrap_or_else(|| own.clone());
            found.push(stamp(link.clone(), metadata));
        }
    }
    (found, links.into_iter().map(|(link, _)| link).collect())
}

/// Files with their lengths and times, and folders without.
pub(crate) type PlainStamps = Vec<(PathBuf, Option<(u64, SystemTime)>)>;

/// The files at and below `root` with their lengths and times, and the folders
/// without, but for the private folders of git and Renium. None where a link
/// stands there, or something that cannot be read.
pub(crate) fn plain_stamps_below(root: &Path) -> Option<PlainStamps> {
    let stamp = |metadata: &fs::Metadata| -> Option<Option<(u64, SystemTime)>> {
        match (metadata.is_dir(), metadata.is_file()) {
            (true, _) => Some(None),
            (_, true) => Some(Some((metadata.len(), metadata.modified().ok()?))),
            _ => None,
        }
    };
    let mut found = match fs::symlink_metadata(root) {
        Ok(metadata) => vec![(root.to_path_buf(), stamp(&metadata)?)],
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(Vec::new()),
        Err(_) => return None,
    };
    let mut level = 0;
    while level < found.len() {
        let folders = found[level..].iter().filter(|(_, stamp)| stamp.is_none());
        let folders = folders.map(|(folder, _)| folder).collect::<Vec<_>>();
        let below = folders
            .par_iter()
            .with_min_len(FOLDERS_PER_TASK)
            .map(|folder| {
                let mut below = Vec::new();
                for entry in fs::read_dir(folder).ok()? {
                    let entry = entry.ok()?;
                    let name = entry.file_name();
                    if name != ".git" && name != ".renium" {
                        below.push((entry.path(), stamp(&entry.metadata().ok()?)?));
                    }
                }
                Some(below)
            });
        let below = below.collect::<Option<Vec<_>>>()?;
        level = found.len();
        found.extend(below.into_iter().flatten());
    }
    Some(found)
}

/// Inputs that are not on disk as the staged copy read them: rewritten,
/// added or removed since; and whether any was added, removed or replaced by
/// another kind.
fn stale_projection_inputs(
    loaded: &LoadedProject,
    staged: &ProjectionInputs,
    current: &ProjectionInputs,
) -> (Vec<PathBuf>, bool) {
    use ProjectionInputStamp::{File, Holds};
    let mut shape_changed = false;
    let mut stale = Vec::new();
    let removed = (staged.stamps.keys()).filter(|entry| !current.stamps.contains_key(*entry));
    let written = current.stamps.iter().filter_map(|(entry, stamp)| {
        let previous = staged.stamps.get(entry);
        (previous != Some(stamp)).then_some((
            entry,
            matches!(
                (previous, stamp),
                (Some(File(..)), File(..)) | (Some(Holds(_)), Holds(_))
            ),
        ))
    });
    for ((root, relative), rewritten) in written.chain(removed.map(|entry| (entry, false))) {
        let Some(root) = current.roots.get(root) else {
            continue;
        };
        let path = if relative.as_os_str().is_empty() {
            root.clone()
        } else {
            root.join(relative)
        };
        if !path_is_ignored(loaded, &path).unwrap_or(false) {
            shape_changed |= !rewritten;
            stale.push(path);
        }
    }
    (stale, shape_changed)
}

pub(super) fn copy_directory_tree(source: &Path, destination: &Path) -> Result<()> {
    make_folder(destination)?;
    for entry in walkdir::WalkDir::new(source).min_depth(1) {
        let entry = entry?;
        let relative = entry.path().strip_prefix(source)?;
        let target = destination.join(relative);
        if entry.file_type().is_dir() {
            make_folder(&target)?;
        } else if entry.file_type().is_file() {
            reach(entry.path(), |at| fs::copy(at, &target))?;
        }
    }
    Ok(())
}

/// Whether a node of the tree says more than which folder fills it.
fn node_declares_more_than_a_path(node: &ProjectNode) -> bool {
    node.id.is_some()
        || node.class_name.is_some()
        || !node.properties.is_empty()
        || !node.attributes.is_empty()
        || node.tags.is_some()
        || node.ignore_unknown_instances.is_some()
        || !node.children.is_empty()
}

fn stage_tree_node(
    loaded: &LoadedProject,
    stage: &Path,
    target: &[String],
    node: &ProjectNode,
) -> Result<()> {
    let target_path = target_fs_path(stage, target);
    let mut script = None;
    if let Some(source) = node.path.as_deref() {
        let source = loaded.root.join(source);
        if crate::project::storage::source_directory_exists(&source) {
            stage_source_directory(loaded, stage, &source, target, true)?;
        } else if source.is_file() {
            if is_nested_project_path(&source) {
                let nested = load_nested_project(&source)?;
                stage_nested_project_at_target(&nested, stage, target)?;
            } else if let Some(rule) = rule_of_named_file(loaded, &source)? {
                stage_ruled_file(loaded, stage, target, &source, rule, true)?;
            } else {
                copy_file_to_target(loaded, &source, &target_path)?;
                let name = source.file_name().and_then(OsStr::to_str);
                let naming = project_script_naming(&loaded.project);
                script = name.and_then(|name| infer_source_script(name, &naming));
                if let Some((class_name, _, run_context)) = &mut script {
                    let made = (target, *class_name, *run_context);
                    if stage_metadata_beside(loaded, stage, &source, made)? {
                        *run_context = None;
                    }
                }
            }
        } else {
            bail!("Project tree source does not exist: {}", source.display());
        }
    } else if !target_path.is_file() && !stage_script_without_text(loaded, stage, target, node)? {
        make_folder(&target_path)?;
    }
    let container_class = if node.class_name.is_none() {
        super::engine_container_class(&target.join("."))
    } else {
        None
    };
    if node.id.is_some()
        || node.class_name.is_some()
        || container_class.is_some()
        || !node.properties.is_empty()
        || !node.attributes.is_empty()
        || node.tags.is_some()
    {
        let inferred_class;
        let class_name = if let Some(class_name) = node.class_name.as_deref() {
            class_name
        } else if let Some(class_name) = container_class {
            class_name
        } else if target.len() == 1 {
            target[0].as_str()
        } else {
            inferred_class = match &script {
                Some((class_name, ..)) => (*class_name).to_string(),
                None => implied_stage_class(stage, target)?,
            };
            inferred_class.as_str()
        };
        let mut properties = normalize_property_map(Some(class_name), &node.properties)
            .with_context(|| format!("Invalid properties on '{}'", target.join(".")))?;
        if let Some((script_class, _, Some(run_context))) = script
            && script_class == class_name
        {
            let context = || crate::editor::paths::editor_run_context_value(run_context);
            properties.entry("RunContext").or_insert_with(context);
        }
        let attributes = normalize_property_map(None, &node.attributes)
            .with_context(|| format!("Invalid attributes on '{}'", target.join(".")))?;
        add_rojo_references(&mut properties, &attributes);
        override_stage_identity(
            stage,
            target,
            node.class_name.as_deref().or(container_class),
            node.id.as_deref(),
        )?;
        // A node that nothing fills describes the first of its name.
        let mut ordinals = active_target_ordinals(target);
        if node.path.is_none() {
            ordinals.resize(target.len(), 1);
        }
        with_target_parts(target, &ordinals, |target| {
            update_stage_instance(
                stage,
                target,
                class_name,
                node.id.as_deref(),
                &properties,
                &attributes,
                node.tags.as_deref(),
            )
        })?;
    }
    for (name, value) in &node.children {
        if name.starts_with('$') {
            continue;
        }
        let child: ProjectNode = serde_json::from_value(value.clone()).with_context(|| {
            format!("Project tree node '{}' must be an object", target.join("."))
        })?;
        let mut child_target = target.to_vec();
        child_target.push(name.clone());
        stage_tree_node(loaded, stage, &child_target, &child)?;
    }
    Ok(())
}

/// In a build, a script that the tree makes and no file gives a text has an
/// empty one, and comes from the project file. Tells whether that is so.
fn stage_script_without_text(
    loaded: &LoadedProject,
    stage: &Path,
    target: &[String],
    node: &ProjectNode,
) -> Result<bool> {
    let ending = match node.class_name.as_deref() {
        Some("Script") => ".server.luau",
        Some("LocalScript") => ".client.luau",
        Some("ModuleScript") => ".luau",
        _ => return Ok(false),
    };
    let path = target_fs_path(stage, target);
    if note_stage(|record| record.apart) != Some(true)
        || path.exists()
        || crate::editor::sync::is_lua_source_class(&implied_stage_class(stage, target)?)
    {
        return Ok(false);
    }
    let mut script = path.clone().into_os_string();
    script.push(ending);
    let script = PathBuf::from(script);
    if let Some(parent) = script.parent() {
        make_folder(parent)?;
    }
    reach(&script, |script| fs::write(script, ""))?;
    note_made(stage, &script);
    note_script_alone(&path, &script);
    note_stage(|record| {
        record.transforms.push(ProjectionTransform {
            target: target.to_vec(),
            source: loaded.tree_file().into_owned(),
            script_class_name: node.class_name.clone().map(Cow::Owned),
            format: None,
            is_named: true,
        });
    });
    Ok(true)
}

pub(super) fn stage_mount(
    loaded: &LoadedProject,
    stage: &Path,
    mount: &ProjectMount,
) -> Result<()> {
    with_project_target(&mount.target, |target| {
        stage_mount_target(loaded, stage, mount, target)
    })
}

fn stage_mount_target(
    loaded: &LoadedProject,
    stage: &Path,
    mount: &ProjectMount,
    target: &[String],
) -> Result<()> {
    let source = loaded.root.join(&mount.source);
    let directory = crate::project::storage::source_directory_exists(&source);
    if !source.exists() && !directory && mount.optional {
        return Ok(());
    }
    if directory {
        stage_source_directory(loaded, stage, &source, target, true)?;
        if !service_settings_path(&source).is_file() {
            update_stage_instance(
                stage,
                target,
                &staged_directory_class(stage, target)?,
                None,
                &Map::new(),
                &Map::new(),
                None,
            )?;
        }
        return Ok(());
    }
    let name = source
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if name.ends_with(".project.json") || name.ends_with(".project.jsonc") {
        let nested = load_nested_project(&source)?;
        stage_nested_project_at_target(&nested, stage, target)?;
        return Ok(());
    }
    if path_extension_is(&source, &["rbxm", "rbxmx"]) {
        import_model_at_target(stage, target, &source)?;
        return Ok(());
    }
    if path_extension_is(&source, &["renium"]) {
        merge_settings_mount(stage, target, &source)?;
        return Ok(());
    }
    if source.is_file() {
        copy_file_to_target(loaded, &source, &target_fs_path(stage, target))?;
        return Ok(());
    }
    bail!("Mount source does not exist: {}", source.display())
}

pub(super) fn stage_adapter(
    loaded: &LoadedProject,
    stage: &Path,
    adapter: &AdapterSpec,
) -> Result<()> {
    with_project_target(&adapter.target, |target| {
        stage_adapter_target(loaded, stage, adapter, target)
    })
}

fn stage_adapter_target(
    loaded: &LoadedProject,
    stage: &Path,
    adapter: &AdapterSpec,
    target: &[String],
) -> Result<()> {
    let source = loaded.root.join(&adapter.source);
    let format = adapter_format(adapter)?;
    validate_adapter_source(&source, format)?;
    if adapter.direction == AdapterDirection::ToProject && loaded.takes_back(adapter) {
        note_stage(|record| {
            record.transforms.push(ProjectionTransform {
                target: target.to_vec(),
                source: source.clone(),
                script_class_name: None,
                format: Some(format),
                is_named: true,
            });
        });
    }
    stage_adapter_format(loaded, stage, target, &source, format)?;
    if let AdapterFormat::ModelJson
    | AdapterFormat::Rbxm
    | AdapterFormat::Rbxmx
    | AdapterFormat::NestedProject = format
    {
        return Ok(());
    }
    let made = (target, class_of_data(format), None);
    stage_metadata_beside(loaded, stage, &source, made).map(drop)
}

fn class_of_data(format: AdapterFormat) -> &'static str {
    match format {
        AdapterFormat::Text => "StringValue",
        AdapterFormat::Csv => "LocalizationTable",
        _ => "ModuleScript",
    }
}

fn stage_adapter_format(
    loaded: &LoadedProject,
    stage: &Path,
    target: &[String],
    source: &Path,
    format: AdapterFormat,
) -> Result<()> {
    match format {
        AdapterFormat::Text => stage_text_value(stage, target, source),
        AdapterFormat::Csv => stage_localization_table(stage, target, source),
        AdapterFormat::ModelJson => stage_model_json(stage, target, source)
            .with_context(|| format!("Invalid model JSON in {}", source.display())),
        AdapterFormat::Rbxm | AdapterFormat::Rbxmx => import_model_at_target(stage, target, source),
        AdapterFormat::NestedProject => {
            let nested = load_nested_project(source)?;
            stage_nested_project_at_target(&nested, stage, target)
        }
        _ => stage_module_data(loaded, stage, target, source, format),
    }
}

fn stage_text_value(stage: &Path, target: &[String], source: &Path) -> Result<()> {
    let value =
        fs::read_to_string(source).with_context(|| format!("{} is not UTF-8", source.display()))?;
    let properties = Map::from_iter([("Value".to_string(), Value::String(value))]);
    update_stage_instance(
        stage,
        target,
        "StringValue",
        None,
        &properties,
        &Map::new(),
        None,
    )
}

fn stage_localization_table(stage: &Path, target: &[String], source: &Path) -> Result<()> {
    let value = (fs::read_to_string(source).map_err(anyhow::Error::from))
        .and_then(|text| localization_csv_to_json(&text))
        .with_context(|| format!("Invalid CSV in {}", source.display()))?;
    let properties = Map::from_iter([("Contents".to_string(), Value::String(value))]);
    update_stage_instance(
        stage,
        target,
        "LocalizationTable",
        None,
        &properties,
        &Map::new(),
        None,
    )
}

fn stage_module_data(
    loaded: &LoadedProject,
    stage: &Path,
    target: &[String],
    source: &Path,
    format: AdapterFormat,
) -> Result<()> {
    let bytes = render_adapter(source, format)?;
    let text = String::from_utf8(bytes).context("Generated adapter source is not UTF-8")?;
    let write = |output: &Path| -> Result<()> {
        if let Some(parent) = output.parent() {
            make_folder(parent)?;
        }
        reach(output, |output| fs::write(output, &text))?;
        note_made(stage, output);
        lent::take_back(output);
        Ok(())
    };
    let is_alone = names_alone(target).is_some();
    if is_alone {
        let output = adapter_target_script_path(loaded, stage, target);
        write(&output)?;
        note_script_alone(&target_fs_path(stage, target), &output);
    }
    let properties = Map::from_iter([("Source".to_string(), Value::String(text.clone()))]);
    update_stage_instance(
        stage,
        target,
        "ModuleScript",
        None,
        &properties,
        &Map::new(),
        None,
    )?;
    if !is_alone {
        let document = take_service_document(stage, &target[0])?;
        let output = script_path_in_stage(stage, &target[0], &document, target)?;
        keep_stage_document(service_settings_path(&stage.join(&target[0])), document)?;
        write(&output)?;
        let place = output.strip_prefix(stage)?.to_path_buf();
        note_stage(|record| record.given.insert(place, source.to_path_buf()));
    }
    Ok(())
}

/// Where the script at `target` has its file beside those of its name.
fn script_path_in_stage(
    stage: &Path,
    service: &str,
    document: &SettingsBytecode,
    target: &[String],
) -> Result<PathBuf> {
    let row = find_document_target(document, target)?;
    let folder = stage.join(service);
    let is_file = |path: &Path| lent::stands(path);
    let paths = crate::editor::paths::source_paths_among(
        document,
        service,
        &folder,
        &[row],
        &is_file,
        false,
    );
    let path = paths.into_iter().next().flatten();
    path.with_context(|| format!("{} has no file", names_of(target).join(".")))
}

/// What the staged directory of the node at `target` makes it: the script of
/// an init file or a Folder. The service's document can
/// predate the files staged since it was written, so the directory is asked,
/// and the node is what a document read from the staged files would hold.
/// A directory holds only the first sibling of its name, and one of several is
/// not asked for its own.
fn staged_directory_instance(
    stage: &Path,
    target: &[String],
    ordinals: &[usize],
) -> Result<(String, Map<String, Value>)> {
    let directory = target_fs_path(stage, target);
    if ordinals
        .iter()
        .take(target.len())
        .any(|ordinal| *ordinal != 1)
        || (target.last()).is_some_and(|name| name_and_row(name).1.is_some())
        || !directory.is_dir()
    {
        return Ok(("Folder".to_string(), Map::new()));
    }
    let parent = match target {
        [service, _] => service.as_str(),
        _ => "",
    };
    crate::rbx::model::source_directory_instance(
        &directory,
        parent,
        &super::cached_script_naming(&directory),
    )
}

/// Gives a node of the class its staged directory makes it the directory's
/// properties where the node has none of that name.
fn adopt_directory_properties(
    instance: &mut SettingsBytecodeInstance,
    (class_name, properties): (String, Map<String, Value>),
) {
    if instance.class_name == class_name {
        for (name, value) in properties {
            instance.properties.entry(name).or_insert(value);
        }
    }
}

/// The class the staged directory of the node at `target` makes it.
fn staged_directory_class(stage: &Path, target: &[String]) -> Result<String> {
    Ok(staged_directory_instance(stage, target, &active_target_ordinals(target))?.0)
}

/// The class that scripts which an earlier read left in the stage make the node
/// at `target`.
fn class_left_standing(stage: &Path, target: &[String]) -> Result<Option<String>> {
    let class_name = staged_directory_class(stage, target)?;
    if class_name == "Folder" {
        return Ok(None);
    }
    let folder = target_fs_path(stage, target);
    let is_left = |record: &mut StageRecord| {
        let mut standing = record.standing.iter();
        standing.any(|file| file.parent() == Some(&folder))
    };
    Ok((note_stage(is_left) == Some(true)).then_some(class_name))
}

/// The class of the node at `target` when the project names none: the class
/// the stage already gives it, or, for a node the stage does not hold yet,
/// the class its staged directory makes it.
fn implied_stage_class(stage: &Path, target: &[String]) -> Result<String> {
    match stage_target_class(stage, target)? {
        Some(class_name) => Ok(class_name),
        None => staged_directory_class(stage, target),
    }
}

fn update_stage_instance(
    stage: &Path,
    target: &[String],
    class_name: &str,
    explicit_id: Option<&str>,
    properties: &Map<String, Value>,
    attributes: &Map<String, Value>,
    tags: Option<&[String]>,
) -> Result<()> {
    let ordinals = active_target_ordinals(target);
    let service = target
        .first()
        .context("Projection target must include a service")?;
    if ordinals.first().copied().unwrap_or(1) != 1 {
        bail!("Projection service roots always have ordinal 1");
    }
    let mut document = take_service_document(stage, service)?;
    let mut parent_index = 0usize;
    for (position, name) in target.iter().enumerate().skip(1) {
        let final_node = position + 1 == target.len();
        let expected_class = if final_node { class_name } else { "Folder" };
        let ordinal = ordinals.get(position).copied();
        let selected = ordinal.unwrap_or(1);
        let (matched, match_count) =
            select_named_child(&document, Some(parent_index), name, selected);
        if ordinal.is_none() && final_node && match_count > 1 {
            bail!(
                "The project files hold {} {match_count} times, and a file or folder of the project goes into it too. Give each of them a name of its own.",
                target.join(".")
            );
        }
        if selected > match_count + 1 {
            bail!(
                "Projection target '{}' cannot create ordinal {} for '{}' before ordinal {} exists",
                target.join("."),
                selected,
                name,
                selected - 1
            );
        }
        let index = if let Some(index) = matched {
            if final_node && document.instances[index].class_name != expected_class {
                // A plain folder is what its files make of it until something
                // tells its class, and a script is one again without its file.
                let held = &mut document.instances[index];
                if expected_class == "Folder" && is_lua_source_class(&held.class_name) {
                    let was = held.class_name.clone();
                    change_class(held, expected_class);
                    let was = (was, held.properties.remove("RunContext"));
                    note_stage(|record| record.turned.insert(held.settings_id.clone(), was));
                } else if held.class_name == "Folder" {
                    document.instances[index].class_name = expected_class.to_string();
                    adopt_directory_properties(
                        &mut document.instances[index],
                        staged_directory_instance(stage, target, &ordinals)?,
                    );
                } else {
                    bail!(
                        "Projection target '{}' already exists as {}, expected {}",
                        target.join("."),
                        document.instances[index].class_name,
                        expected_class
                    );
                }
            }
            index
        } else {
            let identity = target
                .iter()
                .enumerate()
                .take(position + 1)
                .map(|(index, segment)| {
                    let name = name_and_row(segment).0;
                    format!("{}[{}]", name, ordinals.get(index).copied().unwrap_or(1))
                })
                .collect::<Vec<_>>()
                .join(".");
            let (name, row) = name_and_row(name);
            let settings_id = if final_node {
                explicit_id
                    .or(row)
                    .map_or_else(|| made_id(&identity, expected_class), str::to_string)
            } else {
                projection_settings_id("folder", &identity)
            };
            // A folder of the store that moved away keeps the id it has.
            let is_taken = explicit_id.is_none()
                && (document.instances.iter()).any(|row| row.settings_id == settings_id);
            let settings_id = match is_taken {
                true => projection_settings_id("beside", &settings_id),
                false => settings_id,
            };
            let index = document.instances.len();
            let mut created = SettingsBytecodeInstance::new(
                settings_id,
                name.to_string(),
                expected_class.to_string(),
                Some(parent_index),
            );
            let directory = staged_directory_instance(stage, &target[..=position], &ordinals)?;
            // A node on the way to the target has no class of its own.
            if !final_node {
                created.class_name.clone_from(&directory.0);
            }
            adopt_directory_properties(&mut created, directory);
            note_adopted(std::slice::from_ref(&created));
            document.instances.push(created);
            index
        };
        parent_index = index;
    }
    let target_index = if target.len() == 1 { 0 } else { parent_index };
    let instance = &document.instances[target_index];
    if target.len() == 1 && instance.class_name != class_name {
        bail!(
            "Projection cannot change service root '{}' from {} to {}",
            target[0],
            instance.class_name,
            class_name
        );
    }
    if properties.contains_key("RunContext") {
        note_stage(|record| record.contexts.insert(instance.settings_id.clone()));
    }
    set_stage_properties(&mut document, target_index, properties.clone())
        .with_context(|| format!("Invalid properties on '{}'", target.join(".")))?;
    let instance = &mut document.instances[target_index];
    instance.attributes.extend(attributes.clone());
    if let Some(tags) = tags {
        if tags.is_empty() {
            instance.properties.remove("Tags");
        } else {
            instance.properties.insert(
                "Tags".to_string(),
                Value::Array(tags.iter().cloned().map(Value::String).collect()),
            );
        }
    }
    keep_stage_document(service_settings_path(&stage.join(service)), document)
}

/// The document of a staged service, taken for a change; one that no store
/// gives starts from the service's script files.
pub(super) fn take_service_document(stage: &Path, service: &str) -> Result<SettingsBytecode> {
    let service_dir = stage.join(service);
    if let Some(document) = take_stage_document(&service_settings_path(&service_dir))? {
        return Ok(document);
    }
    join_scripts_with_their_folders(stage)?;
    let document = crate::rbx::model::source_rows_document(&service_dir, service)?;
    note_adopted(&document.instances);
    Ok(document)
}

/// Notes instances of the staged service that no store of the project holds.
fn note_adopted(instances: &[SettingsBytecodeInstance]) {
    note_stage(|record| {
        (record.adopted).extend(
            instances
                .iter()
                .map(|instance| instance.settings_id.clone()),
        );
    });
}

/// Gives an instance the properties a project file states. What a place file
/// never saves goes into the property it is read from: Position into the
/// CFrame, ClockTime into TimeOfDay.
pub(super) fn set_stage_properties(
    document: &mut SettingsBytecode,
    index: usize,
    properties: Map<String, Value>,
) -> Result<()> {
    for (mut name, mut value) in properties {
        fold_derived_property(
            document,
            index,
            &mut name,
            &mut value,
            PropertyScope::Property,
        )?;
        document.instances[index].properties.insert(name, value);
    }
    Ok(())
}

fn ensure_stage_parent<'a>(stage: &Path, target: &'a [String]) -> Result<&'a [String]> {
    let parent = &target[..target.len() - 1];
    let parent_class = if parent.len() == 1 {
        parent[0].clone()
    } else {
        implied_stage_class(stage, parent)?
    };
    update_stage_instance(
        stage,
        parent,
        &parent_class,
        None,
        &Map::new(),
        &Map::new(),
        None,
    )?;
    Ok(parent)
}

fn import_model_at_target(stage: &Path, target: &[String], model: &Path) -> Result<()> {
    let service = target.first().context("Model target has no service")?;
    let is_service = target.len() == 1;
    let parent = match is_service {
        true => target,
        false => ensure_stage_parent(stage, target)?,
    };
    let service_dir = stage.join(service);
    let settings_path = service_settings_path(&service_dir);
    let mut document = take_service_document(stage, service)?;
    let parent_index = find_document_target(&document, parent)?;
    let mut dom = crate::rbx::model::read_model_to_import(model)?;
    let roots = crate::rbx::encode::rbx_model_top_level_refs(&dom);
    let several = roots.len() > 1;
    let root = if several {
        let folder = rbx_dom_weak::InstanceBuilder::new("Folder");
        let folder = dom.insert(dom.root_ref(), folder);
        dom.transfer_all_within(&roots, folder);
        Some(folder)
    } else {
        roots.first().copied()
    };
    let name = name_and_row(&target[target.len() - 1]).0;
    if let Some(root) = root.and_then(|root| dom.get_by_ref_mut(root)) {
        root.name = name.to_string();
    }
    let first = document.instances.len();
    let place = (Some(settings_path.as_path()), service.as_str());
    let outcome = crate::rbx::model::import_rbx_dom_into_document(
        &mut document,
        place,
        &dom,
        Some(parent_index),
        ahash::AHashSet::new(),
    )?;
    document.instances[first].name = name.to_string();
    if is_service {
        // The service is there already, and takes what the model's root has.
        let root = &mut document.instances[first];
        let (properties, attributes) = (
            std::mem::take(&mut root.properties),
            std::mem::take(&mut root.attributes),
        );
        let service = &mut document.instances[parent_index];
        service.properties.extend(properties);
        service.attributes.extend(attributes);
        let (root_id, service_id) = (
            document.instances[first].settings_id.clone(),
            document.instances[parent_index].settings_id.clone(),
        );
        // The paths of the model go through its root. The ids do without.
        let by_id = |reference: &mut Map<String, Value>| {
            let Some(id) = reference.get_mut("settingsId") else {
                return;
            };
            if id.as_str() == Some(&root_id) {
                *id = Value::String(service_id.clone());
            }
            for name in ["pathSegments", "pathOrdinals", "instanceIndex"] {
                reference.remove(name);
            }
        };
        for (index, instance) in document.instances.iter_mut().enumerate() {
            if index != parent_index && index <= first {
                continue;
            }
            if instance.parent_index == Some(first) {
                instance.parent_index = Some(parent_index);
            }
            crate::settings::bytecode::visit_reference_objects_mut(&mut instance.properties, by_id);
        }
        crate::settings::instance::remove_instances_at_indices(&mut document, &[first], true)?;
    } else if several {
        let own = projection_settings_id("model-container", &names_of(target).join("."));
        let mut settings_id = own.clone();
        let mut suffix = 2usize;
        while (document.instances.iter()).any(|instance| instance.settings_id == settings_id) {
            settings_id = format!("{own}:{suffix}");
            suffix += 1;
        }
        document.instances[first].settings_id = settings_id;
    }
    let rows = document.instances.iter().enumerate().skip(first);
    let rows = rows.map(|(index, instance)| (instance.settings_id.as_str(), index));
    let rows = rows.collect::<HashMap<_, _>>();
    let mut scripts = Vec::with_capacity(outcome.source_by_settings_id.len());
    for (settings_id, bytes) in outcome.source_by_settings_id {
        let index = (rows.get(&*settings_id).copied())
            .with_context(|| format!("Imported script id {settings_id} disappeared"))?;
        scripts.push((index, bytes));
    }
    let of_scripts = scripts.iter().map(|(index, _)| *index).collect::<Vec<_>>();
    let is_file = |path: &Path| lent::stands(path);
    let source_paths = crate::editor::paths::source_paths_among(
        &document,
        service,
        &service_dir,
        &of_scripts,
        &is_file,
        false,
    );
    let mut made = HashSet::new();
    for ((index, bytes), source_path) in scripts.into_iter().zip(source_paths) {
        let source_path = source_path.with_context(|| {
            let id = &document.instances[index].settings_id;
            format!("Imported script {id} has no source path")
        })?;
        if let Some(folder) = source_path.parent()
            && made.insert(folder.to_path_buf())
        {
            make_folder(folder)?;
        }
        // One that is read-only there is replaced.
        fs::write(&source_path, &bytes).or_else(|_| atomic_write_file(&source_path, &bytes))?;
        note_made(stage, &source_path);
    }
    keep_stage_document(settings_path, document)
}

fn merge_settings_mount(stage: &Path, target: &[String], source: &Path) -> Result<()> {
    if target.len() < 2 {
        bail!("Settings mount target must include a service and parent path");
    }
    let parent = ensure_stage_parent(stage, target)?;
    let mounted = read_project_store(source)?;
    let roots = mounted
        .instances
        .iter()
        .enumerate()
        .filter_map(|(index, instance)| instance.parent_index.is_none().then_some(index))
        .collect::<Vec<_>>();
    if roots.len() > 1 {
        update_stage_instance(
            stage,
            target,
            "Folder",
            None,
            &Map::new(),
            &Map::new(),
            None,
        )?;
    }
    let service = &target[0];
    let settings_path = service_settings_path(&stage.join(service));
    let mut destination = take_service_document(stage, service)?;
    let parent_index = if roots.len() > 1 {
        find_document_target(&destination, target)?
    } else {
        find_document_target(&destination, parent)?
    };
    let mut remap = HashMap::new();
    let mut remapped_ids = HashMap::new();
    for (index, instance) in mounted.instances.iter().enumerate() {
        let next = destination.instances.len();
        let parent = if roots.contains(&index) {
            Some(parent_index)
        } else {
            instance
                .parent_index
                .and_then(|value| remap.get(&value).copied())
        };
        let mut instance = instance.clone();
        instance.parent_index = parent;
        if roots.len() == 1 && roots[0] == index {
            instance.name.clone_from(&target[target.len() - 1]);
        }
        let old_settings_id = instance.settings_id.clone();
        if destination
            .instances
            .iter()
            .any(|existing| existing.settings_id == instance.settings_id)
        {
            instance.settings_id =
                projection_settings_id("mounted", &format!("{}:{index}", target.join(".")));
        }
        remapped_ids.insert(old_settings_id, instance.settings_id.clone());
        destination.instances.push(instance);
        remap.insert(index, next);
    }
    remap_mounted_document_references(
        &mounted,
        &mut destination,
        &remap,
        &remapped_ids,
        target,
        roots.len() == 1,
        source,
    )?;
    keep_stage_document(settings_path, destination)
}

/// A store of the project, noted with the hash of the bytes it is read from.
fn read_project_store(source: &Path) -> Result<SettingsBytecode> {
    let (document, hash) = SettingsBytecode::read_file_hashed(source)?;
    note_stage(|record| record.stores.insert(source.to_path_buf(), hash));
    Ok(document)
}

fn merge_settings_document_at_target(
    stage: &Path,
    target: &[String],
    source: &Path,
    held: Option<SettingsBytecode>,
) -> Result<()> {
    let staged = service_settings_path(&stage.join(&target[0]));
    if target.len() == 1
        && !staged.is_file()
        && note_stage(|record| record.documents.contains_key(&staged)) == Some(false)
    {
        let (bytes, hash) = SettingsBytecode::read_file_bytes(source)?;
        note_stage(|record| record.stores.insert(source.to_path_buf(), hash));
        make_folder(stage.join(&target[0]))?;
        reach(&staged, |staged| fs::write(staged, &bytes))?;
        note_own(&staged, &bytes);
        return Ok(());
    }
    let mounted = held.map_or_else(|| read_project_store(source), Ok)?;
    let roots = mounted
        .instances
        .iter()
        .enumerate()
        .filter_map(|(index, instance)| instance.parent_index.is_none().then_some(index))
        .collect::<Vec<_>>();
    let mut root_class = roots
        .first()
        .and_then(|index| mounted.instances.get(*index))
        .map_or("Folder", |instance| instance.class_name.as_str());
    // An init script can have come after the store was written.
    let folder_class = staged_directory_class(stage, target)?;
    if folder_class != "Folder" && (root_class == "Folder" || is_lua_source_class(root_class)) {
        root_class = &folder_class;
    }
    update_stage_instance(
        stage,
        target,
        root_class,
        None,
        &Map::new(),
        &Map::new(),
        None,
    )?;
    let service = target
        .first()
        .context("Settings source target must include a service")?;
    let settings_path = service_settings_path(&stage.join(service));
    let mut destination = take_service_document(stage, service)?;
    let target_index = find_document_target(&destination, target)?;
    let single_root = roots.len() == 1;
    let mut index_map = HashMap::new();
    let mut id_map = HashMap::new();
    let mut used_ids = destination
        .instances
        .iter()
        .map(|instance| instance.settings_id.clone())
        .collect::<BTreeSet<_>>();
    // The children the stage has already, each taken by one instance.
    let mut held = settings_children_by_parent(&destination);
    let holds_some = held.iter().map(|below| !below.is_empty());
    let holds_some = holds_some.collect::<Vec<_>>();
    let mut holds = vec![false; mounted.instances.len()];
    for parent in mounted.instances.iter().filter_map(|row| row.parent_index) {
        holds[parent] = true;
    }
    let context_of = |row: &SettingsBytecodeInstance| {
        source_context(row.properties.get("RunContext").and_then(run_context_name))
    };
    let is_apart = note_stage(|record| record.apart) == Some(true);
    let mut made = Vec::new();
    for (source_index, source_instance) in mounted.instances.iter().enumerate() {
        let destination_index = if roots.contains(&source_index) && single_root {
            target_index
        } else {
            let parent = source_instance
                .parent_index
                .and_then(|parent| index_map.get(&parent).copied())
                .unwrap_or(target_index);
            // Of several of one name, the one that is most like it. An edit has
            // spelled one of a project of its own as its folder is.
            let of_files = is_apart && is_of_files(source_instance);
            let is_folder = of_files && source_instance.class_name == "Folder";
            let unlike = |child: usize| {
                let there = &destination.instances[child];
                let is_spelled_so = there.name == source_instance.name;
                let is_named_so = is_spelled_so
                    || is_apart && there.name.eq_ignore_ascii_case(&source_instance.name);
                is_named_so.then(|| {
                    (
                        !is_spelled_so,
                        there.class_name != source_instance.class_name,
                        holds_some[child] != holds[source_index],
                        !is_folder && context_of(there) != context_of(source_instance),
                    )
                })
            };
            let child = held.get_mut(parent).and_then(|children| {
                let mut found = None;
                for (at, child) in children.iter().enumerate() {
                    if let Some(far) = unlike(*child)
                        && found.is_none_or(|(held, _)| far < held)
                    {
                        found = Some((far, at));
                        if far == (false, false, false, false) {
                            break;
                        }
                    }
                }
                Some(children.remove(found?.1))
            });
            child.unwrap_or_else(|| {
                destination.instances.push(SettingsBytecodeInstance::new(
                    String::new(),
                    source_instance.name.clone(),
                    source_instance.class_name.clone(),
                    Some(parent),
                ));
                destination.instances.len() - 1
            })
        };
        let mut output_id = source_instance.settings_id.clone();
        let current_id = destination.instances[destination_index].settings_id.clone();
        if output_id != current_id
            && used_ids.contains(&output_id)
            && let Some(other) = give_way(&mut destination, &index_map, &output_id)
        {
            used_ids.remove(&output_id);
            used_ids.insert(other);
        }
        if output_id != current_id && used_ids.contains(&output_id) {
            output_id = projection_settings_id(
                "settings-source",
                &format!("{}:{source_index}", target.join(".")),
            );
        }
        used_ids.remove(&current_id);
        made.push(current_id);
        used_ids.insert(output_id.clone());
        let output = &mut destination.instances[destination_index];
        output.settings_id.clone_from(&output_id);
        let mut properties = source_instance.properties.clone();
        if destination_index != target_index {
            // Edited as a folder, it is still the script its own project makes it.
            let is_script = is_lua_source_class(&output.class_name);
            if !is_script || source_instance.class_name != "Folder" {
                output.class_name.clone_from(&source_instance.class_name);
            }
        } else if source_instance.class_name != root_class {
            properties.remove("RunContext");
        }
        output.properties.extend(properties);
        output.attributes.extend(source_instance.attributes.clone());
        index_map.insert(source_index, destination_index);
        id_map.insert(source_instance.settings_id.clone(), output_id);
    }
    // What the stage made before for the same instances, this store holds.
    note_stage(|record| {
        for id in made.iter().chain(id_map.values()) {
            record.adopted.remove(id);
        }
    });
    remap_mounted_document_references(
        &mounted,
        &mut destination,
        &index_map,
        &id_map,
        target,
        single_root,
        source,
    )?;
    if is_apart {
        put_in_order_of_store(&mut destination, &index_map);
    }
    keep_stage_document(settings_path, destination)
}

/// Gives the instances of one name in `document` the order they have in a store, as
/// an edit of it counts them, and has those that it lacks follow. `places` has the
/// row here of each row there.
pub(super) fn put_in_order_of_store(
    document: &mut SettingsBytecode,
    places: &HashMap<usize, usize>,
) {
    let mut ranks = vec![usize::MAX; document.instances.len()];
    for (rank, row) in places {
        ranks[*row] = *rank;
    }
    let rows = document.instances.iter().enumerate();
    let rows = rows.filter_map(|(row, instance)| Some((row, instance.parent_index?, instance)));
    let mut last = vec![0; ranks.len()];
    let mut mixed = HashSet::new();
    for (row, above, _) in rows.clone() {
        if ranks[row] < last[above] {
            mixed.insert(above);
        }
        last[above] = ranks[row];
    }
    let mut named = BTreeMap::<_, Vec<_>>::new();
    for (row, above, instance) in rows.filter(|(_, above, _)| mixed.contains(above)) {
        let name = instance.name.to_ascii_lowercase();
        named.entry((above, name)).or_default().push(row);
    }
    named.retain(|_, rows| !rows.is_sorted_by_key(|row| ranks[*row]));
    if named.is_empty() {
        return;
    }
    let children = settings_children_by_parent(document);
    let mut order = (0..document.instances.len()).collect::<Vec<_>>();
    // Those further down first: what is below an instance goes with it.
    for mut rows in named.into_values().rev() {
        rows.sort_by_key(|row| ranks[*row]);
        let (mut places, mut moved) = (Vec::new(), Vec::new());
        for row in rows {
            let mut below = vec![row];
            let mut at = 0;
            while let Some(row) = below.get(at) {
                below.extend(&children[*row]);
                at += 1;
            }
            below.sort_unstable();
            moved.extend(below.iter().map(|place| order[*place]));
            places.extend(below);
        }
        places.sort_unstable();
        for (place, row) in places.into_iter().zip(moved) {
            order[place] = row;
        }
    }
    let mut new = vec![None; order.len()];
    for (place, row) in order.iter().enumerate() {
        new[*row] = Some(place);
    }
    let mut rows = std::mem::take(&mut document.instances)
        .into_iter()
        .map(Some)
        .collect::<Vec<_>>();
    document.instances = order.iter().filter_map(|row| rows[*row].take()).collect();
    for instance in &mut document.instances {
        instance.parent_index = instance.parent_index.and_then(|above| new[above]);
    }
    remap_ref_indices(document, &new);
}

/// Gives the instance that the stage made as `id` another one, where a store
/// has that of one that moved away since; not one of the rows `held` by it.
fn give_way(
    document: &mut SettingsBytecode,
    held: &HashMap<usize, usize>,
    id: &str,
) -> Option<String> {
    let row = (document.instances.iter()).position(|row| row.settings_id == id)?;
    if held.values().any(|held| *held == row) {
        return None;
    }
    let other = projection_settings_id("beside", id);
    note_stage(|record| {
        record.adopted.remove(id).then(|| {
            record.adopted.insert(other.clone());
            let parts = (record.transforms.iter_mut()).flat_map(|made| &mut made.target);
            for part in parts.filter(|part| name_and_row(part).1 == Some(id)) {
                *part = with_row(name_and_row(part).0, &other);
            }
        })
    })??;
    document.instances[row].settings_id.clone_from(&other);
    Some(other)
}

fn remap_mounted_document_references(
    mounted: &SettingsBytecode,
    destination: &mut SettingsBytecode,
    indices: &HashMap<usize, usize>,
    ids: &HashMap<String, String>,
    target: &[String],
    single_root: bool,
    source: &Path,
) -> Result<()> {
    let mut target_ordinals = active_target_ordinals(target);
    if target_ordinals.is_empty() {
        target_ordinals.resize(target.len(), 1);
    }
    let remapper = MountedReferenceRemapper {
        ids,
        indices,
        target,
        target_ordinals: &target_ordinals,
        mounted: &mounted.instances,
        by_path: OnceCell::new(),
        path_root_components: usize::from(single_root),
    };
    for (source_index, source_instance) in mounted.instances.iter().enumerate() {
        let Some(destination_index) = indices.get(&source_index).copied() else {
            continue;
        };
        let output = &mut destination.instances[destination_index];
        remapper.remap_record(&mut output.properties)?;
        remapper.remap_record(&mut output.attributes)?;
        record_projection_identity(&output.settings_id, source, &source_instance.settings_id);
    }
    Ok(())
}

struct MountedReferenceRemapper<'a> {
    ids: &'a HashMap<String, String>,
    indices: &'a HashMap<usize, usize>,
    target: &'a [String],
    target_ordinals: &'a [usize],
    mounted: &'a [SettingsBytecodeInstance],
    /// What a path without an id is looked up in.
    by_path: OnceCell<ReferenceIndex<'a>>,
    path_root_components: usize,
}

impl MountedReferenceRemapper<'_> {
    fn remap_record(&self, record: &mut Map<String, Value>) -> Result<()> {
        for value in record.values_mut() {
            self.remap_value(value)?;
        }
        Ok(())
    }

    /// Renium 0.7.6 wrote a store whose references to its own instances have a
    /// path from the service too.
    fn go_by_own_id(&self, reference: &mut Map<String, Value>) {
        let id = reference.get("settingsId").and_then(Value::as_str);
        let path = reference.get("pathSegments").and_then(Value::as_array);
        let from_service = path.is_some_and(|path| {
            let mut names = path.iter().map(Value::as_str);
            (self.target.iter()).all(|name| names.next() == Some(Some(name)))
        });
        if from_service && id.is_some_and(|id| self.ids.contains_key(id)) {
            for key in ["instanceId", "pathSegments", "pathOrdinals"] {
                reference.remove(key);
            }
        }
    }

    fn remap_value(&self, value: &mut Value) -> Result<()> {
        match value {
            Value::Array(values) => {
                for value in values {
                    self.remap_value(value)?;
                }
            }
            Value::Object(object) => {
                if is_reference_object(object) {
                    self.go_by_own_id(object);
                    let mut internal_signal = false;
                    let mut external_signal = false;
                    for key in ["settingsId", "instanceId"] {
                        if let Some(old) = object.get(key).and_then(Value::as_str) {
                            if self.ids.contains_key(old) {
                                internal_signal = true;
                            } else if !old.is_empty() {
                                external_signal = true;
                            }
                        }
                    }
                    let old_index = object
                        .get("instanceIndex")
                        .and_then(Value::as_u64)
                        .and_then(|index| usize::try_from(index).ok())
                        .and_then(|index| index.checked_sub(1));
                    if let Some(old) = old_index {
                        if self.indices.contains_key(&old) {
                            internal_signal = true;
                        } else {
                            external_signal = true;
                        }
                    }
                    let path_segments = object
                        .get("pathSegments")
                        .and_then(Value::as_array)
                        .and_then(|values| {
                            values
                                .iter()
                                .map(Value::as_str)
                                .map(|value| value.map(str::to_string))
                                .collect::<Option<Vec<_>>>()
                        });
                    let path_ordinals = object
                        .get("pathOrdinals")
                        .and_then(Value::as_array)
                        .and_then(|values| {
                            values
                                .iter()
                                .map(Value::as_u64)
                                .map(|value| {
                                    value
                                        .filter(|value| *value > 0)
                                        .and_then(|value| usize::try_from(value).ok())
                                })
                                .collect::<Option<Vec<_>>>()
                        });
                    let mut resolved_path_ordinals = None;
                    if let Some(path) = path_segments.as_ref() {
                        let internal =
                            (self.by_path).get_or_init(|| ReferenceIndex::of(self.mounted));
                        let names = path.iter().map(String::as_str).collect::<Vec<_>>();
                        let candidates = internal.at_names(&names);
                        if !candidates.is_empty() {
                            if let Some(ordinals) = path_ordinals.as_ref() {
                                if ordinals.len() != path.len() {
                                    bail!(
                                        "Mounted settings reference pathOrdinals must contain one value per path segment"
                                    );
                                }
                                if internal.at_path(&names, ordinals).is_some() {
                                    internal_signal = true;
                                    resolved_path_ordinals = Some(ordinals.clone());
                                } else {
                                    external_signal = true;
                                }
                            } else if let [candidate] = candidates[..] {
                                internal_signal = true;
                                resolved_path_ordinals = Some(internal.ordinals_to(candidate));
                            } else {
                                bail!(
                                    "Mounted settings reference path '{}' is ambiguous; include pathOrdinals",
                                    path.join(".")
                                );
                            }
                        } else if !path.is_empty() {
                            external_signal = true;
                        }
                    }
                    if internal_signal && external_signal {
                        bail!("Mounted settings contain contradictory instance reference fields");
                    }
                    if internal_signal {
                        for key in ["settingsId", "instanceId"] {
                            if let Some(old) = object.get(key).and_then(Value::as_str)
                                && let Some(new) = self.ids.get(old)
                            {
                                object.insert(key.to_string(), Value::String(new.clone()));
                            }
                        }
                        if let Some(old) = object
                            .get("instanceIndex")
                            .and_then(Value::as_u64)
                            .and_then(|index| usize::try_from(index).ok())
                            .and_then(|index| index.checked_sub(1))
                            && let Some(new) = self.indices.get(&old)
                        {
                            object.insert("instanceIndex".to_string(), json!((new + 1) as u64));
                        }
                        if let Some(paths) =
                            object.get_mut("pathSegments").and_then(Value::as_array_mut)
                        {
                            let tail = paths
                                .iter()
                                .skip(self.path_root_components)
                                .cloned()
                                .collect::<Vec<_>>();
                            *paths = self
                                .target
                                .iter()
                                .cloned()
                                .map(Value::String)
                                .chain(tail)
                                .collect();
                            if let Some(source_ordinals) = resolved_path_ordinals {
                                let tail = source_ordinals
                                    .into_iter()
                                    .skip(self.path_root_components)
                                    .map(|ordinal| json!(ordinal as u64))
                                    .collect::<Vec<_>>();
                                object.insert(
                                    "pathOrdinals".to_string(),
                                    Value::Array(
                                        self.target_ordinals
                                            .iter()
                                            .map(|ordinal| json!(*ordinal as u64))
                                            .chain(tail)
                                            .collect(),
                                    ),
                                );
                            }
                        }
                    }
                }
                for value in object.values_mut() {
                    self.remap_value(value)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn stage_nested_project_at_target(
    nested: &LoadedProject,
    stage: &Path,
    target: &[String],
) -> Result<()> {
    stage_nested_project(nested, stage, target, false)
}

/// `stage_nested_project_at_target`, for a target that the stage has no row for
/// where it `is_new`.
fn stage_nested_project(
    nested: &LoadedProject,
    stage: &Path,
    target: &[String],
    is_new: bool,
) -> Result<()> {
    let path = fs::canonicalize(&nested.path)
        .with_context(|| format!("Failed to resolve nested project {}", nested.path.display()))?;
    let inserted = NESTED_STAGE_STACK.with(|stack| stack.borrow_mut().insert(path.clone()));
    if !inserted {
        bail!("Nested project cycle includes {}", nested.path.display());
    }
    let result = (|| -> Result<()> {
        validate_nested_project(nested)?;
        note_stage(|record| record.elsewhere.extend(nested.sources_elsewhere()));
        let source = nested.root.join(&nested.project.source_root);
        if nested.project.optional_root
            && nested.project.root.class_name.is_none()
            && !source.exists()
        {
            return Ok(());
        }
        let root_class = nested
            .project
            .root
            .class_name
            .as_deref()
            .unwrap_or("Folder");
        let flattened = root_class == "DataModel";
        let apart = super::cached_script_naming(stage).apart;
        cache_nested_script_naming(&target_fs_path(stage, target), nested, apart);
        let own_source = nested.root.join(&nested.project.source_root);
        cache_nested_script_naming(&own_source, nested, apart);
        let left_class = match nested.project.root.class_name {
            None => class_left_standing(stage, target)?,
            Some(_) => None,
        };
        let staged_root_class = if flattened {
            target
                .first()
                .filter(|_| target.len() == 1)
                .map_or("Folder", String::as_str)
        } else {
            left_class.as_deref().unwrap_or(root_class)
        };
        let is_beside_others = names_alone(target).is_none();
        if is_beside_others {
            // The store may have it as what it was before.
            override_stage_identity(stage, target, Some("Folder"), None)?;
            let row = target.last().and_then(|name| name_and_row(name).1);
            if let Some(row) = row.filter(|_| data_behind(nested).is_none()) {
                note_stage(|record| record.of_projects.insert(row.to_string()));
            }
        } else if nested.project.root.class_name.is_none()
            && left_class.is_none()
            && !is_new
            && source.is_dir()
            && stage_target_class(stage, target)?.is_some_and(|class| is_lua_source_class(&class))
        {
            // The store has the script that its files make of it.
            override_stage_identity(stage, target, Some("Folder"), None)?;
        } else if nested.project.root.class_name.is_none()
            && !is_new
            && source.is_file()
            && stage_target_class(stage, target)?.as_deref() == Some("Folder")
        {
            // The store has the folder of the script's file.
            let naming = project_script_naming(&nested.project);
            let name = source.file_name().and_then(OsStr::to_str);
            let class = name.and_then(|name| Some(infer_source_script(name, &naming)?.0));
            override_stage_identity(stage, target, class, None)?;
        }
        if let Some(format) = format_of_file(&source).filter(|_| source.is_file()) {
            note_stage(|record| {
                record.transforms.push(ProjectionTransform {
                    target: target.to_vec(),
                    source: source.clone(),
                    script_class_name: None,
                    format: Some(format),
                    is_named: true,
                });
            });
            stage_adapter_format(nested, stage, target, &source, format)?;
        } else if source.is_file() {
            let mut place = target_fs_path(stage, target);
            if is_beside_others || apart {
                // `Lib.luau` is another's or may become it, so this is the script
                // of the folder, under the same id with and without that file.
                if stage_target_class(stage, target)?.is_none() {
                    make_folder(&place)?;
                    refresh_stage_rows_below(stage, target)?;
                }
                place.push("init");
            }
            copy_file_to_target(nested, &source, &place)?;
            note_made(stage, &file_target_destination(nested, &source, &place));
            refresh_stage_rows_below(stage, target)?;
        } else {
            update_stage_instance(
                stage,
                target,
                staged_root_class,
                None,
                &Map::new(),
                &Map::new(),
                None,
            )?;
        }
        if source.is_dir() {
            stage_source_directory(nested, stage, &source, target, false)?;
            if !is_beside_others
                && !service_settings_path(&source).is_file()
                && nested.project.root.class_name.is_none()
            {
                // The root was made a Folder before its files were staged.
                let directory_class = staged_directory_class(stage, target)?;
                if directory_class != "Folder" {
                    update_stage_instance(
                        stage,
                        target,
                        &directory_class,
                        None,
                        &Map::new(),
                        &Map::new(),
                        None,
                    )?;
                }
            }
        }
        let folder = target_fs_path(stage, target);
        let has_folder = (is_beside_others || source.is_file()) && folder.is_dir();
        if has_folder && nested.project.root.class_name.is_none() {
            let naming = super::cached_script_naming(&folder);
            let (class, properties) =
                crate::rbx::model::source_directory_instance(&folder, "", &naming)?;
            if class != "Folder" {
                let nothing = Map::new();
                update_stage_instance(stage, target, &class, None, &properties, &nothing, None)?;
            }
        }
        if !flattened
            && (nested.project.root.class_name.is_some()
                || nested.project.root.id.is_some()
                || !nested.project.root.properties.is_empty()
                || !nested.project.root.attributes.is_empty()
                || nested.project.root.tags.is_some())
        {
            let class_name = nested
                .project
                .root
                .class_name
                .clone()
                .or(stage_target_class(stage, target)?)
                .unwrap_or_else(|| root_class.to_string());
            let properties =
                normalize_property_map(Some(&class_name), &nested.project.root.properties)?;
            let attributes = normalize_property_map(None, &nested.project.root.attributes)?;
            override_stage_identity(
                stage,
                target,
                nested.project.root.class_name.as_deref(),
                nested.project.root.id.as_deref(),
            )?;
            update_stage_instance(
                stage,
                target,
                &class_name,
                nested.project.root.id.as_deref(),
                &properties,
                &attributes,
                nested.project.root.tags.as_deref(),
            )?;
        }
        // The tree says more of what a mapped file makes, which is there first.
        for mount in &nested.project.mounts {
            let mut mounted = mount.clone();
            mounted.target = mount.target.with_prefix(target);
            stage_mount(nested, stage, &mounted)?;
        }
        for (name, node) in &nested.project.tree {
            let mut child_target = target.to_vec();
            child_target.push(name.clone());
            if flattened && is_service_class(name) {
                // A game inside a package: its services are folders here.
                let mut folder = node.clone();
                folder.class_name = None;
                folder.properties.clear();
                stage_tree_node(nested, stage, &child_target, &folder)?;
                continue;
            }
            stage_tree_node(nested, stage, &child_target, node)?;
        }
        for adapter in &nested.project.adapters {
            if adapter.direction == AdapterDirection::FromProject {
                continue;
            }
            let mut nested_adapter = adapter.clone();
            nested_adapter.target = adapter.target.with_prefix(target);
            stage_adapter(nested, stage, &nested_adapter)?;
        }
        Ok(())
    })();
    NESTED_STAGE_STACK.with(|stack| {
        stack.borrow_mut().remove(&path);
    });
    result.with_context(|| format!("Failed to read {}", nested.path.display()))
}

/// Takes out of a staged service what its stores have for the files in the folders
/// of the projects in it by their own places, and the projects do not make: an edit
/// of a store takes in every script file below its folder. `rows` are those of what
/// stands in the stage.
fn leave_out_files_of_projects(service_dir: &Path, rows: &mut [usize]) -> Result<()> {
    if !has_stores() {
        return Ok(());
    }
    let projects = note_stage(|record| std::mem::take(&mut record.folder_projects));
    let projects = projects.unwrap_or_default();
    if projects.is_empty() {
        return Ok(());
    }
    let service = service_dir.file_name().and_then(OsStr::to_str);
    let service = service.context("Projection service name is not UTF-8")?;
    let stage = service_dir.parent().unwrap_or(service_dir);
    let mut document = take_service_document(stage, service)?;
    let children = settings_children_by_parent(&document);
    let made = rows.iter().copied().collect::<HashSet<_>>();
    let mut left_out = Vec::new();
    for (folder, target) in &projects {
        let row = find_target_by_rows(&document, &children, target)?;
        for &child in row.iter().flat_map(|row| &children[*row]) {
            let rows = (&document, &children[..], &made);
            stands_for_a_file(rows, child, folder, &mut left_out);
        }
    }
    if !left_out.is_empty() {
        let gone =
            crate::settings::instance::remove_instances_at_indices(&mut document, &left_out, true)?;
        for row in rows {
            *row -= gone.partition_point(|gone| *gone < *row);
        }
    }
    keep_stage_document(service_settings_path(service_dir), document)?;
    note_stage(|record| record.folder_projects = projects);
    Ok(())
}

/// Whether a store of the project gave the service that is staged some of its rows.
fn has_stores() -> bool {
    note_stage(|record| record.stores.is_empty()) != Some(true)
}

/// The `targets`, each with whether a store gave the stage a row for it.
fn with_rows_there(stage: &Path, targets: Vec<Vec<String>>) -> Result<Vec<(Vec<String>, bool)>> {
    let Some(service) = targets.first().map(|target| target[0].clone()) else {
        return Ok(Vec::new());
    };
    if !has_stores() {
        return Ok(targets.into_iter().map(|target| (target, false)).collect());
    }
    let document = take_service_document(stage, &service)?;
    let children = settings_children_by_parent(&document);
    let found = targets.into_iter().map(|target| {
        let row = find_target_by_rows(&document, &children, &target)?;
        Ok((target, row.is_some()))
    });
    let found = found.collect::<Result<_>>();
    keep_stage_document(service_settings_path(&stage.join(service)), document)?;
    found
}

/// `find_document_target_optional` for many targets, where the `children` of each
/// row are known.
fn find_target_by_rows(
    document: &SettingsBytecode,
    children: &[Vec<usize>],
    target: &[String],
) -> Result<Option<usize>> {
    if !active_target_ordinals(target).is_empty() {
        return find_document_target_optional(document, target);
    }
    let is_named = |row: &usize, name: &str| {
        let (name, id) = name_and_row(name);
        let instance = &document.instances[*row];
        instance.name == name && id.is_none_or(|id| instance.settings_id == id)
    };
    let root = (document.instances.iter()).position(|instance| instance.parent_index.is_none());
    let root = root.filter(|row| is_named(row, &target[0]));
    Ok(target[1..].iter().fold(root, |above, name| {
        let mut below = children[above?].iter().copied();
        below.find(|row| is_named(row, name))
    }))
}

/// Whether the instance at `row` is there for a script that has its place in
/// `folder`, or for what such ones stand in, and is none of those `made`. Adds
/// each to `found`.
fn stands_for_a_file(
    rows: (&SettingsBytecode, &[Vec<usize>], &HashSet<usize>),
    row: usize,
    folder: &Path,
    found: &mut Vec<usize>,
) -> bool {
    let (document, children, made) = rows;
    let instance = &document.instances[row];
    let place = folder.join(&instance.name);
    let mut is_alone = true;
    for &child in &children[row] {
        is_alone &= stands_for_a_file(rows, child, &place, found);
    }
    let has_file = || match is_lua_source_class(&instance.class_name) {
        true => !has_own_text(instance) && script_of_folder(&place).is_some(),
        false => instance.class_name == "Folder" && !children[row].is_empty() && place.is_dir(),
    };
    let stands = is_alone && !made.contains(&row) && has_file();
    if stands {
        found.push(row);
    }
    stands
}

pub(super) fn find_document_target_optional(
    document: &SettingsBytecode,
    target: &[String],
) -> Result<Option<usize>> {
    find_document_target_optional_with_ordinals(document, target, &active_target_ordinals(target))
}

fn select_named_child(
    document: &SettingsBytecode,
    parent: Option<usize>,
    name: &str,
    selected: usize,
) -> (Option<usize>, usize) {
    let mut found = None;
    let mut count = 0;
    let (name, id) = name_and_row(name);
    for (index, instance) in document.instances.iter().enumerate() {
        if instance.parent_index == parent
            && instance.name == name
            && id.is_none_or(|id| instance.settings_id == id)
        {
            count += 1;
            if count == selected {
                found = Some(index);
            }
        }
    }
    (found, count)
}

/// The instance at `target`: of several with one name the one its ordinal
/// tells, or the first.
pub(super) fn find_document_target_optional_with_ordinals(
    document: &SettingsBytecode,
    target: &[String],
    ordinals: &[usize],
) -> Result<Option<usize>> {
    if !ordinals.is_empty() && ordinals.len() != target.len() {
        bail!("Projection target ordinals must contain one value per segment");
    }
    let mut parent = None;
    let mut found = None;
    for (depth, name) in target.iter().enumerate() {
        let selected = ordinals.get(depth).copied().unwrap_or(1);
        let (matched, match_count) = select_named_child(document, parent, name, selected);
        found = matched;
        if match_count == 0 {
            return Ok(None);
        }
        if selected > match_count {
            return Ok(None);
        }
        parent = found;
    }
    Ok(found)
}

pub(super) fn find_document_target(
    document: &SettingsBytecode,
    target: &[String],
) -> Result<usize> {
    let ordinals = active_target_ordinals(target);
    find_document_target_optional_with_ordinals(document, target, &ordinals)?.with_context(|| {
        if ordinals.is_empty() {
            format!("Projection target '{}' does not exist", target.join("."))
        } else {
            format!(
                "Projection target '{}' with ordinals {:?} does not exist",
                target.join("."),
                ordinals
            )
        }
    })
}

/// Takes out what the stage holds below `target`, which is made where it is
/// missing, and tells whether it was there.
pub(super) fn clear_stage_target_children(stage: &Path, target: &[String]) -> Result<bool> {
    let service = target
        .first()
        .context("Projection target must include a service")?;
    let was_there = stage_target_class(stage, target)?.is_some();
    if !was_there {
        update_stage_instance(
            stage,
            target,
            "Folder",
            None,
            &Map::new(),
            &Map::new(),
            None,
        )?;
    }
    let settings_path = service_settings_path(&stage.join(service));
    let mut document = take_service_document(stage, service)?;
    let target_index = find_document_target(&document, target)?;
    let mut below = document.instances.iter().map(|it| it.parent_index);
    if !below.any(|parent| parent == Some(target_index)) {
        keep_stage_document(settings_path, document)?;
        return Ok(was_there);
    }
    let children = settings_children_by_parent(&document);
    let mut removed = BTreeSet::new();
    let mut pending = children.get(target_index).cloned().unwrap_or_default();
    while let Some(index) = pending.pop() {
        if removed.insert(index) {
            pending.extend(children.get(index).into_iter().flatten().copied());
        }
    }
    let paths = projection_instance_path_parts(&document);
    let settings_ids = document
        .instances
        .iter()
        .map(|instance| instance.settings_id.clone())
        .collect::<Vec<_>>();
    let parent_ids = document
        .instances
        .iter()
        .map(|instance| {
            instance
                .parent_index
                .and_then(|parent| settings_ids.get(parent))
                .cloned()
        })
        .collect::<Vec<_>>();
    for instance in &mut document.instances {
        stabilize_reference_indices_with_paths(&mut instance.properties, &paths, |index| {
            settings_ids.get(index).map(String::as_str)
        });
        stabilize_reference_indices_with_paths(&mut instance.attributes, &paths, |index| {
            settings_ids.get(index).map(String::as_str)
        });
    }
    let mut retained_parent_ids = Vec::new();
    let mut instances = Vec::with_capacity(document.instances.len() - removed.len());
    for (index, instance) in std::mem::take(&mut document.instances)
        .into_iter()
        .enumerate()
    {
        if !removed.contains(&index) {
            instances.push(instance);
            retained_parent_ids.push(parent_ids[index].clone());
        }
    }
    let indices_by_id = instances
        .iter()
        .enumerate()
        .map(|(index, instance)| (instance.settings_id.clone(), index))
        .collect::<HashMap<_, _>>();
    for (index, instance) in instances.iter_mut().enumerate() {
        instance.parent_index = retained_parent_ids[index]
            .as_deref()
            .and_then(|parent| indices_by_id.get(parent).copied());
        reindex_reference_indices(&mut instance.properties, &indices_by_id);
        reindex_reference_indices(&mut instance.attributes, &indices_by_id);
    }
    document.instances = instances;
    keep_stage_document(settings_path, document)?;
    Ok(was_there)
}

pub(super) fn adapter_target_script_path(
    loaded: &LoadedProject,
    stage: &Path,
    target: &[String],
) -> PathBuf {
    let extension = match loaded.project.script_extension {
        ScriptExtensionPolicy::Lua => "lua",
        ScriptExtensionPolicy::Preserve | ScriptExtensionPolicy::Luau => "luau",
    };
    let leaf = (target.last()).map_or("Adapter", |leaf| name_and_row(leaf).0);
    let parent = target_fs_path(stage, &target[..target.len().saturating_sub(1)]);
    let ending = format!("{}.{extension}", loaded.project.export_naming.module_suffix);
    match loaded.shares_with_rojo() {
        true => {
            let naming = project_script_naming(&loaded.project);
            parent.join(twins::script_place(&naming, leaf, &ending, false))
        }
        false => parent.join(format!("{leaf}{ending}")),
    }
}

pub(super) fn target_segments(target: &ProjectTarget) -> Result<Vec<String>> {
    validate_instance_target(target, "target")?;
    Ok(target.segments())
}

fn target_fs_path(root: &Path, target: &[String]) -> PathBuf {
    target.iter().fold(root.to_path_buf(), |path, segment| {
        path.join(name_and_row(segment).0)
    })
}

pub(super) fn normalize_sync_middleware(value: &str) -> String {
    let normalized = value.trim().to_ascii_lowercase();
    match normalized.replace(['-', '_'], "").as_str() {
        "modulescript" | "module" => "modulescript".to_string(),
        "serverscript" | "server" | "script" => "serverscript".to_string(),
        "clientscript" | "client" | "localscript" => "clientscript".to_string(),
        "pluginscript" | "plugin" => "pluginscript".to_string(),
        "modeljson" => "model-json".to_string(),
        "nestedproject" | "project" => "nested-project".to_string(),
        _ => normalized,
    }
}

pub(super) fn validate_sync_middleware(value: &str) -> Result<()> {
    let normalized = normalize_sync_middleware(value);
    if !matches!(
        normalized.as_str(),
        "ignore" | "modulescript" | "serverscript" | "clientscript" | "pluginscript"
    ) && AdapterFormat::parse(&normalized).is_none()
    {
        bail!("Unsupported sync middleware '{value}'");
    }
    Ok(())
}

/// Whether `rule` is for a file, `path` within its source and `file` within
/// the project. A glob that begins with a folder may name either.
pub(super) fn sync_rule_matches(rule: &SyncRule, path: &Path, file: &Path) -> Result<bool> {
    let matches = |glob: &str| -> Result<bool> {
        let matcher = compile_glob(glob)?;
        let names_a_folder = glob.contains('/') && !glob.starts_with("**/");
        Ok(matcher.is_match(path) || names_a_folder && matcher.is_match(file))
    };
    if !matches(&rule.pattern)? {
        return Ok(false);
    }
    Ok(match rule.exclude.as_deref() {
        Some(exclude) => !matches(exclude)?,
        None => true,
    })
}

pub(super) fn owned_filter_candidate(
    instance: &SettingsBytecodeInstance,
    path: String,
) -> OwnedFilterCandidate {
    let tags = super::json_string_array(instance.properties.get("Tags"))
        .unwrap_or_default()
        .into_iter()
        .collect();
    OwnedFilterCandidate {
        id: instance.settings_id.clone(),
        path,
        name: instance.name.clone(),
        class: instance.class_name.clone(),
        tags,
        attributes: instance.attributes.keys().cloned().collect(),
        properties: instance.properties.keys().cloned().collect(),
    }
}

pub(super) fn filter_allows_candidate_pair(
    rules: &[FilterRule],
    direction: FilterDirection,
    current: &OwnedFilterCandidate,
    baseline: Option<&OwnedFilterCandidate>,
    scope: FilterScope<'_>,
) -> Result<bool> {
    if !filter_allows_scope(rules, direction, &current.borrowed(), scope)? {
        return Ok(false);
    }
    baseline
        .map(|baseline| filter_allows_scope(rules, direction, &baseline.borrowed(), scope))
        .transpose()
        .map(|allowed| allowed.unwrap_or(true))
}

/// The rule for a file of the source tree: of several that match, the last.
pub(super) fn matching_sync_rule<'a>(
    loaded: &'a LoadedProject,
    path: &Path,
    file: &Path,
) -> Result<Option<&'a SyncRule>> {
    let file = file.strip_prefix(&loaded.root).unwrap_or(file);
    for rule in loaded.project.sync_rules.iter().rev() {
        if sync_rule_matches(rule, path, file)? {
            return Ok(Some(rule));
        }
    }
    Ok(None)
}

/// The rule by which a file that the tree names becomes an instance.
pub(super) fn rule_of_named_file<'a>(
    loaded: &'a LoadedProject,
    file: &Path,
) -> Result<Option<&'a SyncRule>> {
    let relative = file.strip_prefix(&loaded.root).unwrap_or(file);
    let rule = matching_sync_rule(loaded, relative, file)?;
    Ok(rule.filter(|rule| makes_an_instance(rule)))
}

/// Whether the files of a rule become instances.
pub(super) fn makes_an_instance(rule: &SyncRule) -> bool {
    normalize_sync_middleware(&rule.middleware) != "ignore"
}

/// The name of the instance a rule makes of the file `source`, whose path
/// the rule matched is `path`.
pub(super) fn sync_rule_instance_name(
    rule: &SyncRule,
    path: &Path,
    source: &Path,
) -> Result<String> {
    if normalize_sync_middleware(&rule.middleware) == "nested-project" {
        return Ok(nested_project_name(&load_nested_project(source)?));
    }
    let file_name = path
        .file_name()
        .and_then(OsStr::to_str)
        .with_context(|| format!("{} has no UTF-8 file name", path.display()))?;
    let name = if let Some(suffix) = rule.suffix.as_deref() {
        file_name.strip_suffix(suffix).with_context(|| {
            format!(
                "{} matches '{}' but doesn't end with configured suffix '{}'",
                path.display(),
                rule.pattern,
                suffix
            )
        })?
    } else {
        path.file_stem()
            .and_then(OsStr::to_str)
            .with_context(|| format!("{} has no UTF-8 file stem", path.display()))?
    };
    if name.is_empty() {
        bail!(
            "Sync rule '{}' produces an empty instance name",
            rule.pattern
        );
    }
    Ok(name.to_string())
}

pub(super) fn ignore_glob_pattern(raw: &str) -> Result<&str> {
    let pattern = raw
        .strip_prefix("\\!")
        .or_else(|| raw.strip_prefix('!'))
        .unwrap_or(raw);
    if pattern.is_empty() {
        bail!("Ignore glob cannot be empty");
    }
    Ok(pattern)
}

pub(super) fn path_is_ignored(loaded: &LoadedProject, path: &Path) -> Result<bool> {
    let relative = path.strip_prefix(&loaded.root).unwrap_or(path);
    if relative.components().any(|component| {
        matches!(component, Component::Normal(name) if name == ".git" || name == ".renium")
    }) {
        return Ok(true);
    }
    let mut ignored = false;
    for raw in &loaded.project.glob_ignore_paths {
        let escaped = raw.starts_with("\\!");
        let negated = raw.starts_with('!') && !escaped;
        if compile_glob(ignore_glob_pattern(raw)?)?.is_match(relative) {
            ignored = !negated;
        }
    }
    Ok(ignored)
}

/// Whether the script file at `path`, in the `folder` of a source, becomes
/// what its name says: the project neither ignores it nor has a rule for it.
pub(crate) fn goes_by_its_name(loaded: &LoadedProject, folder: &Path, path: &Path) -> Result<bool> {
    let below = path.strip_prefix(folder).unwrap_or(path);
    Ok(!path_is_ignored(loaded, path)? && matching_sync_rule(loaded, below, path)?.is_none())
}

pub(super) fn is_metadata_sidecar(path: &Path) -> bool {
    path.file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| metadata_sidecar_stem(name).is_some())
}

/// Whether a sidecar describes the folder it stands in.
pub(crate) fn names_its_folder(sidecar: &Path) -> bool {
    let name = sidecar.file_name().and_then(OsStr::to_str);
    name.and_then(metadata_sidecar_stem) == Some("init")
}

/// The class that the text of a sidecar gives its instance.
pub(crate) fn class_in_sidecar(text: &[u8]) -> Option<String> {
    let given = super::parse_jsonc_value(std::str::from_utf8(text).ok()?).ok()?;
    Some(given.get("className")?.as_str()?.to_owned())
}

fn metadata_sidecar_stem(name: &str) -> Option<&str> {
    [".meta.jsonc", ".meta.json"].iter().find_map(|suffix| {
        name.get(name.len().checked_sub(suffix.len())?..)
            .filter(|tail| tail.eq_ignore_ascii_case(suffix))
            .map(|_| &name[..name.len() - suffix.len()])
    })
}

/// The id of an instance of `class` that a file makes at `identity`. A text or
/// a table has the same one when a module of its name comes beside it.
fn made_id(identity: &str, class: &str) -> String {
    match class {
        "StringValue" | "LocalizationTable" => {
            projection_settings_id("instance", &format!("{identity}/{class}"))
        }
        _ => projection_settings_id("instance", identity),
    }
}

pub(super) fn projection_settings_id(kind: &str, value: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(kind.as_bytes());
    digest.update([0]);
    digest.update(value.as_bytes());
    format!("projection:{}", hex(&digest.finalize()))
}

/// Copies one file into the stage; one deleted since its folder was listed is
/// left out.
fn copy_source_file(source: &Path, target: &Path) -> Result<()> {
    retry_denied(|| unless_gone(crate::system::files::copy_over(source, target, false)))
        .with_context(|| format!("Failed to read {}", source.display()))?;
    Ok(())
}

/// The outcome of staging a file that makes or describes an instance; one
/// deleted since its folder was listed is left out.
fn staged_unless_gone(source: &Path, staged: Result<()>) -> Result<()> {
    staged.or_else(|error| if source.exists() { Err(error) } else { Ok(()) })
}

/// What stands in a folder of sources, each kind in the order of the paths.
struct Standing<'a> {
    folders: &'a [PathBuf],
    files: Vec<&'a PathBuf>,
    links: Vec<&'a PathBuf>,
}

/// Copies the files of a source folder into the stage as `target`, merges its
/// store and applies the files that describe instances, whose values count
/// over those of the store.
fn stage_source_directory(
    loaded: &LoadedProject,
    stage: &Path,
    source: &Path,
    target: &[String],
    owns_source: bool,
) -> Result<()> {
    if let Some(nested) = folder_project(loaded, source)? {
        stage_nested_project_at_target(&nested, stage, target)?;
        let project = (source.to_path_buf(), target.to_vec());
        note_stage(|record| record.folder_projects.push(project));
        return merge_source_store(stage, source, target, None);
    }
    let destination = target_fs_path(stage, target);
    if !owns_source {
        crate::project::storage::copy_stores_to_stage(source, &destination)?;
    }
    reach(&destination, |folder| fs::create_dir_all(folder))?;
    if !source.is_dir() {
        return merge_source_store(stage, source, target, None);
    }
    let source = absolute_path(source);
    let listing = Listing::anew(&source);
    let standing = Standing {
        files: listing.all_under(&source)?.iter().collect(),
        folders: listing.folders_under(&source),
        links: listing.links_under(&source).iter().collect(),
    };
    let mut claims = Claims::below(loaded, &source, owns_source);
    if !loaded.keeps_sources_apart() {
        claims.owners = Arc::default();
    }
    stage_standing(loaded, stage, &claims, target, standing)
}

/// `held` is what that store is known to hold.
fn merge_source_store(
    stage: &Path,
    source: &Path,
    target: &[String],
    held: Option<SettingsBytecode>,
) -> Result<()> {
    let store = service_settings_path(source);
    if target.is_empty() || held.is_none() && !store.is_file() {
        return Ok(());
    }
    merge_settings_document_at_target(stage, target, &store, held)
}

/// The source root of a project, whose folders are its services.
struct SourceRoot {
    folder: PathBuf,
    level: Listing,
    /// The service that each file beside the folders describes or makes.
    files: Vec<(PathBuf, Option<String>)>,
}

impl SourceRoot {
    fn of(loaded: &LoadedProject) -> Result<Self> {
        let folder = absolute_path(&loaded.root.join(&loaded.project.source_root));
        let level = Listing::level(&folder)?;
        let files = (level.under(&folder).iter())
            .map(|file| Ok((file.clone(), service_of_root_file(loaded, file)?)))
            .collect::<Result<_>>()?;
        Ok(Self {
            folder,
            level,
            files,
        })
    }

    /// Copies what belongs to `service` into the stage, where its store is.
    fn stage(&self, loaded: &LoadedProject, stage: &Path, service: &str) -> Result<()> {
        let folder = self.folder.join(service);
        let listing =
            match self.level.lists(&folder) && crate::project::storage::holds_service(&folder) {
                true => Listing::anew(&folder),
                false => Listing::default(),
            };
        let beside = (self.files.iter()).filter(|(_, of)| of.as_deref() == Some(service));
        let links = self.level.links_under(&self.folder).iter();
        let standing = Standing {
            folders: listing.folders_under(&folder),
            files: (beside.map(|(file, _)| file))
                .chain(listing.all_under(&folder)?)
                .collect(),
            links: links.chain(listing.links_under(&folder)).collect(),
        };
        let claims = Claims::below(loaded, &self.folder, false);
        stage_standing(loaded, stage, &claims, &[], standing)
    }
}

/// Takes the `init` files that are not the script of their folder out of those
/// `copied` and those `left` in the stage.
fn leave_one_init_file(copied: &mut Vec<(&PathBuf, PathBuf)>, left: &[PathBuf]) -> Result<()> {
    let staged = copied.iter().map(|(_, staged)| staged).chain(left);
    let others = init_files_beside(staged);
    copied.retain(|(_, staged)| !others.contains(staged));
    for staged in left.iter().filter(|staged| others.contains(*staged)) {
        lent::take_back(staged);
        reach(staged, |staged| unless_gone(fs::remove_file(staged)))?;
    }
    Ok(())
}

/// Copies what stands in the source of `claims` into the stage as `target`,
/// or as the stage itself where that is empty.
fn stage_standing(
    loaded: &LoadedProject,
    stage: &Path,
    claims: &Claims,
    target: &[String],
    standing: Standing,
) -> Result<()> {
    let source = claims.source.as_path();
    let destination = target_fs_path(stage, target);
    let sorting = crate::app::profile::span("source files sorted");
    let nests = maps_folder_projects(loaded)?;
    let mut folder_projects = Vec::new();
    let is_project = |file: &&&PathBuf| file.file_name().is_some_and(is_default_project);
    let projects = standing.files.iter().filter(is_project);
    let projects = projects.filter_map(|file| file.parent());
    let projects = projects.collect::<HashSet<_>>();
    let mut made = HashSet::new();
    // The folders whose files another owner or project of theirs takes.
    let mut passed = HashSet::new();
    if claims.hold(source, false) {
        passed.insert(source);
    }
    let is_passed = |passed: &HashSet<&Path>, path: &Path| {
        !passed.is_empty() && (path.parent()).is_some_and(|above| passed.contains(above))
    };
    for folder in standing.folders {
        if is_passed(&passed, folder) || folder != source && claims.hold(folder, false) {
            passed.insert(folder);
            continue;
        }
        if folder == source || folder_is_ignored(loaded, folder)? {
            continue;
        }
        let staged = destination.join(folder.strip_prefix(source)?);
        if nests
            && projects.contains(folder.as_path())
            && let Some(nested) = folder_project(loaded, folder)?
        {
            passed.insert(folder);
            folder_projects.push((staged.with_file_name(nested_project_name(&nested)), nested));
            continue;
        }
        made.insert(staged);
    }
    for link in standing.links {
        if !is_passed(&passed, link)
            && !claims.hold(link, true)
            && !path_is_ignored(loaded, link)?
            && let Some(refusal) = link_refusal(link)
        {
            bail!(refusal);
        }
    }
    let own = loaded.own_files().into_iter();
    let own = own
        .map(|file| projection_path_key(&file))
        .collect::<Vec<_>>();
    let is_named_so = |name: &OsStr| {
        let mut names = own.iter().filter_map(|file| file.rsplit('/').next());
        names.any(|own| name.eq_ignore_ascii_case(own))
    };
    let is_apart = note_stage(|record| record.apart) == Some(true);
    let (mut copied, mut transformed, mut sidecars) = (Vec::new(), Vec::new(), Vec::new());
    let mut left = Vec::new();
    for file in standing.files {
        let is_project = file.file_name().is_some_and(is_named_so)
            && own.iter().any(|own| claims.key(file, false) == **own);
        if is_project
            || is_passed(&passed, file)
            || claims.hold(file, false)
            || path_is_ignored(loaded, file)?
        {
            continue;
        }
        let relative = file.strip_prefix(source)?;
        let staged = destination.join(relative);
        if is_metadata_sidecar(file) {
            sidecars.push((file, staged));
        } else if let Some(rule) = matching_sync_rule(loaded, relative, file)? {
            transformed.push((file, relative, staged, rule));
        } else {
            if note_stage(|record| record.standing.contains(&staged)) == Some(true) {
                left.push(staged);
                continue;
            }
            if let Some(folder) = staged.parent().filter(|folder| !made.contains(*folder)) {
                made.insert(folder.to_path_buf());
            }
            copied.push((file, staged));
        }
    }
    if is_apart {
        leave_one_init_file(&mut copied, &left)?;
    }
    let is_plain = transformed.is_empty() && sidecars.is_empty() && folder_projects.is_empty();
    let (counts, data) = match is_apart && !is_plain {
        true => {
            let scripts = copied.iter().map(|(_, staged)| staged).chain(&left);
            let described = sidecars.iter().map(|(_, staged)| staged);
            let made_by = (&transformed[..], described, &folder_projects[..]);
            count_names(&destination, made_by, &made, scripts)?
        }
        false => Default::default(),
    };
    drop(sorting);
    let copying = crate::app::profile::span("source files copied");
    create_folders(&made)?;
    if is_lending() {
        let is_script = |(_, staged): &(&PathBuf, PathBuf)| is_script_file(staged);
        let scripts = copied.extract_if(.., |copy| is_script(copy));
        lent::lend(scripts.map(|(file, staged)| (file.clone(), staged)));
    }
    let copied = copied.par_iter().with_min_len(FILES_PER_TASK);
    copied.try_for_each(|(file, staged)| copy_source_file(file, staged))?;
    drop(copying);
    let _describing = crate::app::profile::span("described files staged");
    let mut places = None;
    let mut store = None;
    let is_beside_others = target.iter().any(|name| name_and_row(name).1.is_some());
    if counts.values().any(|count| *count > 1)
        || is_apart && !is_plain && is_beside_others
        || stands_for_others(stage, (source, target), &data, &mut store)?
        || is_apart
            && are_held_several_times(stage, (source, target), &folder_projects, &mut store)?
    {
        let place = counts.keys().next().unwrap_or(&destination);
        let service = &stage_target(stage, place)?[0];
        let is_beside_files = |place: &PathBuf| {
            counts.get(place).is_some_and(|count| *count > 1) && !made.contains(place)
        };
        let projects = projects_with_folders(&folder_projects, &transformed, is_beside_files)?;
        // Rojo builds what a folder is before the scripts of its name.
        let first = projects.iter().filter(|(_, is_last)| !**is_last);
        first
            .into_iter()
            .try_for_each(|(place, _)| make_folder(place))?;
        merge_source_store(stage, source, target, store.take())?;
        let below = (!target.is_empty()).then_some(target);
        let rest = (counts, projects);
        places = Some(SharedPlaces::of(stage, service, below, rest)?);
    }
    for (file, relative, staged, rule) in transformed {
        let staged = stage_sync_rule(loaded, stage, (file, relative, &staged), rule, &mut places);
        staged_unless_gone(file, staged)?;
    }
    let mut alone = Vec::new();
    if places.is_none() {
        let targets = folder_projects.iter();
        let targets = targets.map(|(staged, _)| stage_target(stage, staged));
        alone = with_rows_there(stage, targets.collect::<Result<_>>()?)?;
    }
    let mut alone = alone.into_iter();
    for (staged, nested) in folder_projects {
        let target = match (&mut places, alone.next()) {
            (None, Some((target, is_there))) => {
                stage_nested_project(&nested, stage, &target, !is_there)?;
                target
            }
            (Some(places), _) => places.stage_project(stage, &staged, &nested)?,
            (None, None) => bail!("A project in a folder has no target"),
        };
        if target.iter().any(|name| name_and_row(name).1.is_some()) {
            note_stage(|record| {
                (record.projects).push((nested.path.clone(), target.clone()));
            });
        }
        note_stage(|record| record.folder_projects.push((nested.root, target)));
    }
    if places.is_none() {
        refresh_described(stage, target, sidecars.iter().map(|(_, staged)| staged))?;
        merge_source_store(stage, source, target, store)?;
    }
    for (file, staged) in sidecars {
        let applied = apply_metadata_sidecar(loaded, stage, file, &staged, places.as_ref());
        staged_unless_gone(file, applied)?;
    }
    Ok(())
}

/// Gives the scripts beside the metadata files at `places` below `target` their
/// rows, or of whole services where that is empty.
fn refresh_described<'a>(
    stage: &Path,
    target: &[String],
    mut places: impl Iterator<Item = &'a PathBuf>,
) -> Result<()> {
    if !target.is_empty() {
        if places.next().is_some() {
            refresh_stage_rows_below(stage, target)?;
        }
        return Ok(());
    }
    let mut described = BTreeSet::new();
    for staged in places {
        described.extend(stage_target(stage, staged)?.into_iter().next());
    }
    for service in described.iter().map(|service| stage.join(service)) {
        if service.is_dir() {
            refresh_stage_service_settings(&service)?;
        }
    }
    Ok(())
}

/// The `init` files of folders that have another which is their script.
fn init_files_beside<'a>(files: impl Iterator<Item = &'a PathBuf>) -> HashSet<PathBuf> {
    let mut own = HashMap::new();
    let mut others = HashSet::new();
    let is_init = |file: &&PathBuf| {
        let name = file.file_name().and_then(OsStr::to_str);
        name.is_some_and(|name| name.starts_with("init.")) && is_script_file(file)
    };
    for file in files.filter(is_init) {
        let Some(folder) = file.parent() else {
            continue;
        };
        match own.entry(folder) {
            Entry::Vacant(first) => drop(first.insert(file)),
            Entry::Occupied(mut first) => {
                let naming = super::cached_script_naming(folder);
                let order = |file| twins::init_order(&naming, file);
                let other = match order(file) < order(first.get()) {
                    true => first.insert(file),
                    false => file,
                };
                others.insert(other.clone());
            }
        }
    }
    others
}

/// A file that a sync rule takes, from the source and in the stage.
type RuledFile<'a> = (&'a PathBuf, &'a Path, PathBuf, &'a SyncRule);

/// Whether several instances of a store have the name of one of the `projects`.
/// `store` takes that of `source`, once it is read.
fn are_held_several_times(
    stage: &Path,
    (source, target): (&Path, &[String]),
    projects: &[(PathBuf, LoadedProject)],
    store: &mut Option<SettingsBytecode>,
) -> Result<bool> {
    let mut targets = BTreeMap::<_, Vec<_>>::new();
    for (place, _) in projects {
        let target = stage_target(stage, place)?;
        targets.entry(target[0].clone()).or_default().push(target);
    }
    let are_several = |document: &SettingsBytecode, targets: &[Vec<String>]| {
        let held = Lookup::new(document);
        (targets.iter()).any(|target| held.alike(target, None).len() > 1)
    };
    let own = service_settings_path(source);
    for (service, mut targets) in targets {
        if target.is_empty() {
            let settings = service_settings_path(&stage.join(service));
            if let Some(document) = take_stage_document(&settings)? {
                let found = are_several(&document, &targets);
                keep_stage_document(settings, document)?;
                if found {
                    return Ok(true);
                }
            }
        } else if store.is_some() || own.is_file() {
            let document = store.take().map_or_else(|| read_project_store(&own), Ok)?;
            let mut rows = document.instances.iter();
            if let Some(root) = rows.find(|row| row.parent_index.is_none()) {
                // The root may have another name there.
                for place in &mut targets {
                    place.splice(..target.len(), [root.name.clone()]);
                }
            }
            let found = are_several(&document, &targets);
            *store = Some(document);
            return Ok(found);
        }
    }
    Ok(false)
}

/// The places of the projects among these that make a folder of the stage
/// theirs, which one of a data or model file does not, each with whether it is
/// the last of its name: an edit goes by the name of its folder, so it does not
/// see one with another name among the files that it `is_beside`.
fn projects_with_folders(
    folders: &[(PathBuf, LoadedProject)],
    files: &[RuledFile<'_>],
    is_beside: impl Fn(&PathBuf) -> bool,
) -> Result<HashMap<PathBuf, bool>> {
    let folders = folders.iter();
    let folders = folders.filter(|(_, nested)| data_behind(nested).is_none());
    let mut places = folders
        .map(|(place, nested)| {
            let is_named_so = place.file_name() == nested.root.file_name();
            (place.clone(), !is_named_so && is_beside(place))
        })
        .collect::<HashMap<_, _>>();
    for (file, relative, staged, rule) in files {
        if normalize_sync_middleware(&rule.middleware) == "nested-project"
            && data_behind(&load_nested_project(file)?).is_none()
        {
            let place = staged.with_file_name(sync_rule_instance_name(rule, relative, file)?);
            let is_last = is_beside(&place);
            places.entry(place).or_insert(is_last);
        }
    }
    Ok(places)
}

/// What the file is that a project of its own maps, where it is no script.
fn data_behind(nested: &LoadedProject) -> Option<AdapterFormat> {
    let source = nested.root.join(&nested.project.source_root);
    format_of_file(&source).filter(|_| source.is_file())
}

/// How many files and folders of the stage make an instance at the places that
/// the data files, the metadata files with those `described` and the folders
/// that are `projects` of their own say it of, and at those above them, and
/// which of these are the ones of data files.
fn count_names<'a>(
    destination: &Path,
    (transformed, described, projects): (
        &[RuledFile<'_>],
        impl Iterator<Item = &'a PathBuf>,
        &[(PathBuf, LoadedProject)],
    ),
    folders: &HashSet<PathBuf>,
    scripts: impl Iterator<Item = &'a PathBuf>,
) -> Result<(HashMap<PathBuf, usize>, HashSet<PathBuf>)> {
    let (mut counts, mut beside, mut data) = (HashMap::new(), HashSet::new(), HashSet::new());
    for (file, relative, staged, rule) in transformed {
        if !makes_an_instance(rule) {
            continue;
        }
        let folder = staged.parent().unwrap_or(destination);
        let name = sync_rule_instance_name(rule, relative, file)?;
        if name != "init" {
            let place = folder.join(name);
            data.insert(place.clone());
            *counts.entry(place).or_default() += 1;
        }
        note_above(&mut counts, destination, folder);
    }
    for staged in described {
        let folder = staged.parent().unwrap_or(destination);
        let naming = super::cached_script_naming(folder);
        let stem = (staged.file_name().and_then(OsStr::to_str)).and_then(metadata_sidecar_stem);
        if let Some(stem) = stem.filter(|stem| *stem != "init") {
            let place = folder.join(name_of_metadata(stem, &naming));
            counts.entry(place.clone()).or_default();
            beside.insert(place);
        }
        note_above(&mut counts, destination, folder);
    }
    for (place, _) in projects {
        *counts.entry(place.clone()).or_default() += 1;
        note_above(&mut counts, destination, place.parent().unwrap_or(place));
    }
    if counts.is_empty() {
        return Ok((counts, data));
    }
    for folder in folders {
        // A metadata file beside a folder is not the folder's.
        if let Some(count) = counts.get_mut(folder) {
            *count += 1 + usize::from(beside.contains(folder));
        }
    }
    let within = (counts.keys())
        .filter_map(|place| Some(place.parent()?.to_path_buf()))
        .collect::<HashSet<_>>();
    for script in scripts {
        let Some(folder) = script.parent().filter(|folder| within.contains(*folder)) else {
            continue;
        };
        let naming = super::cached_script_naming(folder);
        let name = (script.file_name().and_then(OsStr::to_str))
            .and_then(|name| infer_source_script(name, &naming))
            .and_then(|(_, name, _)| name);
        if let Some(count) = name.and_then(|name| counts.get_mut(&folder.join(name))) {
            *count += 1;
        }
    }
    Ok((counts, data))
}

fn note_above(counts: &mut HashMap<PathBuf, usize>, destination: &Path, folder: &Path) {
    let above = folder.ancestors();
    for folder in above.take_while(|folder| *folder != destination) {
        counts.entry(folder.to_path_buf()).or_default();
    }
}

/// Whether one of the `data` files stands where the project has a script or a
/// folder that lost its files. `store` takes that of `source`, once it is read.
fn stands_for_others(
    stage: &Path,
    (source, target): (&Path, &[String]),
    data: &HashSet<PathBuf>,
    store: &mut Option<SettingsBytecode>,
) -> Result<bool> {
    let mut services = BTreeSet::new();
    let mut names = HashMap::<_, Vec<_>>::new();
    for place in data {
        let mut way = stage_target(stage, place)?;
        let (Some(name), above) = (way.pop(), way.pop()) else {
            continue;
        };
        services.insert(way.into_iter().next().or(above.clone()));
        names.entry(name).or_default().push(above);
    }
    let holds = |document: &SettingsBytecode| {
        (document.instances.iter()).any(|row| {
            let Some(above) = names.get(&row.name).filter(|_| is_of_files(row)) else {
                return false;
            };
            let parent = row.parent_index.map(|parent| &document.instances[parent]);
            // The root of the store of a mapped folder may have another name.
            parent.is_some_and(|parent| {
                parent.parent_index.is_none() || above.contains(&Some(parent.name.clone()))
            })
        })
    };
    for service in services.into_iter().flatten() {
        let settings = service_settings_path(&stage.join(service));
        if let Some(document) = take_stage_document(&settings)? {
            let found = holds(&document);
            keep_stage_document(settings, document)?;
            if found {
                return Ok(true);
            }
        }
    }
    let own = service_settings_path(source);
    if !names.is_empty() && !target.is_empty() && own.is_file() {
        *store = Some(read_project_store(&own)?);
    }
    Ok(store.as_ref().is_some_and(holds))
}

/// Whether the instance may be one that a script file or a folder made.
pub(super) fn is_of_files(row: &SettingsBytecodeInstance) -> bool {
    row.class_name == "Folder" || is_lua_source_class(&row.class_name)
}

/// Where the files and folders of a staged folder have their instances, some of
/// which share a name.
struct SharedPlaces {
    counts: HashMap<PathBuf, usize>,
    /// The target of each folder.
    folders: HashMap<PathBuf, Vec<String>>,
    /// Those of the files beside them, by their folder and name.
    alone: HashMap<PathBuf, Vec<Vec<String>>>,
    /// Those of `projects_with_folders`.
    projects: HashMap<PathBuf, bool>,
}

impl SharedPlaces {
    /// Gives the files that stand in the stage their rows first, as `below` says.
    fn of(
        stage: &Path,
        service: &str,
        below: Option<&[String]>,
        (counts, projects): (HashMap<PathBuf, usize>, HashMap<PathBuf, bool>),
    ) -> Result<Self> {
        let folder = stage.join(service);
        if projects.values().any(|is_last| *is_last) {
            stage_rows(&folder, service, below)?;
            for (place, _) in projects.iter().filter(|(_, is_last)| **is_last) {
                make_folder(place)?;
                // It would be the first where it stands the next time.
                note_made(stage, place);
            }
        }
        let (rows, (made, files)) = stage_rows(&folder, service, below)?;
        let document = take_service_document(stage, service)?;
        let mut held = HashMap::<_, usize>::new();
        for row in &document.instances {
            *held
                .entry((row.parent_index, row.name.as_str()))
                .or_default() += 1;
        }
        let mut places = Vec::<(PathBuf, Vec<String>)>::with_capacity(rows.len());
        let (mut folders, mut alone) = (HashMap::new(), HashMap::<_, Vec<_>>::new());
        for (at, file) in files.into_iter().enumerate() {
            let (named, row) = (&made.instances[at], &document.instances[rows[at]]);
            let (mut place, mut target) = match named.parent_index {
                Some(above) => places[above].clone(),
                None => (stage.to_path_buf(), Vec::new()),
            };
            place.push(&named.name);
            let is_shared = held[&(row.parent_index, row.name.as_str())] > 1
                || counts.get(&place).is_some_and(|count| *count > 1);
            target.push(match is_shared {
                true => with_row(&row.name, &row.settings_id),
                false => row.name.clone(),
            });
            let is_own = |file: &PathBuf| file.parent() == place.parent();
            match file.filter(is_own) {
                Some(_) => alone.entry(place.clone()).or_default().push(target.clone()),
                None => drop(folders.insert(place.clone(), target.clone())),
            }
            places.push((place, target));
        }
        keep_stage_document(service_settings_path(&folder), document)?;
        Ok(Self {
            counts,
            folders,
            alone,
            projects,
        })
    }

    fn folder(&self, stage: &Path, folder: &Path) -> Result<Vec<String>> {
        match self.folders.get(folder) {
            Some(target) => Ok(target.clone()),
            None => stage_target(stage, folder),
        }
    }

    /// Stages the folder that is the project `nested` and gives its target.
    fn stage_project(
        &mut self,
        stage: &Path,
        staged: &Path,
        nested: &LoadedProject,
    ) -> Result<Vec<String>> {
        let work = |target: &[String]| stage_nested_project_at_target(nested, stage, target);
        let (Some(folder), Some(name)) = (staged.parent(), staged.file_name()) else {
            bail!("{} has no name", staged.display());
        };
        let name = name.to_string_lossy().into_owned();
        if let Some(target) = self.of_project(staged) {
            work(&target)?;
            return Ok(target);
        }
        let class = data_behind(nested).map_or("Folder", class_of_data);
        self.stage_data(stage, (folder, name, &nested.path), (true, class), work)
    }

    /// The target of the project that has the folder at `place`.
    fn of_project(&self, place: &Path) -> Option<Vec<String>> {
        let folder = self.projects.contains_key(place);
        folder.then(|| self.folders.get(place).cloned()).flatten()
    }

    /// Stages the data file at `source` with `work` as an instance of its own
    /// and gives its target.
    fn stage_data(
        &mut self,
        stage: &Path,
        (folder, name, source): (&Path, String, &Path),
        (is_model, class): (bool, &str),
        work: impl FnOnce(&[String]) -> Result<()>,
    ) -> Result<Vec<String>> {
        let mut target = self.folder(stage, folder)?;
        let place = folder.join(&name);
        let service = (target.first()).map_or_else(|| name.clone(), Clone::clone);
        let namesakes = |target: &[String]| -> Result<Vec<(String, bool)>> {
            let document = take_service_document(stage, &service)?;
            let above = find_document_target_optional(&document, target)?;
            let rows = document.instances.iter();
            let rows = rows.filter(|row| row.parent_index == above && row.name == name);
            let rows = rows
                .map(|row| (row.settings_id.clone(), is_of_files(row)))
                .collect();
            keep_stage_document(service_settings_path(&stage.join(&service)), document)?;
            Ok(rows)
        };
        let before = match target.is_empty() {
            true => Vec::new(),
            false => namesakes(&target)?,
        };
        let is_shared = self.counts.get(&place).is_some_and(|count| *count > 1)
            || before.iter().any(|(_, is_of_files)| *is_of_files);
        if !is_shared {
            target.push(name);
            work(&target)?;
            self.note(place, &target, is_model);
            return Ok(target);
        }
        let names = names_of(&target).into_iter().chain([name.clone()]);
        let identity = names.map(|name| format!("{name}[1]")).collect::<Vec<_>>();
        let mut id = made_id(&identity.join("."), class);
        if before.iter().any(|(held, _)| *held == id) {
            let file = source.file_name().unwrap_or_default().to_string_lossy();
            id = projection_settings_id("instance", &format!("{}/{file}", identity.join(".")));
        }
        let above = target.clone();
        target.push(with_row(&name, &id));
        work(&target)?;
        // A model brings the id of its own.
        let own = (namesakes(&above)?.into_iter()).find(|row| !before.contains(row));
        if let Some((own, _)) = own.filter(|(own, _)| *own != id) {
            let now = with_row(&name, &own);
            note_stage(|record| {
                let made = record
                    .transforms
                    .iter_mut()
                    .filter(|made| made.target == target);
                made.for_each(|made| made.target[above.len()].clone_from(&now));
            });
            target[above.len()] = now;
        }
        self.note(place, &target, is_model);
        Ok(target)
    }

    /// Rojo reads no metadata file for a model or a project.
    fn note(&mut self, place: PathBuf, target: &[String], is_model: bool) {
        let targets = self.alone.entry(place).or_default();
        targets.extend(Some(target.to_vec()).filter(|_| !is_model));
    }
}

/// Whether the project ignores what stands in a folder: a pattern can say it
/// of the folder alone, with a slash at its end.
fn folder_is_ignored(loaded: &LoadedProject, folder: &Path) -> Result<bool> {
    if path_is_ignored(loaded, folder)? {
        return Ok(true);
    }
    if loaded.project.glob_ignore_paths.is_empty() {
        return Ok(false);
    }
    let relative = folder.strip_prefix(&loaded.root).unwrap_or(folder);
    let relative = relative.to_string_lossy().replace('\\', "/");
    let named = format!("{}/", relative.trim_end_matches('/'));
    path_is_ignored(loaded, Path::new(&named))
}

/// Makes folders, those of one depth together: each then finds the one it
/// stands in.
fn create_folders(folders: &HashSet<PathBuf>) -> Result<()> {
    let mut depths = BTreeMap::<usize, Vec<&PathBuf>>::new();
    for folder in folders {
        let depth = folder.components().count();
        depths.entry(depth).or_default().push(folder);
    }
    for folders in depths.into_values() {
        let folders = folders.par_iter().with_min_len(FILES_PER_TASK);
        folders.try_for_each(fs::create_dir_all)?;
    }
    Ok(())
}

/// What is not built, as no service holds it and nothing maps it: all that
/// stands directly in the source root, the folders beside it with the name of
/// a service and, where the project builds nothing else, the other scripts
/// beside it once a name among them says where Roblox runs it.
pub fn sources_without_a_service(loaded: &LoadedProject) -> Result<Vec<String>> {
    let source_root = absolute_path(&loaded.root.join(&loaded.project.source_root));
    let mut claims = projection_source_owner_paths(loaded);
    // What a library maps for itself is built too.
    let mapped = super::project_target_source_mappings(loaded, false)?;
    claims.extend(mapped.iter().map(|mapping| absolute_path(&mapping.source)));
    let usual = rojo_default_sync_rules();
    let mut left = Vec::new();
    let mut builds = !claims.is_empty();
    for folder in [&source_root, &absolute_path(&loaded.root)] {
        let beside = left.len();
        let in_source_root = *folder == source_root;
        if !folder.is_dir()
            || claims.iter().any(|claim| folder.starts_with(claim))
            || !in_source_root && folder.starts_with(&source_root)
        {
            continue;
        }
        let (mut told, mut services) = (false, false);
        for entry in reach(folder, |at| fs::read_dir(at))? {
            let path = entry?.path();
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let is_service = path.is_dir()
                && match in_source_root {
                    true => crate::project::storage::holds_service(&path),
                    false => crate::project::storage::names_a_service(&name),
                };
            builds |= is_service && in_source_root;
            let of_wally = ["Packages", "ServerPackages", "DevPackages"].contains(&&*name)
                && loaded.root.join("wally.toml").is_file();
            if name.starts_with('.')
                || !in_source_root && of_wally
                || path_is_ignored(loaded, &path)?
                || match in_source_root {
                    true => is_service,
                    // One with a source folder of its own is a project of its own.
                    false => {
                        source_root.starts_with(&path)
                            || builds && !is_service
                            || path.join(&loaded.project.source_root).is_dir()
                    }
                }
                || claims.iter().any(|claim| claim.starts_with(&path))
            {
                continue;
            }
            let has_sources = walkdir::WalkDir::new(&path)
                .into_iter()
                .flatten()
                .any(|entry| {
                    (crate::cli::syntax::is_luau_source(entry.path())
                        || in_source_root && usual_rule(&usual, entry.path()).is_some())
                        && !path_is_ignored(loaded, entry.path()).unwrap_or(false)
                });
            if has_sources {
                told |= in_source_root || is_service || named_place(&path).is_some();
                services |= is_service;
                left.push(path_slash(path.strip_prefix(&loaded.root).unwrap_or(&path)));
            }
        }
        if !told {
            left.truncate(beside);
        } else if services {
            let mut position = 0;
            left.retain(|name| {
                position += 1;
                position <= beside || crate::project::storage::names_a_service(name)
            });
        }
        builds |= !left.is_empty();
    }
    left.sort();
    Ok(left)
}

const SERVER_SIDE: &str = "ServerScriptService";
const CLIENT_SIDE: &str = "StarterPlayer.StarterPlayerScripts";
const BOTH_SIDES: &str = "ReplicatedStorage";

/// Where a file or folder belongs by its name alone.
fn named_place(path: &Path) -> Option<&'static str> {
    let name = path.file_name()?.to_str()?;
    if path.is_dir() {
        return match name.to_ascii_lowercase().as_str() {
            "server" => Some(SERVER_SIDE),
            "client" => Some(CLIENT_SIDE),
            "shared" | "common" => Some(BOTH_SIDES),
            _ => None,
        };
    }
    match infer_source_script(name, &ProjectScriptNaming::default())? {
        ("LocalScript", ..) | (_, _, Some("Client")) => Some(CLIENT_SIDE),
        ("Script", ..) => Some(SERVER_SIDE),
        _ => None,
    }
}

/// The path of the instance that `source` becomes: the place its name says,
/// else that of the scripts in it, else where both sides reach it.
fn usual_target(source: &Path) -> Option<Vec<String>> {
    let name = source.file_name()?.to_str()?;
    if source.is_dir() && crate::project::storage::names_a_service(name) {
        return Some(vec![name.to_string()]);
    }
    if container_class("StarterPlayer", name) != "Folder" {
        return Some(vec!["StarterPlayer".to_string(), name.to_string()]);
    }
    let within = || {
        let entries = walkdir::WalkDir::new(source).into_iter().flatten();
        let places = entries.filter_map(|entry| named_place(entry.path()));
        let places = places.collect::<BTreeSet<_>>();
        [SERVER_SIDE, CLIENT_SIDE]
            .into_iter()
            .find(|place| places.contains(place))
    };
    let place = named_place(source).or_else(within).unwrap_or(BOTH_SIDES);
    let name = match infer_source_script(name, &ProjectScriptNaming::default()) {
        Some((_, stem, _)) if source.is_file() => stem.unwrap_or_else(|| "init".to_string()),
        _ if source.is_file() => name.split('.').next()?.to_string(),
        _ if named_place(source).is_some() => {
            let (first, rest) = name.split_at_checked(1)?;
            first.to_ascii_uppercase() + rest
        }
        _ => name.to_string(),
    };
    Some(place.split('.').map(str::to_string).chain([name]).collect())
}

/// The part of a project tree that builds each of `sources`, and where in the
/// place it puts it. A second one of the same name is left out.
fn usual_tree(root: &Path, sources: &[String]) -> (Map<String, Value>, BTreeMap<String, String>) {
    let mut tree = Map::new();
    let mut placed = BTreeMap::new();
    for source in sources {
        let Some(target) = usual_target(&root.join(source)) else {
            continue;
        };
        let mut nodes = &mut tree;
        for name in &target {
            let node = nodes.entry(name.clone()).or_insert_with(|| json!({}));
            nodes = node.as_object_mut().expect("a tree node is an object");
        }
        if nodes.contains_key("$path") {
            continue;
        }
        nodes.insert("$path".to_string(), json!(source));
        placed.insert(source.clone(), target.join("."));
    }
    (tree, placed)
}

/// Writes into a new project file where its sources belong and which kinds of
/// files beside the scripts it builds. Returns what it placed where.
pub fn map_sources(loaded: &mut LoadedProject) -> Result<BTreeMap<String, String>> {
    if loaded.shares_with_rojo() {
        return Ok(BTreeMap::new());
    }
    let (tree, placed) = usual_tree(&loaded.root, &sources_without_a_service(loaded)?);
    loaded.project.tree = serde_json::from_value(Value::Object(tree))?;
    loaded.project.sync_rules = files_without_a_rule(loaded)?.1;
    if !placed.is_empty() || !loaded.project.sync_rules.is_empty() {
        let text = serde_json::to_string_pretty(&serde_json::to_value(&loaded.project)?)? + "\n";
        atomic_write_file(&loaded.path, text.as_bytes())?;
        list_again();
    }
    Ok(placed)
}

/// The rule among `usual` that would make an instance of the file `path`.
fn usual_rule<'a>(usual: &'a [SyncRule], path: &Path) -> Option<&'a SyncRule> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    usual
        .iter()
        .rfind(|rule| (rule.suffix.as_deref()).is_some_and(|suffix| name.ends_with(suffix)))
        .filter(|rule| rule.middleware != "nested-project" && !is_metadata_sidecar(path))
}

/// The data and model files that stand among the project's scripts and match
/// none of its sync rules, and the rules they lack.
fn files_without_a_rule(loaded: &LoadedProject) -> Result<(Vec<String>, Vec<SyncRule>)> {
    let usual = rojo_default_sync_rules();
    let source_root = absolute_path(&loaded.root.join(&loaded.project.source_root));
    let source_root_mapped = projection_source_owner_paths(loaded).contains(&source_root);
    let nested = maps_folder_projects(loaded)?;
    let mut left = Vec::new();
    let mut lacking = BTreeSet::new();
    for source in mapped_sources(loaded) {
        let holds_services = source == source_root && !source_root_mapped;
        let claims = Claims::below(loaded, &source, true);
        let entries = walkdir::WalkDir::new(&source)
            .into_iter()
            .filter_entry(|entry| {
                let path = entry.path();
                let wanted = match entry.file_type().is_dir() {
                    true => {
                        !(entry.file_name().to_string_lossy().starts_with('.')
                            || nested && default_project_in(path).is_some())
                    }
                    false => usual_rule(&usual, path).is_some(),
                };
                let in_no_service = holds_services
                    && entry.depth() == 1
                    && !crate::project::storage::holds_service(path);
                let is_claimed = || claims.hold(path, entry.path_is_symlink());
                entry.depth() == 0 || wanted && !in_no_service && !is_claimed()
            });
        for entry in entries.flatten() {
            let path = entry.path();
            if !entry.file_type().is_file() || path_is_ignored(loaded, path)? {
                continue;
            }
            let relative = source_owner_relative_path(loaded, path).unwrap_or_default();
            let ruled = matching_sync_rule(loaded, &relative, path)?.is_some();
            if let Some(rule) = usual_rule(&usual, path).filter(|_| !ruled) {
                let path = path_slash(path.strip_prefix(&loaded.root).unwrap_or(path));
                left.push(path);
                lacking.insert(rule.pattern.clone());
            }
        }
    }
    left.sort();
    let mut rules = usual;
    rules.retain(|rule| lacking.contains(&rule.pattern));
    Ok((left, rules))
}

/// Says which sources are not built and how to place them.
pub fn unbuilt_sources_note(
    loaded: &LoadedProject,
    stage: &ProjectionStage,
) -> Result<Option<String>> {
    let notes = [
        orphans_note(loaded, stage),
        folders_note(loaded)?,
        files_note(loaded)?,
    ];
    let notes = notes.into_iter().flatten().collect::<Vec<_>>();
    Ok((!notes.is_empty()).then(|| notes.join("\n")))
}

fn orphans_note(loaded: &LoadedProject, stage: &ProjectionStage) -> Option<String> {
    let orphans = stage
        .orphans()
        .map(|path| exact_path_key(path.strip_prefix(&loaded.root).unwrap_or(path)))
        .collect::<Vec<_>>();
    let other_way = match loaded.shares_with_rojo() {
        true => "",
        false => ", or set $className in the file to create one",
    };
    (!orphans.is_empty()).then(|| {
        format!(
            "No instance has the name of {}; add it beside the file{other_way}.",
            few(&orphans)
        )
    })
}

fn files_note(loaded: &LoadedProject) -> Result<Option<String>> {
    let (files, rules) = files_without_a_rule(loaded)?;
    if files.is_empty() {
        return Ok(None);
    }
    Ok(Some(format!(
        "Not built, as no sync rule says what they become: {}. Add \"syncRules\": {} to {}, with \"use\": \"ignore\" for files that belong in no place",
        few(&files),
        serde_json::to_string(&rules)?,
        file_name(&loaded.tree_file()),
    )))
}

fn folders_note(loaded: &LoadedProject) -> Result<Option<String>> {
    let left = sources_without_a_service(loaded)?;
    if left.is_empty() {
        return Ok(None);
    }
    let (tree, _) = usual_tree(&loaded.root, &left);
    Ok(Some(format!(
        "Not built, as no service holds them: {}. Move them into a service folder such as {}/ServerScriptService, or map them in {}: \"tree\": {}",
        left.join(", "),
        path_slash(&loaded.project.source_root),
        file_name(&loaded.tree_file()),
        Value::Object(tree),
    )))
}

fn file_name(path: &Path) -> Cow<'_, str> {
    path.file_name().unwrap_or_default().to_string_lossy()
}

/// The error of a build that finds no service.
pub fn nothing_to_build(source_root: &Path, unbuilt: Option<String>) -> String {
    unbuilt.unwrap_or_else(|| {
        format!(
            "Nothing to build: {} holds no service. Put scripts into a service folder such as ServerScriptService there, or import a place with `rbx pi FILE`",
            source_root.display()
        )
    })
}

/// What of a source other owners of the project map elsewhere.
struct Claims {
    source: PathBuf,
    source_key: String,
    owners: SourceOwners,
    owns_source: bool,
}

impl Claims {
    fn below(loaded: &LoadedProject, source: &Path, owns_source: bool) -> Self {
        Self {
            source: source.to_path_buf(),
            source_key: projection_path_key(source),
            owners: source_owners(loaded),
            owns_source,
        }
    }

    /// The `projection_path_key` of what stands in the source, without asking
    /// the disk for one that is no link.
    fn key(&self, path: &Path, is_link: bool) -> String {
        match path.strip_prefix(&self.source) {
            Ok(below) if below.as_os_str().is_empty() => self.source_key.clone(),
            Ok(below) if !is_link => format!("{}/{}", self.source_key, path_key(below)),
            _ => projection_path_key(path),
        }
    }

    fn hold(&self, path: &Path, is_link: bool) -> bool {
        !self.owners.is_empty() && {
            let key = self.key(path, is_link);
            self.owners.contains_key(&key) && !(self.owns_source && key == self.source_key)
        }
    }
}

/// The folders below `source` that are projects of their own, by the instance
/// path from there. `listing` has what is in it.
pub(super) fn folder_projects_below(
    loaded: &LoadedProject,
    listing: &Listing,
    source: &Path,
    owns_source: bool,
) -> Result<Vec<(Vec<String>, LoadedProject)>> {
    let mut projects = Vec::new();
    let source = absolute_path(source);
    let claims = Claims::below(loaded, &source, owns_source);
    let files = listing.all_under(&source)?;
    let is_file = |path: &PathBuf| files.binary_search(path).is_ok();
    let mut passed = HashSet::new();
    for folder in listing.folders_under(&source) {
        let above = folder.parent().filter(|above| passed.contains(above));
        if above.is_some() || claims.hold(folder, false) {
            passed.insert(folder.as_path());
        } else if *folder != source
            && *folder != absolute_path(&loaded.root)
            && let Some(project) = default_projects_of(folder).find(is_file)
        {
            let nested = load_nested_project(&project)?;
            passed.insert(folder);
            let mut target = path_segments(folder.strip_prefix(&source)?);
            target.pop();
            target.push(nested_project_name(&nested));
            projects.push((target, nested));
        }
    }
    Ok(projects)
}

/// The instance path of a file or folder of the stage.
fn stage_target(stage: &Path, path: &Path) -> Result<Vec<String>> {
    let relative = path
        .strip_prefix(stage)
        .with_context(|| format!("{} is outside the projection stage", path.display()))?;
    Ok(path_segments(relative))
}

/// Whether the project fills `service` from more than its own folder.
pub(crate) fn maps_into_service(loaded: &LoadedProject, service: &str) -> bool {
    let project = &loaded.project;
    project.tree.contains_key(service)
        || (project.mounts.iter().map(|mount| &mount.target))
            .chain(project.adapters.iter().map(|adapter| &adapter.target))
            .any(|target| (target.segments().first()).is_some_and(|name| name == service))
}

/// What a project maps, by the `projection_path_key` of each file or folder.
type SourceOwners = Arc<BTreeMap<String, PathBuf>>;

/// `source_owners` of a project as it was asked last.
#[derive(Clone, Default)]
pub(super) struct KnownOwners(Arc<Mutex<Option<OwnersOf>>>);

struct OwnersOf {
    paths: Vec<PathBuf>,
    owners: SourceOwners,
}

pub(crate) fn projection_source_owner_paths(loaded: &LoadedProject) -> Vec<PathBuf> {
    source_owners(loaded).values().cloned().collect()
}

/// The files and folders that a project names, wherever they lead.
pub(super) fn source_paths(loaded: &LoadedProject) -> Vec<PathBuf> {
    let mut paths = project_tree_nodes(&loaded.project.tree)
        .into_iter()
        .filter_map(|(_, node)| node.path.map(|path| absolute_path(&loaded.root.join(path))))
        .chain(
            loaded
                .project
                .mounts
                .iter()
                .map(|mount| absolute_path(&loaded.root.join(&mount.source))),
        )
        .collect::<Vec<_>>();
    paths.extend(loaded.project.adapters.iter().flat_map(|adapter| {
        std::iter::once(absolute_path(&loaded.root.join(&adapter.source))).chain(
            adapter
                .output
                .as_deref()
                .map(|output| absolute_path(&loaded.root.join(output))),
        )
    }));
    paths
}

pub(super) fn source_owners(loaded: &LoadedProject) -> SourceOwners {
    let paths = source_paths(loaded);
    let mut known = loaded.owners.0.lock_recover();
    if let Some(known) = known.as_ref().filter(|known| known.paths == paths) {
        return Arc::clone(&known.owners);
    }
    let mut owners = BTreeMap::new();
    for path in &paths {
        (owners.entry(projection_path_key(path))).or_insert_with(|| path.clone());
    }
    let owners = Arc::new(owners);
    // One that is not there yet may turn out to be a link.
    let are_there = paths.iter().all(|path| path.exists());
    *known = are_there.then(|| OwnersOf {
        paths,
        owners: Arc::clone(&owners),
    });
    owners
}

fn stage_sync_rule(
    loaded: &LoadedProject,
    stage: &Path,
    (source, relative, target_file): (&Path, &Path, &Path),
    rule: &SyncRule,
    places: &mut Option<SharedPlaces>,
) -> Result<()> {
    if !makes_an_instance(rule) {
        return Ok(());
    }
    let folder = target_file.parent().unwrap_or(stage);
    let mut target = match places {
        Some(places) => places.folder(stage, folder)?,
        None => stage_target(stage, folder)?,
    };
    let name = sync_rule_instance_name(rule, relative, source)?;
    if name != "init" {
        if let Some(places) = places {
            let format = AdapterFormat::parse(&normalize_sync_middleware(&rule.middleware));
            if format == Some(AdapterFormat::NestedProject)
                && let Some(target) = places.of_project(&folder.join(&name))
            {
                return stage_ruled_file(loaded, stage, &target, source, rule, false);
            }
            let is_model = matches!(
                format,
                Some(AdapterFormat::ModelJson | AdapterFormat::Rbxm | AdapterFormat::Rbxmx)
            );
            let file = (folder, name, source);
            let class = format.map_or("ModuleScript", class_of_data);
            let staged = places.stage_data(stage, file, (is_model, class), |target| {
                stage_ruled_file(loaded, stage, target, source, rule, false)
            });
            return staged.map(drop);
        }
        target.push(name);
    }
    if target.is_empty() {
        bail!(
            "Sync rule '{}' maps {} outside a Studio service",
            rule.pattern,
            source.display()
        );
    }
    stage_ruled_file(loaded, stage, &target, source, rule, false)
}

fn stage_ruled_file(
    loaded: &LoadedProject,
    stage: &Path,
    target: &[String],
    source: &Path,
    rule: &SyncRule,
    is_named: bool,
) -> Result<()> {
    let middleware = normalize_sync_middleware(&rule.middleware);
    let script_class_name = match middleware.as_str() {
        "modulescript" => Some("ModuleScript"),
        "serverscript" | "pluginscript" => Some("Script"),
        "clientscript" => Some("LocalScript"),
        _ => None,
    };
    note_stage(|record| {
        if let Some(existing) = (record.transforms.iter()).find(|made| made.target == target) {
            bail!(
                "Sync-rule sources '{}' and '{}' both map to '{}'",
                existing.source.display(),
                source.display(),
                target.join(".")
            );
        }
        record.transforms.push(ProjectionTransform {
            target: target.to_vec(),
            source: source.to_path_buf(),
            script_class_name: script_class_name.map(Cow::Borrowed),
            format: AdapterFormat::parse(&middleware),
            is_named,
        });
        Ok(())
    })
    .transpose()?;
    match middleware.as_str() {
        "modulescript" | "serverscript" | "clientscript" | "pluginscript" => {
            let source_text = fs::read_to_string(source)
                .with_context(|| format!("{} is not UTF-8", source.display()))?;
            let class_name = script_class_name.context("Script middleware has a class")?;
            let mut properties =
                Map::from_iter([("Source".to_string(), Value::String(source_text))]);
            if middleware == "pluginscript" {
                properties.insert(
                    "RunContext".to_string(),
                    json!({
                        "_type": "EnumItem",
                        "enumType": "Enum.RunContext",
                        "name": "Plugin",
                    }),
                );
            }
            update_stage_instance(
                stage,
                target,
                class_name,
                None,
                &properties,
                &Map::new(),
                None,
            )
        }
        format => stage_adapter_format(
            loaded,
            stage,
            target,
            source,
            AdapterFormat::parse(format)
                .with_context(|| format!("Unsupported sync middleware '{format}'"))?,
        ),
    }
}

fn apply_metadata_sidecar(
    loaded: &LoadedProject,
    stage: &Path,
    source: &Path,
    staged_path: &Path,
    places: Option<&SharedPlaces>,
) -> Result<()> {
    let mut metadata = read_metadata_sidecar(source)?;
    // Rojo lets such a file tell the class of a folder alone.
    if note_stage(|record| record.apart) == Some(true) && !names_its_folder(source) {
        metadata.class_name = None;
    }
    if metadata.schema_version.is_some_and(|version| version != 1) {
        bail!(
            "{} uses unsupported metadata schema version {}",
            source.display(),
            metadata.schema_version.unwrap_or_default()
        );
    }
    let staged_relative = staged_path.strip_prefix(stage)?;
    let target = metadata_sidecar_target(loaded, staged_relative)?;
    if target.is_empty() {
        bail!("{} doesn't identify a Studio instance", source.display());
    }
    if let Some(places) = places {
        let folder = staged_path.parent().unwrap_or(stage);
        if names_its_folder(source) {
            return stage_metadata_of(stage, source, &places.folder(stage, folder)?, &metadata);
        }
        let place = folder.join(&target[target.len() - 1]);
        let targets = places.alone.get(&place);
        if targets.is_none() {
            note_stage(|record| record.orphans.push(source.to_path_buf()));
        }
        for target in targets.into_iter().flatten() {
            stage_metadata_of(stage, source, target, &metadata)?;
            metadata.id = None;
        }
        return Ok(());
    }
    // It describes the first of the instances with that name.
    let mut ordinals = active_target_ordinals(&target);
    ordinals.resize(target.len(), 1);
    with_target_parts(&target, &ordinals, |target| {
        // Rojo makes no instance of such a file alone, only of a folder's own.
        if loaded.shares_with_rojo()
            && target.len() > 1
            && !names_its_folder(source)
            && stage_target_class(stage, target)?.is_none()
        {
            note_stage(|record| record.orphans.push(source.to_path_buf()));
            return Ok(());
        }
        stage_metadata_of(stage, source, target, &metadata)
    })
}

/// The metadata file that Rojo reads beside a file which a project maps by
/// itself.
fn metadata_beside(loaded: &LoadedProject, source: &Path) -> Option<PathBuf> {
    if !loaded.shares_with_rojo() {
        return None;
    }
    let name = source.file_name()?.to_str()?;
    let stem = match infer_source_script(name, &project_script_naming(&loaded.project)) {
        Some((_, stem, _)) => stem?,
        None => source.file_stem()?.to_str()?.to_string(),
    };
    Some(source.with_file_name(format!("{stem}.meta.json")))
}

/// `class_name` is what the file makes, and `run_context` where its name has
/// it run. Says whether there is such a file.
fn stage_metadata_beside(
    loaded: &LoadedProject,
    stage: &Path,
    source: &Path,
    (target, class_name, run_context): (&[String], &str, Option<&str>),
) -> Result<bool> {
    let Some(file) = metadata_beside(loaded, source).filter(|file| file.is_file()) else {
        return Ok(false);
    };
    let mut metadata = read_metadata_sidecar(&file)?;
    metadata.class_name = None;
    let named = run_context.map(|name| {
        let context = crate::editor::paths::editor_run_context_value(name);
        ("RunContext".to_string(), context)
    });
    let (named, none) = (Map::from_iter(named), Map::new());
    update_stage_instance(stage, target, class_name, None, &named, &none, None)?;
    stage_metadata_of(stage, &file, target, &metadata)?;
    Ok(true)
}

fn stage_metadata_of(
    stage: &Path,
    source: &Path,
    target: &[String],
    metadata: &MetadataSidecar,
) -> Result<()> {
    let existing_class = stage_target_class(stage, target)?;
    let class_name = (metadata.class_name.as_deref())
        .or(existing_class.as_deref())
        .or(super::engine_container_class(&target.join(".")));
    let Some(class_name) = class_name else {
        note_stage(|record| record.orphans.push(source.to_path_buf()));
        return Ok(());
    };
    note_stage(|record| {
        record.sidecars.push(ProjectionFieldOwner {
            target: target.to_vec(),
            file: source.to_path_buf(),
            pointer: Vec::new(),
            class_name: metadata.class_name.is_some(),
            settings_id: metadata.id.is_some(),
            properties: stored_property_names(&metadata.properties, &metadata.attributes),
            attributes: metadata.attributes.keys().cloned().collect(),
            tags: metadata.tags.is_some(),
        });
    });
    let mut properties = normalize_property_map(Some(class_name), &metadata.properties)
        .with_context(|| format!("Invalid properties in {}", source.display()))?;
    let attributes = normalize_property_map(None, &metadata.attributes)
        .with_context(|| format!("Invalid attributes in {}", source.display()))?;
    add_rojo_references(&mut properties, &attributes);
    override_stage_identity(
        stage,
        target,
        metadata.class_name.as_deref(),
        metadata.id.as_deref(),
    )?;
    update_stage_instance(
        stage,
        target,
        class_name,
        metadata.id.as_deref(),
        &properties,
        &attributes,
        metadata.tags.as_deref(),
    )
}

pub(super) fn metadata_sidecar_target(
    loaded: &LoadedProject,
    staged_relative: &Path,
) -> Result<Vec<String>> {
    let file_name = staged_relative
        .file_name()
        .and_then(OsStr::to_str)
        .context("Metadata sidecar has no UTF-8 file name")?;
    let stem = metadata_sidecar_stem(file_name).context("Invalid metadata sidecar name")?;
    let mut target = staged_relative
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .components()
        .filter_map(|component| match component {
            Component::Normal(value) => value.to_str().map(str::to_string),
            _ => None,
        })
        .collect::<Vec<_>>();
    if stem != "init" {
        let mut naming = project_script_naming(&loaded.project);
        naming.apart = loaded.shares_with_rojo();
        target.push(name_of_metadata(stem, &naming));
    }
    if target.is_empty() {
        bail!(
            "{} doesn't identify a Studio instance",
            staged_relative.display()
        );
    }
    Ok(target)
}

/// The name of the instance that a metadata file with this stem describes, in
/// the folder the file is in.
fn name_of_metadata(stem: &str, naming: &super::ProjectScriptNaming) -> String {
    if naming.apart {
        return stem.to_string();
    }
    let script = infer_source_script(&format!("{stem}.luau"), naming);
    script
        .and_then(|(_, name, _)| name)
        .unwrap_or_else(|| stem.to_string())
}

/// The metadata files in `folder` by the name of what they describe there.
pub(crate) fn metadata_files_in(folder: &Path) -> HashMap<String, Vec<PathBuf>> {
    let naming = super::cached_script_naming(folder);
    let mut files = HashMap::<_, Vec<_>>::new();
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = entry.file_name();
        if let Some(stem) = name.to_str().and_then(metadata_sidecar_stem) {
            let described = files.entry(name_of_metadata(stem, &naming));
            described.or_default().push(entry.path());
        }
    }
    files
}

fn metadata_sidecar_ignore_unknown_targets(loaded: &LoadedProject) -> Result<Vec<Vec<String>>> {
    let mut targets = BTreeSet::new();
    for source in metadata_sidecar_files(loaded)? {
        let metadata = match read_metadata_sidecar(&source) {
            Err(_) if !source.exists() => continue,
            metadata => metadata?,
        };
        if metadata.ignore_unknown_instances != Some(true) {
            continue;
        }
        if let Some(staged_relative) = project_source_to_staged_relative(loaded, &source)? {
            targets.insert(metadata_sidecar_target(loaded, &staged_relative)?);
        }
    }
    Ok(targets.into_iter().collect())
}

pub(super) fn nested_project_targets(
    loaded: &LoadedProject,
    prefix: &[String],
) -> Result<Vec<(Vec<String>, LoadedProject)>> {
    let mut projects = Vec::new();
    for (target, node) in project_tree_nodes(&loaded.project.tree) {
        let Some(source) = node.path.as_deref() else {
            continue;
        };
        let source = loaded.root.join(source);
        if source.is_file() && is_nested_project_path(&source) {
            let mut nested_target = prefix.to_vec();
            nested_target.extend(target);
            projects.push((nested_target, load_nested_project(&source)?));
        }
    }
    for mount in &loaded.project.mounts {
        let source = loaded.root.join(&mount.source);
        if source.is_file() && is_nested_project_path(&source) {
            let mut nested_target = prefix.to_vec();
            nested_target.extend(target_segments(&mount.target)?);
            projects.push((nested_target, load_nested_project(&source)?));
        }
    }
    for adapter in &loaded.project.adapters {
        if adapter.direction == AdapterDirection::FromProject {
            continue;
        }
        let source = loaded.root.join(&adapter.source);
        if source.is_file() && adapter_format(adapter)? == AdapterFormat::NestedProject {
            let mut nested_target = prefix.to_vec();
            nested_target.extend(target_segments(&adapter.target)?);
            projects.push((nested_target, load_nested_project(&source)?));
        }
    }
    Ok(projects)
}

pub fn compiled_files_to_studio_filters(loaded: &LoadedProject) -> Result<Vec<FilterRule>> {
    fn append(
        loaded: &LoadedProject,
        prefix: &[String],
        visiting: &mut BTreeSet<PathBuf>,
        output: &mut Vec<FilterRule>,
    ) -> Result<()> {
        let project_path = fs::canonicalize(&loaded.path)
            .with_context(|| format!("Failed to resolve {}", loaded.path.display()))?;
        if !visiting.insert(project_path.clone()) {
            bail!("Nested project cycle includes {}", loaded.path.display());
        }
        for rule in &loaded.project.filters {
            if !matches!(
                rule.direction,
                FilterDirection::Both | FilterDirection::FilesToStudio
            ) {
                continue;
            }
            if prefix.is_empty() {
                output.push(rule.clone());
                continue;
            }
            let escaped_prefix = escape_glob(&filter_path_segments(prefix));
            if let Some(glob) = rule.glob.as_deref() {
                let mut nested = rule.clone();
                nested.glob = Some(format!("{escaped_prefix}/{}", glob.trim_start_matches('/')));
                output.push(nested);
            } else {
                let mut root = rule.clone();
                root.glob = Some(escaped_prefix.clone());
                output.push(root);
                let mut descendants = rule.clone();
                descendants.glob = Some(format!("{escaped_prefix}/**"));
                output.push(descendants);
            }
        }
        for (target, nested) in nested_project_targets(loaded, prefix)? {
            append(&nested, &target, visiting, output)?;
        }
        visiting.remove(&project_path);
        Ok(())
    }

    let mut output = Vec::new();
    append(loaded, &[], &mut BTreeSet::new(), &mut output)?;
    Ok(output)
}

pub fn compiled_files_to_studio_ignore_unknown_targets(
    loaded: &LoadedProject,
    reconciled_services: &BTreeSet<String>,
) -> Result<Vec<Vec<String>>> {
    fn append(
        loaded: &LoadedProject,
        prefix: &[String],
        reconciled_services: &BTreeSet<String>,
        visiting: &mut BTreeSet<PathBuf>,
        output: &mut BTreeSet<Vec<String>>,
    ) -> Result<()> {
        let project_path = fs::canonicalize(&loaded.path)
            .with_context(|| format!("Failed to resolve {}", loaded.path.display()))?;
        if !visiting.insert(project_path.clone()) {
            bail!("Nested project cycle includes {}", loaded.path.display());
        }
        if loaded
            .project
            .root
            .ignore_unknown_instances
            .unwrap_or(false)
        {
            if prefix.is_empty() {
                for service in loaded.project.tree.keys().chain(reconciled_services.iter()) {
                    output.insert(vec![service.clone()]);
                }
            } else {
                output.insert(prefix.to_vec());
            }
        }
        for (target, node) in project_tree_nodes(&loaded.project.tree) {
            if node.ignore_unknown_instances.unwrap_or(false) {
                let mut nested_target = prefix.to_vec();
                nested_target.extend(target);
                output.insert(nested_target);
            }
        }
        for target in metadata_sidecar_ignore_unknown_targets(loaded)? {
            let mut nested_target = prefix.to_vec();
            nested_target.extend(target);
            output.insert(nested_target);
        }
        for (target, nested) in nested_project_targets(loaded, prefix)? {
            append(&nested, &target, reconciled_services, visiting, output)?;
        }
        visiting.remove(&project_path);
        Ok(())
    }

    let mut output = BTreeSet::new();
    append(
        loaded,
        &[],
        reconciled_services,
        &mut BTreeSet::new(),
        &mut output,
    )?;
    Ok(output.into_iter().collect())
}

fn metadata_sidecar_files(loaded: &LoadedProject) -> Result<Vec<PathBuf>> {
    let mut roots = vec![loaded.root.join(&loaded.project.source_root)];
    roots.extend(
        project_tree_nodes(&loaded.project.tree)
            .into_iter()
            .filter_map(|(_, node)| node.path.map(|path| loaded.root.join(path))),
    );
    roots.extend(
        loaded
            .project
            .mounts
            .iter()
            .map(|mount| loaded.root.join(&mount.source)),
    );
    let mut files = BTreeSet::new();
    for root in roots {
        if !root.is_dir() {
            continue;
        }
        let listing = Listing::of(&root);
        let sidecars = (listing.all_under(&root)?.iter()).filter(|file| is_metadata_sidecar(file));
        files.extend(sidecars.map(|file| absolute_path(file)));
    }
    Ok(files.into_iter().collect())
}

/// What the project file and those nested in it give of the instances they
/// name, and what the sidecars staged with `stage` do. `sources` are its
/// `reverse_owners`.
pub(super) fn projection_field_owners(
    loaded: &LoadedProject,
    stage: &ProjectionStage,
    sources: &[ReverseOwner],
) -> Result<Vec<ProjectionFieldOwner>> {
    fn owner(
        file: PathBuf,
        node: &ProjectNode,
        prefix: &[String],
        below: &[String],
        pointer: &[String],
    ) -> ProjectionFieldOwner {
        ProjectionFieldOwner {
            target: [prefix, below].concat(),
            file,
            pointer: pointer.to_vec(),
            class_name: node.class_name.is_some(),
            settings_id: node.id.is_some(),
            properties: stored_property_names(&node.properties, &node.attributes),
            attributes: node.attributes.keys().cloned().collect(),
            tags: node.tags.is_some(),
        }
    }

    fn collect(
        (loaded, sources): (&LoadedProject, &[ReverseOwner]),
        prefix: &[String],
        made: Vec<(Vec<String>, PathBuf)>,
        visiting: &mut BTreeSet<PathBuf>,
        owners: &mut Vec<ProjectionFieldOwner>,
    ) -> Result<()> {
        let project_path =
            fs::canonicalize(&loaded.path).unwrap_or_else(|_| absolute_path(&loaded.path));
        if !visiting.insert(project_path.clone()) {
            bail!("Nested project cycle includes {}", loaded.path.display());
        }
        let root = &loaded.project.root;
        if !prefix.is_empty() && root.class_name.as_deref() != Some("DataModel") {
            owners.push(owner(loaded.path.clone(), root, prefix, &[], &[]));
        }
        for (target, node) in &project_tree_nodes(&loaded.project.tree) {
            let (file, pointer) = match prefix {
                [] => (loaded.tree_file().join(&target[0]), &target[1..]),
                _ => (loaded.path.clone(), &target[..]),
            };
            owners.push(owner(file, node, prefix, target, pointer));
        }
        let mut nested = made;
        nested.extend(
            (sources.iter())
                .filter(|owner| is_nested_project_path(&owner.source) && owner.source.is_file())
                .map(|owner| (owner.target.clone(), owner.source.clone())),
        );
        for adapter in &loaded.project.adapters {
            if adapter.direction == AdapterDirection::FromProject {
                continue;
            }
            let source = loaded.root.join(&adapter.source);
            if source.is_file() && adapter_format(adapter)? == AdapterFormat::NestedProject {
                nested.push((target_segments(&adapter.target)?, source));
            }
        }
        for (target, source) in nested {
            let nested_project = load_nested_project(&source)?;
            let prefix = [prefix, &target].concat();
            let sources = reverse_owners(&nested_project)?;
            let nested = (&nested_project, &sources[..]);
            collect(nested, &prefix, Vec::new(), visiting, owners)?;
        }
        visiting.remove(&project_path);
        Ok(())
    }

    let mut owners = stage.sidecars().cloned().collect();
    let made = (stage.transforms().filter(|made| made.is_project()))
        .map(|made| (made.target.clone(), made.source.clone()))
        .collect();
    let visiting = &mut BTreeSet::new();
    collect((loaded, sources), &[], made, visiting, &mut owners)?;
    owners.sort_by(|left, right| (&left.target, &left.file).cmp(&(&right.target, &right.file)));
    Ok(owners)
}

/// Whether the files of a project staged as `stage` describe the instance at
/// `target`, its metadata files only with `metadata`. A project that needed no temporary stage has no metadata sidecar,
/// mount, adapter or nested project, so only a node of its tree names one.
pub fn staged_target_is_declarative(
    loaded: &LoadedProject,
    stage: &ProjectionStage,
    target: &[String],
    metadata: bool,
) -> Result<bool> {
    if stage.is_temporary() {
        let sources = owners_in(loaded, stage)?;
        let mut owners = projection_field_owners(loaded, stage, &sources)?.into_iter();
        return Ok(owners.any(|owner| {
            owner.target == target && (metadata || !is_metadata_sidecar(&owner.file))
        }));
    }
    Ok(project_tree_nodes(&loaded.project.tree)
        .iter()
        .any(|(node, _)| node == target))
}

pub fn project_structural_store_path(loaded: &LoadedProject, target: &[String]) -> Result<PathBuf> {
    let relative = target.iter().collect::<PathBuf>();
    let resolution = resolve_project_write_path(loaded, &relative)?;
    if resolution.source_root.is_file() {
        if matches!(
            resolution.source_root.extension().and_then(OsStr::to_str),
            Some("renium")
        ) {
            return Ok(resolution.source_root);
        }
        bail!(
            "Projected path '{}' is owned by file {}; edit that file directly",
            target.join("."),
            resolution.source_root.display()
        );
    }
    Ok(service_settings_path(&resolution.source_root))
}

pub fn project_structural_store(loaded: &LoadedProject, target: &[String]) -> Result<PathBuf> {
    let settings = project_structural_store_path(loaded, target)?;
    if !settings.is_file() {
        bail!(
            "{} is in {}, which has no instances in the project files yet: rename or move its file there, or `rbx pl` pulls them from Studio",
            target.join("."),
            path_to_sourcemap_relative(
                &loaded.root,
                &crate::project::storage::source_directory(&settings)
            )
        );
    }
    Ok(settings)
}

/// The names stores hold these properties under: `Disabled` of a script is
/// saved as `Enabled`.
fn stored_property_names(
    properties: &Map<String, Value>,
    attributes: &Map<String, Value>,
) -> BTreeSet<String> {
    properties
        .keys()
        .map(|name| match name.as_str() {
            "Disabled" => "Enabled".to_string(),
            _ => name.clone(),
        })
        .chain(rojo_references(attributes).map(|(name, _)| name.to_string()))
        .collect()
}

pub(super) fn add_rojo_references(
    properties: &mut Map<String, Value>,
    attributes: &Map<String, Value>,
) {
    for (name, reference) in rojo_references(attributes) {
        properties.insert(name.to_string(), reference);
    }
}

pub(super) fn normalize_property_map(
    class_name: Option<&str>,
    values: &Map<String, Value>,
) -> Result<Map<String, Value>> {
    let database =
        rbx_reflection_database::get().context("Roblox reflection database is unavailable")?;
    let mut normalized = Map::new();
    for (name, value) in values {
        // An instance goes by its file or key, as in what Rojo builds.
        if class_name.is_some() && name == "Name" {
            continue;
        }
        if class_name.is_some()
            && name == "Disabled"
            && let Some(disabled) = value.as_bool()
        {
            normalized.insert("Enabled".to_string(), Value::Bool(!disabled));
            continue;
        }
        if contains_reference_value(value) {
            if class_name.is_none() {
                bail!("Attributes cannot contain instance references");
            }
            normalized.insert(name.clone(), value.clone());
            continue;
        }
        let invalid = || format!("Invalid value for '{name}'");
        let (saved, value) = match class_name {
            Some(class_name) => saved_property(class_name, name, value.clone()),
            None => Ok((name.clone(), value.clone())),
        }
        .with_context(invalid)?;
        let value = normalize_project_typed_value(class_name, Some(&saved), &value);
        normalized.insert(saved.clone(), value.with_context(invalid)?);
        if let Some(class_name) = class_name {
            migrate_legacy_property(database, class_name, &saved, &mut normalized);
        }
    }
    Ok(normalized)
}

fn stage_target_class(stage: &Path, target: &[String]) -> Result<Option<String>> {
    let Some(service) = target.first() else {
        return Ok(None);
    };
    if !stage.join(service).is_dir() {
        return Ok(None);
    }
    let document = take_service_document(stage, service)?;
    let class_name = find_document_target_optional(&document, target)?
        .map(|index| document.instances[index].class_name.clone());
    keep_stage_document(service_settings_path(&stage.join(service)), document)?;
    Ok(class_name)
}

fn override_stage_identity(
    stage: &Path,
    target: &[String],
    class_name: Option<&str>,
    settings_id: Option<&str>,
) -> Result<()> {
    if class_name.is_none() && settings_id.is_none() {
        return Ok(());
    }
    let service = target
        .first()
        .context("Projection target must include a service")?;
    if !stage.join(service).is_dir() {
        return Ok(());
    }
    let settings_path = service_settings_path(&stage.join(service));
    let mut document = take_service_document(stage, service)?;
    let Some(index) = find_document_target_optional(&document, target)? else {
        return keep_stage_document(settings_path, document);
    };
    if let Some(settings_id) = settings_id {
        if document
            .instances
            .iter()
            .enumerate()
            .any(|(other, instance)| other != index && instance.settings_id == settings_id)
        {
            bail!("Projection settings id '{settings_id}' is used more than once");
        }
        document.instances[index].settings_id = settings_id.to_string();
    }
    if let Some(class_name) = class_name {
        let row = &mut document.instances[index];
        if !is_lua_source_class(class_name) {
            row.properties.remove("RunContext");
        }
        row.class_name = class_name.to_string();
    }
    keep_stage_document(settings_path, document)
}

/// The rows of the scripts in the folder of a staged service.
pub(super) type RowsOfFiles = Vec<(usize, PathBuf)>;

/// Gives a staged service rows for the script files no store holds.
pub(super) fn refresh_stage_service_settings(service_dir: &Path) -> Result<RowsOfFiles> {
    let service = service_dir
        .file_name()
        .and_then(OsStr::to_str)
        .context("Projection service name is not UTF-8")?;
    let (mut rows, (_, files)) = stage_rows(service_dir, service, None)?;
    leave_out_files_of_projects(service_dir, &mut rows)?;
    Ok(rows_of_files(rows, files))
}

/// `refresh_stage_service_settings` for what stands at `target` and below it.
fn refresh_stage_rows_below(stage: &Path, target: &[String]) -> Result<RowsOfFiles> {
    let (rows, (_, files)) = stage_rows(&stage.join(&target[0]), &target[0], Some(target))?;
    Ok(rows_of_files(rows, files))
}

fn rows_of_files(rows: Vec<usize>, files: Vec<Option<PathBuf>>) -> RowsOfFiles {
    let scripts = rows.into_iter().zip(files);
    let scripts = scripts.filter_map(|(row, file)| Some((row, file?)));
    scripts.collect()
}

/// The row of each file and folder in a staged service, `below` a target.
fn stage_rows(
    service_dir: &Path,
    service: &str,
    below: Option<&[String]>,
) -> Result<(Vec<usize>, crate::rbx::model::SourceRows)> {
    let _span = crate::app::profile::span("staged script rows");
    join_scripts_with_their_folders(service_dir.parent().unwrap_or(service_dir))?;
    let below = below.map(names_of);
    let made = crate::rbx::model::source_rows(service_dir, service, below.as_deref())?;
    let settings_path = service_settings_path(service_dir);
    let mut document = take_stage_document(&settings_path)?.unwrap_or(SettingsBytecode {
        version: made.0.version,
        instances: Vec::new(),
    });
    let held = document.instances.len();
    let apart = super::cached_script_naming(service_dir).apart;
    let sends = note_stage(|record| record.sends) == Some(true);
    let rows = merge_source_only_document(&mut document, &made, (apart, sends));
    note_adopted(&document.instances[held..]);
    keep_stage_document(settings_path, document)?;
    Ok((rows, made))
}

/// Gives `destination` rows for the files and folders of `generated` that it
/// lacks. Says which row each has. Those of one name are an instance each where
/// they are `apart`, and a folder that a file makes a script is one at once
/// where the copy `sends`: a push has it change in Studio.
fn merge_source_only_document(
    destination: &mut SettingsBytecode,
    source_rows: &crate::rbx::model::SourceRows,
    (apart, sends): (bool, bool),
) -> Vec<usize> {
    let (generated, _) = source_rows;
    let made = settings_children_by_parent(generated);
    if destination.instances.is_empty() {
        destination.instances.clone_from(&generated.instances);
        return (0..made.len()).collect();
    }
    let held = settings_children_by_parent(destination);
    let roots = |document: &SettingsBytecode| {
        let rows = document.instances.iter().enumerate();
        let roots = rows.filter(|(_, instance)| instance.parent_index.is_none());
        roots.map(|(index, _)| index).collect::<Vec<_>>()
    };
    let (roots_held, roots_made) = (roots(destination), roots(generated));
    let mut ids = None;
    let mut rows = vec![0; made.len()];
    let mut folders = vec![(None, &roots_held[..], &roots_made[..])];
    while let Some((parent, held_here, made_here)) = folders.pop() {
        let found = match apart {
            true => rows_apart(destination, &held, held_here, (source_rows, made_here)),
            false => rows_by_name((destination, held_here), (generated, made_here)),
        };
        for (&index, found) in made_here.iter().zip(found) {
            rows[index] = match found {
                Some(FileRow::Held(row)) => {
                    let (held, made) =
                        (&mut destination.instances[row], &generated.instances[index]);
                    // Rojo spells it as its file or project does.
                    if apart && held.name.eq_ignore_ascii_case(&made.name) {
                        held.name.clone_from(&made.name);
                    }
                    let is_other = is_of_another_kind(held, made);
                    if is_other {
                        let was = held.class_name.clone();
                        change_class(held, &made.class_name);
                        let was = (was, held.properties.remove("RunContext"));
                        note_stage(|record| record.turned.insert(held.settings_id.clone(), was));
                    }
                    let is_folder =
                        held.class_name == "Folder" && is_lua_source_class(&made.class_name);
                    if is_folder && !sends {
                        note_stage(|record| record.leaves_folders = true);
                    }
                    if is_other || is_folder && sends {
                        held.class_name.clone_from(&made.class_name);
                        let own = (made.class_name.clone(), made.properties.clone());
                        adopt_directory_properties(held, own);
                    }
                    row
                }
                Some(FileRow::OfFile(other)) => rows[other],
                None => {
                    let ids = ids.get_or_insert_with(|| {
                        let ids = destination.instances.iter();
                        ids.map(|row| row.settings_id.clone())
                            .collect::<HashSet<_>>()
                    });
                    let mut row = generated.instances[index].clone();
                    row.parent_index = parent;
                    if ids.contains(&row.settings_id) {
                        let id = format!("{}:{index}", row.settings_id);
                        row.settings_id = projection_settings_id("source", &id);
                    }
                    ids.insert(row.settings_id.clone());
                    destination.instances.push(row);
                    destination.instances.len() - 1
                }
            };
            if !made[index].is_empty() {
                let row = rows[index];
                let held = held.get(row).map_or(&[][..], Vec::as_slice);
                folders.push((Some(row), held, &made[index]));
            }
        }
    }
    rows
}

/// Whether the script `held` was that of a file with another ending than the
/// one that makes it `made` has.
fn is_of_another_kind(held: &SettingsBytecodeInstance, made: &SettingsBytecodeInstance) -> bool {
    if !is_lua_source_class(&held.class_name) || !is_lua_source_class(&made.class_name) {
        return false;
    }
    let context = |row: &SettingsBytecodeInstance| {
        let context = row.properties.get("RunContext").and_then(run_context_name);
        context.map(str::to_string)
    };
    let told = context(made).filter(|told| told != "Legacy");
    held.class_name != made.class_name
        || told.is_some_and(|told| {
            source_context(Some(&told)) != source_context(context(held).as_deref())
                && note_stage(|record| record.contexts.contains(&held.settings_id)) != Some(true)
        })
}

#[derive(Clone, Copy, PartialEq)]
enum FileRow {
    /// A row the store has.
    Held(usize),
    /// The one of another file or folder beside it.
    OfFile(usize),
}

/// The rows of the files and folders `made` that stand in one folder, whose
/// row has the children `held`; none for those that lack one.
fn rows_by_name(
    (document, held): (&SettingsBytecode, &[usize]),
    (generated, made): (&SettingsBytecode, &[usize]),
) -> Vec<Option<FileRow>> {
    let mut by_name = HashMap::with_capacity(held.len());
    for (index, stem, _) in editor_child_stems(document, held) {
        by_name.insert(normalized_child_stem_key(&stem), FileRow::Held(index));
    }
    let rows = made.iter().map(|index| {
        let name = normalized_child_stem_key(&generated.instances[*index].name);
        match by_name.entry(name) {
            Entry::Occupied(row) => Some(*row.get()),
            Entry::Vacant(row) => {
                row.insert(FileRow::OfFile(*index));
                None
            }
        }
    });
    rows.collect()
}

/// `rows_by_name` where each of the files and folders of one name has its own.
fn rows_apart(
    document: &SettingsBytecode,
    children: &[Vec<usize>],
    held: &[usize],
    ((generated, files), made): (&crate::rbx::model::SourceRows, &[usize]),
) -> Vec<Option<FileRow>> {
    let mut found = vec![None; made.len()];
    if held.is_empty() {
        return found;
    }
    let namesakes = twins::namesakes_of(document, held);
    let mut named = HashMap::<String, Vec<usize>>::with_capacity(made.len());
    for (at, index) in made.iter().enumerate() {
        let name = normalized_child_stem_key(&generated.instances[*index].name);
        named.entry(name).or_default().push(at);
    }
    let standing = |at: usize| {
        let file = files[made[at]].as_ref().and_then(|file| file.file_name());
        let row = &generated.instances[made[at]];
        let context = row.properties.get("RunContext").and_then(run_context_name);
        twins::Standing {
            form: match file.and_then(OsStr::to_str) {
                None => twins::Form::Folder,
                Some(file) if file.starts_with("init.") => twins::Form::InFolder,
                Some(_) => twins::Form::Alone,
            },
            class: row.class_name.clone(),
            context: source_context(context),
        }
    };
    // Those that a number in the name of the file tells from others.
    let mut numbered = HashSet::new();
    for (stem, rows) in &namesakes.numbered {
        let rows = rows.iter().filter(|_| namesakes.named(stem).is_empty());
        for row in rows {
            let class = &document.instances[*row].class_name;
            let is_script = is_lua_source_class(class);
            let is_own = |at: &&usize| {
                let made = &generated.instances[made[**at]].class_name;
                found[**at].is_none() && (made == class || !is_script && !is_lua_source_class(made))
            };
            if let Some(at) = named.get(stem).and_then(|files| files.iter().find(is_own)) {
                found[*at] = Some(FileRow::Held(*row));
                numbered.insert(*row);
            }
        }
    }
    for (name, files) in &named {
        let rows = namesakes.named(name).iter().map(|(row, _)| *row);
        let of_project = note_stage(|record| {
            let is_one =
                |row: &usize| (record.of_projects).contains(&document.instances[*row].settings_id);
            rows.clone().find(is_one)
        });
        if let Some(row) = of_project.flatten()
            && let Some(at) = (files.iter()).find(|at| standing(**at).form != twins::Form::Alone)
        {
            found[*at] = Some(FileRow::Held(row));
            numbered.insert(row);
        }
        let rows = rows.filter(|row| !numbered.contains(row));
        let rows = rows.collect::<Vec<_>>();
        if rows.is_empty() {
            continue;
        }
        let files = files.iter().copied().filter(|at| found[*at].is_none());
        let files = files.collect::<Vec<_>>();
        let share_name = rows.len() > 1 || files.len() > 1;
        let siblings = (rows.iter())
            .map(|row| Sibling::of(document, *row, children, None, share_name))
            .collect::<Vec<_>>();
        let standing = files.iter().map(|at| standing(*at)).collect::<Vec<_>>();
        for (at, row) in files
            .into_iter()
            .zip(twins::pair(&siblings, &standing, true))
        {
            found[at] = row.map(|row| FileRow::Held(rows[row]));
        }
    }
    found
}

pub(super) fn file_target_destination(
    loaded: &LoadedProject,
    source: &Path,
    target: &Path,
) -> PathBuf {
    let source_name = source.file_name().and_then(OsStr::to_str).unwrap_or("");
    let naming = project_script_naming(&loaded.project);
    let ending = match infer_source_script(source_name, &naming) {
        Some((_, stem, _)) => source_name[stem.as_deref().map_or(4, str::len)..].to_string(),
        None => (source.extension().and_then(OsStr::to_str))
            .map_or_else(String::new, |extension| format!(".{extension}")),
    };
    // The name of the instance may have a dot too, as `Shop.story` has.
    let name = target.file_name().and_then(OsStr::to_str).unwrap_or("");
    target.with_file_name(format!("{name}{ending}"))
}

fn copy_file_to_target(loaded: &LoadedProject, source: &Path, target: &Path) -> Result<()> {
    let destination = file_target_destination(loaded, source, target);
    if let Some(parent) = destination.parent() {
        make_folder(parent)?;
    }
    if is_script_file(&destination) {
        note_script_alone(target, &destination);
    }
    if is_lending() && is_script_file(&destination) {
        lent::lend([(absolute_path(source), destination)]);
    } else {
        reach(&destination, |to| {
            crate::system::files::copy_over(source, to, false)
        })?;
    }
    Ok(())
}

/// Notes a script of the stage that no source has as it stands there.
fn note_made(stage: &Path, script: &Path) {
    let place = script.strip_prefix(stage).unwrap_or(script).to_path_buf();
    note_stage(|record| record.made.insert(place));
}

fn note_script_alone(target: &Path, script: &Path) {
    note_stage(|record| {
        if record.apart {
            (record.alone).push((script.to_path_buf(), target.to_path_buf()));
        }
    });
}

/// Moves the scripts that stand for one file into the folder of what the
/// project has below their instance, so that the two are not two instances.
fn join_scripts_with_their_folders(stage: &Path) -> Result<()> {
    let alone = note_stage(|record| {
        let (with_folder, alone) = std::mem::take(&mut record.alone)
            .into_iter()
            .partition::<Vec<_>, _>(|(_, folder)| folder.is_dir());
        record.alone = alone;
        with_folder
    });
    for (script, folder) in alone.into_iter().flatten() {
        let named = |path: &Path| path.file_name().unwrap_or_default().to_os_string();
        let (script_name, name) = (named(&script), named(&folder));
        let ending = script_name.to_str().zip(name.to_str());
        let ending = ending.and_then(|(script, name)| script.strip_prefix(name));
        if let Some(ending) = ending
            && lent::stands(&script)
        {
            let joined = folder.join(format!("init{ending}"));
            note_made(stage, &joined);
            lent::move_script(&script, joined)?;
        }
    }
    Ok(())
}

/// Whether the scripts of the service being staged are left at their sources.
fn is_lending() -> bool {
    note_stage(|record| record.lends) == Some(true)
}

fn is_script_file(path: &Path) -> bool {
    path_extension_is(path, &["lua", "luau"])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_script_is_of_another_kind_by_its_class_or_where_it_runs() {
        let script = |class: &str, context: Option<&str>| {
            let mut script =
                SettingsBytecodeInstance::new("id".into(), "Shop".into(), class.into(), None);
            let context = context.map(|name| {
                let value = json!({"_type": "EnumItem", "enumType": "RunContext", "name": name});
                ("RunContext".to_string(), value)
            });
            script.properties.extend(context);
            script
        };
        let server = script("Script", Some("Server"));
        for (held, made, other) in [
            (&server, script("Script", Some("Client")), true),
            (&server, server.clone(), false),
            (&server, script("Script", Some("Legacy")), false),
            (&server, script("ModuleScript", None), true),
            (&script("Folder", None), script("Script", None), false),
        ] {
            let told = is_of_another_kind(held, &made);
            assert_eq!(told, other, "{held:?} made {made:?}");
        }
        let target = ["ReplicatedStorage", "Shop"].map(String::from);
        let context = server.properties["RunContext"].clone();
        for (name, value, other) in [
            ("RunContext", context.clone(), false),
            ("Enabled", json!(false), true),
        ] {
            let stage = crate::tests::support::temp_dir("script-kinds");
            let told = recording_stage(|| {
                let given = Map::from_iter([(name.to_string(), value)]);
                let attributes = Map::new();
                update_stage_instance(&stage, &target, "Script", None, &given, &attributes, None)?;
                let mut held = take_service_document(&stage, &target[0])?
                    .instances
                    .remove(1);
                (held.properties).insert("RunContext".into(), context.clone());
                Ok(is_of_another_kind(&held, &script("Script", Some("Client"))))
            });
            assert_eq!(told.unwrap().0, other, "{name}");
        }
    }

    #[test]
    fn a_script_of_another_kind_loses_what_only_its_old_class_has() {
        let store = |class: &str| {
            let mut store = crate::tests::support::settings_document(vec![
                crate::tests::support::settings_instance("root", "Shared", "Folder", None),
                crate::tests::support::settings_instance("shop", "Shop", class, Some(0)),
            ]);
            if class == "Script" {
                let values = [("Enabled", json!(false)), ("Archivable", json!(false))];
                let values = values.map(|(name, value)| (name.to_string(), value));
                store.instances[1].properties.extend(values);
            }
            store
        };
        let mut held = store("Script");
        merge_source_only_document(
            &mut held,
            &(store("ModuleScript"), vec![None, None]),
            (false, false),
        );
        let shop = &held.instances[1];
        let names = shop
            .properties
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        assert_eq!(
            (&*shop.class_name, names),
            ("ModuleScript", vec!["Archivable"])
        );
    }

    #[test]
    fn a_folder_is_copied_with_the_empty_ones_in_it() -> Result<()> {
        let root = crate::tests::support::temp_dir("copied-folders");
        let [from, to] = ["from", "to"].map(|name| root.join(name));
        fs::create_dir_all(&from)?;
        copy_directory_tree(&from, &to)?;
        assert!(to.is_dir());
        fs::create_dir_all(from.join("in/empty"))?;
        fs::write(from.join("in/Main.luau"), "return 1")?;
        copy_directory_tree(&from, &to)?;
        assert!(to.join("in/empty").is_dir());
        assert_eq!(fs::read_to_string(to.join("in/Main.luau"))?, "return 1");
        Ok(())
    }

    #[test]
    fn a_lent_script_is_a_file_of_the_copy_once_it_is_written_out() -> Result<()> {
        let root = crate::tests::support::temp_dir("lent-scripts");
        let (source, copy) = (root.join("Main.luau"), root.join("copy"));
        fs::write(&source, "return 1")?;
        fs::create_dir_all(copy.join("Kit"))?;
        let script = copy.join("Kit/Main.luau");
        lent::lend([(source, script.clone())]);
        assert!(!script.is_file());
        assert!(lent::write_out(&copy)?);
        assert_eq!(fs::read_to_string(&script)?, "return 1");
        assert!(!lent::write_out(&copy)?, "there are none left");
        Ok(())
    }

    #[test]
    fn a_folder_is_read_with_the_scripts_of_its_models() -> Result<()> {
        let root = crate::tests::support::temp_dir("read-models");
        let packages = root.join("Packages");
        fs::create_dir_all(&packages)?;
        let item = |class: &str, name: &str, more: &str| {
            format!(
                r#"<Item class="{class}" referent="{name}"><Properties><string name="Name">{name}</string>{more}"#
            )
        };
        let source = r#"<ProtectedString name="Source">return 7</ProtectedString>"#;
        let model = [
            r#"<roblox version="4">"#.to_string(),
            item("Folder", "Tool", "</Properties>"),
            item("Folder", "Deep", "</Properties>"),
            item("ModuleScript", "Main", source),
            "</Properties></Item></Item></Item></roblox>".into(),
        ];
        fs::write(packages.join("Tool.rbxmx"), model.concat())?;
        let main = json!({
            "name": "Main", "className": "ModuleScript", "properties": { "Source": "return 7" },
        });
        let deep = json!({ "name": "Deep", "className": "Folder", "children": [main] });
        let told = json!({ "className": "Folder", "children": [deep] });
        fs::write(packages.join("Told.model.json"), told.to_string())?;
        let read = read_folder(&root, &packages, "ReplicatedStorage", "Packages")?;
        let scripts = read.scripts.iter().map(|script| {
            let text = fs::read_to_string(&script.file)?;
            Ok((path_slash(&script.place), text))
        });
        let text = |file: &str| (file.to_string(), "return 7".to_string());
        assert_eq!(
            scripts.collect::<Result<BTreeMap<_, _>>>()?,
            ["Told/Deep/Main.luau", "Tool/Deep/Main.luau"]
                .map(text)
                .into()
        );
        Ok(())
    }

    #[test]
    fn the_stage_keeps_one_init_file_of_a_folder() -> Result<()> {
        let stage = crate::tests::support::temp_dir("staged-inits");
        let source = stage.join("source");
        let [server, client] =
            ["init.server.luau", "init.client.luau"].map(|name| stage.join(name));
        for [copied, left] in [[&server, &client], [&client, &server]] {
            fs::write(left, "return 1")?;
            let mut copies = vec![(&source, copied.clone())];
            leave_one_init_file(&mut copies, std::slice::from_ref(left))?;
            assert_ne!(left.is_file(), !copies.is_empty(), "{}", left.display());
            let _ = fs::remove_file(left);
        }
        Ok(())
    }

    /// The store may still say what an instance was before its file went.
    #[test]
    fn a_script_without_its_file_is_the_folder_that_the_project_names() -> Result<()> {
        use crate::tests::support::{settings_document, settings_instance};
        let stage = crate::tests::support::temp_dir("script-turned-folder");
        let service = "ReplicatedStorage";
        let store = service_settings_path(&stage.join(service));
        fs::create_dir_all(stage.join(service))?;
        let target = [service, "Kit"].map(String::from);
        for (held, named, turned) in [
            ("ModuleScript", "Folder", true),
            ("ModuleScript", "Model", false),
            ("Model", "Folder", false),
        ] {
            let document = settings_document(vec![
                settings_instance("root", service, service, None),
                settings_instance("kit", "Kit", held, Some(0)),
            ]);
            crate::bytecode::write_store(&store, &document)?;
            let none = Map::new();
            let staged = crate::project::config::recording_stage(|| {
                update_stage_instance(&stage, &target, named, None, &none, &none, None)?;
                take_service_document(&stage, service)
            });
            let (document, record) = match staged {
                Ok(staged) => staged,
                Err(error) => {
                    let error = format!("{error:#}");
                    assert!(!turned && error.contains("already exists as"), "{error}");
                    continue;
                }
            };
            assert!(turned, "{held} became {named}");
            assert_eq!(document.instances[1].class_name, "Folder");
            assert_eq!(record.turned["kit"].0, "ModuleScript");
        }
        Ok(())
    }

    #[test]
    fn only_the_stores_of_the_store_folder_are_looked_at() -> Result<()> {
        let root = crate::tests::support::temp_dir("projection-inputs");
        fs::write(root.join("renium.project.jsonc"), r#"{"schemaVersion":1}"#)?;
        for file in ["instances/A.renium", "instances/A.lock", "src/B.lock"] {
            fs::create_dir_all(root.join(file).parent().context("no folder")?)?;
            fs::write(root.join(file), "")?;
        }
        let loaded = super::super::try_load_project(None, Some(&root))?.context("no project")?;
        let inputs = projection_inputs(&loaded)?;
        let files = (inputs.stamps.iter())
            .filter(|(_, stamp)| !matches!(stamp, ProjectionInputStamp::Directory))
            .map(|((_, file), _)| path_slash(file))
            .collect::<BTreeSet<_>>();
        assert!(
            files.contains("A.renium") && files.contains("B.lock"),
            "{files:?}"
        );
        assert!(!files.contains("A.lock"), "{files:?}");
        Ok(())
    }

    #[test]
    fn what_holds_the_instances_of_a_model_has_the_id_of_its_place() -> Result<()> {
        let root = crate::tests::support::temp_dir("model-containers");
        let (stage, model) = (root.join("stage"), root.join("two.rbxmx"));
        fs::create_dir_all(&stage)?;
        let item = |name: &str| {
            format!(
                r#"<Item class="Folder" referent="{name}"><Properties><string name="Name">{name}</string></Properties></Item>"#
            )
        };
        let target = ["ReplicatedStorage", "Kit"].map(String::from);
        for names in [["A", "B"], ["C", "D"]] {
            let items = names.map(item).concat();
            fs::write(&model, format!(r#"<roblox version="4">{items}</roblox>"#))?;
            import_model_at_target(&stage, &target, &model)?;
        }
        let document = take_service_document(&stage, &target[0])?;
        let kits = document.instances.iter().filter(|row| row.name == "Kit");
        let id = projection_settings_id("model-container", "ReplicatedStorage.Kit");
        let ids = kits.map(|row| row.settings_id.clone()).collect::<Vec<_>>();
        assert_eq!(ids, [id.clone(), format!("{id}:2")]);
        Ok(())
    }

    #[test]
    fn of_two_of_one_name_the_one_that_holds_something_is_that_of_the_store() -> Result<()> {
        use crate::tests::support::{settings_document, settings_instance};
        let root = crate::tests::support::temp_dir("stores-of-twins");
        let stage = root.join("stage");
        let (staged, store) = (
            service_settings_path(&stage.join("ReplicatedStorage")),
            root.join("other.renium"),
        );
        let write = |file: &Path, holder: usize| -> Result<()> {
            let service = "ReplicatedStorage";
            let document = settings_document(vec![
                settings_instance("root", service, service, None),
                settings_instance("one", "Kit", "Folder", Some(0)),
                settings_instance("two", "Kit", "Folder", Some(0)),
                settings_instance("in", "In", "Folder", Some(holder)),
            ]);
            fs::create_dir_all(file.parent().context("no folder")?)?;
            crate::bytecode::write_store(file, &document)
        };
        for holder in [1, 2] {
            write(&staged, 2)?;
            write(&store, holder)?;
            merge_settings_document_at_target(
                &stage,
                &["ReplicatedStorage".to_string()],
                &store,
                None,
            )?;
            let document = take_service_document(&stage, "ReplicatedStorage")?;
            assert_eq!(document.instances.len(), 4, "{holder}");
        }
        Ok(())
    }
}
