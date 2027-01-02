use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, hash_map::Entry};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use ahash::AHashMap;
use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use globset::{Glob, GlobMatcher};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::bytecode::property_derived_from;
use crate::editor::paths::infer_source_script;
use crate::project::experience::{
    AmbiguousExperiencePlace, EXPERIENCE_FILE, no_place_chosen, project_path,
    resolve_experience_place,
};
use crate::rbx::encode::stored_property_values;
use crate::rbx::model::ServiceFolders;
use crate::roblox::services::DEFAULT_SYNC_SERVICES;
use crate::settings::bytecode::SettingsBytecode;
use crate::settings::instance::PropertyScope;
use crate::system::files::{
    OnDrop, absolutize_for_daemon as absolute_path, atomic_write_file, canonical_path,
    discard_directory, ends_with_ignore_ascii_case, exact_path_key as path_slash, home_directory,
    is_windows_reserved_name, make_folder, note_reach, path_extension_is, path_word, reach,
    resolve_by_name, service_settings_path, write_utf8_file,
};

mod adapter_format;
mod jsonc;
mod left_copy;
pub(crate) mod lent;
mod model_json;
mod parts;
mod projection;
mod projection_references;
mod reach;
mod syncback;
mod validation;
mod write_back;

use crate::system::LockRecover;
use crate::system::contents::Looks;
use crate::system::listing::{Kind, Listing, held_once, is_private, said_once};
use crate::system::tools::child_command;
use adapter_format::{AdapterFormat, adapter_format, adapter_output_path, format_of_file};
pub(crate) use adapter_format::{
    is_unreadable_data, localization_csv_to_json, localization_json_to_csv,
};
use jsonc::{format_jsonc, has_jsonc_comments};
pub(crate) use jsonc::{jsonc_holding, merged_json, parse_jsonc_value};
pub(crate) use parts::{
    DescribedFiles, ProjectParts, identity_of, is_described_json, note_project_file,
    note_some_services, only_gives_values, part_of_text, project_part, remembered_files,
    remembered_projects, services_given_values, syncs_parts, text_with_parts, without_values,
    write_project_parts,
};
pub(crate) use reach::{distrust, ensure_reachable, is_of_git, may_change, note_since};
#[cfg(test)]
pub(crate) use write_back::composed_services;
pub(crate) use write_back::{
    Unheld, UnheldKind, absent_folders, files_of, retain_unmade, services_last_sent,
    services_to_send, unheld_note,
};

pub(crate) use projection::{
    OwnFiles, PlainStamps, ToldPlace, class_in_sidecar, files_of_service, filters_from_files,
    goes_by_its_name, maps_into_service, metadata_files_in, names_its_folder, note_how_read,
    own_files, plain_stamps_below, projection_source_owner_paths, read_folder,
    rewrite_staged_stores, services_of_source, services_of_sources, stage_pushed, stage_some,
    stage_to_build, stage_to_read,
};
use projection::{
    adapter_target_script_path, compile_projection, file_target_destination, is_metadata_sidecar,
    metadata_sidecar_target, nested_project_targets, path_is_ignored, sync_rule_instance_name,
    target_segments,
};
pub use projection::{
    compiled_files_to_studio_filters, compiled_files_to_studio_ignore_unknown_targets, map_sources,
    nothing_to_build, project_requires_temporary_stage, project_structural_store,
    project_structural_store_path, stage_captured, stage_one_service, stage_project,
    stage_project_cached, staged_target_is_declarative, unbuilt_sources_note,
};
#[cfg(test)]
pub(crate) use syncback::parts_of_mapped;
pub(crate) use syncback::{
    PushedServices, is_nested_project_path, mirrored_store, projected_settings_writes,
    syncback_project_projection,
};
use syncback::{
    build_adapters, plan_adapter_syncback, projection_instance_paths,
    stage_adapter_syncback_projection, watch_adapters,
};
pub use syncback::{syncback_project_adapters, syncback_project_adapters_from_root};
pub(crate) use validation::{validate_project, validate_project_header, validate_project_targets};

pub const PROJECT_FILE_NAME: &str = "renium.project.jsonc";
pub const PROJECT_JSON_FILE_NAME: &str = "renium.project.json";
pub const PROJECT_SCHEMA_VERSION: u32 = 1;
pub const PROJECT_SCHEMA_URL: &str = "https://raw.githubusercontent.com/Superwheat/renium/main/tools/renium/schemas/renium.project.schema.json";
/// The namings by the folder they hold for, as `naming_key` writes it.
static SCRIPT_NAMING_CACHE: LazyLock<Mutex<AHashMap<OsString, Arc<ProjectScriptNaming>>>> =
    LazyLock::new(Mutex::default);
static GLOB_MATCHER_CACHE: OnceLock<Mutex<HashMap<String, Arc<GlobMatcher>>>> = OnceLock::new();
type ProjectionCacheEntry = Arc<Mutex<Option<CachedProjection>>>;
/// Every file and folder a staged copy was built from, as it was on disk
/// then. An entry is named by its source root and its path below that root,
/// so two spellings of the project folder name the same entries.
#[derive(Clone, Serialize, Deserialize)]
struct ProjectionInputs {
    /// When the first of them was looked at.
    taken: SystemTime,
    roots: HashMap<String, PathBuf>,
    stamps: HashMap<(String, PathBuf), ProjectionInputStamp, ahash::RandomState>,
    /// The length and the time of each file whose stamp is its digest.
    digested: HashMap<(String, PathBuf), ProjectionInputStamp, ahash::RandomState>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum ProjectionInputStamp {
    Directory,
    File(u64, Option<SystemTime>),
    /// The digest of what the file holds: of one that is written anew for each
    /// push its times say nothing.
    Holds([u8; 32]),
}
static PROJECTION_CACHE: OnceLock<Mutex<HashMap<PathBuf, ProjectionCacheEntry>>> = OnceLock::new();

/// Ends what this process keeps of staged copies, as it ends itself.
pub(crate) fn leave_staged_copies() {
    crate::snapshot::export::drop_sent_stages();
    drop_projection_cache();
}

/// Leaves the kept copies that no command reads to the next one, or the next
/// process.
pub(crate) fn drop_projection_cache() -> usize {
    let Some(cache) = PROJECTION_CACHE.get() else {
        return 0;
    };
    let entries = std::mem::take(&mut *cache.lock_recover());
    for (project, entry) in &entries {
        let kept = entry.try_lock().ok().and_then(|mut kept| kept.take());
        if let Some(kept) = kept {
            // One that cannot be left is composed again when it is needed.
            _ = left_copy::leave(project, kept);
        }
    }
    entries.len()
}

/// Leaves one project's kept staged copy as a process does when it ends, and
/// tells where.
#[cfg(test)]
pub(crate) fn leave_projection(project: &Path) -> PathBuf {
    let key = fs::canonicalize(project).unwrap_or_else(|_| project.to_path_buf());
    let cache = PROJECTION_CACHE.get();
    let entry = cache.and_then(|cache| cache.lock_recover().remove(&key));
    if let Some(kept) = entry.and_then(|entry| entry.lock_recover().take()) {
        left_copy::leave(&key, kept).unwrap();
    }
    left_copy::place(&key)
}

/// Drops one project's kept staged copy, so its next staging starts from
/// nothing.
#[cfg(test)]
pub(crate) fn forget_projection(project: &Path) {
    let key = fs::canonicalize(project).unwrap_or_else(|_| project.to_path_buf());
    let entry = PROJECTION_CACHE
        .get()
        .and_then(|cache| cache.lock_recover().remove(&key));
    drop(entry.and_then(|entry| entry.lock_recover().take()));
    _ = fs::remove_dir_all(left_copy::place(&key));
}

thread_local! {
    static NESTED_STAGE_STACK: RefCell<HashSet<PathBuf>> = RefCell::new(HashSet::new());
    static STAGE_RECORDS: RefCell<Vec<StageRecord>> = const { RefCell::new(Vec::new()) };
    static PROJECT_TARGET_STACK: RefCell<Vec<(Vec<String>, Vec<usize>)>> = const { RefCell::new(Vec::new()) };
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ProjectTarget {
    Shorthand(String),
    Structured {
        segments: Vec<String>,
        #[serde(default)]
        ordinals: Vec<usize>,
    },
}

impl ProjectTarget {
    fn from_parts(segments: Vec<String>, ordinals: Vec<usize>) -> Self {
        Self::Structured { segments, ordinals }
    }

    pub fn segments(&self) -> Vec<String> {
        match self {
            Self::Shorthand(value) => value.split('.').map(str::to_string).collect(),
            Self::Structured { segments, .. } => segments.clone(),
        }
    }

    pub fn ordinals(&self) -> Vec<usize> {
        match self {
            Self::Shorthand(_) => Vec::new(),
            Self::Structured { ordinals, .. } => ordinals.clone(),
        }
    }

    fn key(&self) -> String {
        serde_json::to_string(&(self.segments(), self.ordinals()))
            .expect("project targets are JSON-serializable")
    }

    fn with_prefix(&self, prefix: &[String]) -> Self {
        let mut segments = prefix.to_vec();
        let own_segments = self.segments();
        segments.extend(own_segments.iter().cloned());
        let mut ordinals = active_target_ordinals(prefix);
        if ordinals.is_empty() {
            ordinals.resize(prefix.len(), 1);
        }
        let mut own_ordinals = self.ordinals();
        if own_ordinals.is_empty() {
            own_ordinals.resize(own_segments.len(), 1);
        }
        ordinals.extend(own_ordinals);
        Self::Structured { segments, ordinals }
    }
}

fn target_is_within(target: &ProjectTarget, parent: &ProjectTarget) -> bool {
    let target_segments = target.segments();
    let parent_segments = parent.segments();
    if target_segments.len() < parent_segments.len()
        || target_segments[..parent_segments.len()] != parent_segments
    {
        return false;
    }
    let target_ordinals = target.ordinals();
    let parent_ordinals = parent.ordinals();
    parent_ordinals
        .iter()
        .enumerate()
        .all(|(index, ordinal)| target_ordinals.get(index).copied().unwrap_or(1) == *ordinal)
}

fn targets_are_equal(left: &ProjectTarget, right: &ProjectTarget) -> bool {
    let left_ordinals = left.ordinals();
    let right_ordinals = right.ordinals();
    left.segments() == right.segments()
        && left_ordinals
            .iter()
            .enumerate()
            .all(|(index, ordinal)| right_ordinals.get(index).copied().unwrap_or(1) == *ordinal)
        && right_ordinals
            .iter()
            .enumerate()
            .all(|(index, ordinal)| left_ordinals.get(index).copied().unwrap_or(1) == *ordinal)
}

impl fmt::Display for ProjectTarget {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Shorthand(value) => formatter.write_str(value),
            Self::Structured { segments, ordinals } => {
                formatter.write_str(&segments.join("."))?;
                if !ordinals.is_empty() {
                    write!(formatter, "@{ordinals:?}")?;
                }
                Ok(())
            }
        }
    }
}

fn with_project_target<T>(
    target: &ProjectTarget,
    operation: impl FnOnce(&[String]) -> Result<T>,
) -> Result<T> {
    validate_instance_target(target, "target")?;
    let segments = target.segments();
    let ordinals = target.ordinals();
    with_target_parts(&segments, &ordinals, operation)
}

fn with_target_parts<T>(
    segments: &[String],
    ordinals: &[usize],
    operation: impl FnOnce(&[String]) -> Result<T>,
) -> Result<T> {
    PROJECT_TARGET_STACK.with(|stack| {
        stack
            .borrow_mut()
            .push((segments.to_vec(), ordinals.to_vec()))
    });
    let result = operation(segments);
    PROJECT_TARGET_STACK.with(|stack| {
        stack.borrow_mut().pop();
    });
    result
}

/// Stages without what this thread is staging already: one that waits for the
/// files of one service may begin with another.
fn staged_apart<T>(work: impl FnOnce() -> T) -> T {
    let (nested, targets) = (NESTED_STAGE_STACK.take(), PROJECT_TARGET_STACK.take());
    let staged = work();
    NESTED_STAGE_STACK.set(nested);
    PROJECT_TARGET_STACK.set(targets);
    staged
}

fn active_target_ordinals(target: &[String]) -> Vec<usize> {
    PROJECT_TARGET_STACK.with(|stack| {
        stack
            .borrow()
            .iter()
            .rev()
            .find(|(segments, _)| target.starts_with(segments))
            .map(|(segments, ordinals)| {
                if segments == target {
                    return ordinals.clone();
                }
                let mut output = ordinals.clone();
                if output.is_empty() && !segments.is_empty() {
                    output.resize(segments.len(), 1);
                }
                output.resize(target.len(), 1);
                output
            })
            .unwrap_or_default()
    })
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    value == &T::default()
}

fn is_default_source_root(path: &PathBuf) -> bool {
    path == Path::new("src")
}

fn is_empty_json_object(value: &Value) -> bool {
    value.as_object().is_some_and(Map::is_empty)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct ReniumProject {
    #[serde(rename = "$schema", skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    pub schema_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The Rojo project file beside this one that says which files become
    /// which instances, so that Rojo and Renium go by the same.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rojo_project: Option<PathBuf>,
    #[serde(skip_serializing_if = "is_default_source_root")]
    pub source_root: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_target: Option<ProjectTarget>,
    /// The source root is a Rojo `$path` that may be missing, and with it the
    /// instance the project describes.
    #[serde(skip)]
    pub optional_root: bool,
    /// A Rojo tree without a `$path` of its own, which names every source.
    #[serde(skip)]
    pub names_its_sources: bool,
    /// The nodes of that tree whose `$path` is their place in the source root,
    /// which goes without saying otherwise.
    #[serde(skip)]
    pub at_their_place: Vec<Vec<String>>,
    #[serde(skip_serializing_if = "is_default")]
    pub root: ProjectNode,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub tree: BTreeMap<String, ProjectNode>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mounts: Vec<ProjectMount>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub adapters: Vec<AdapterSpec>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sync_rules: Vec<SyncRule>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub glob_ignore_paths: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<FilterRule>,
    /// The published places the project syncs with, any where it is missing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serve_place_ids: Option<Vec<i64>>,
    /// Published places the project never syncs with.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blocked_place_ids: Vec<i64>,
    #[serde(skip_serializing_if = "is_default")]
    pub script_extension: ScriptExtensionPolicy,
    #[serde(skip_serializing_if = "is_default")]
    pub export_naming: ExportNaming,
    #[serde(skip_serializing_if = "is_empty_json_object")]
    pub settings: Value,
}

/// The source root of a project whose tree maps the usual one, or has none.
const SOURCES_APART: &str = "services";

impl ReniumProject {
    /// A Rojo project with what this one, which goes by it, says beside it.
    fn on_top_of(self, rojo: Self) -> Self {
        fn both<T>(mut first: Vec<T>, then: Vec<T>) -> Vec<T> {
            first.extend(then);
            first
        }
        Self {
            name: self.name.or(rojo.name),
            source_root: match is_default_source_root(&self.source_root) {
                true => rojo.source_root,
                false => self.source_root,
            },
            build_target: self.build_target.or(rojo.build_target),
            optional_root: rojo.optional_root,
            root: rojo.root,
            tree: rojo.tree,
            mounts: both(rojo.mounts, self.mounts),
            adapters: both(rojo.adapters, self.adapters),
            sync_rules: both(rojo.sync_rules, self.sync_rules),
            glob_ignore_paths: both(rojo.glob_ignore_paths, self.glob_ignore_paths),
            filters: both(rojo.filters, self.filters),
            export_naming: match is_default(&self.export_naming) {
                true => rojo.export_naming,
                false => self.export_naming,
            },
            serve_place_ids: self.serve_place_ids.or(rojo.serve_place_ids),
            blocked_place_ids: both(rojo.blocked_place_ids, self.blocked_place_ids),
            ..self
        }
    }

    /// Why this project does not go into the published place `place_id`, if
    /// it does not. One that is not published has no ID.
    pub(crate) fn refuses_place(&self, place_id: i64) -> Option<&'static str> {
        let named = |ids: &[i64]| ids.contains(&place_id);
        if place_id == 0 {
            None
        } else if named(&self.blocked_place_ids) {
            Some("blockedPlaceIds names it")
        } else if self
            .serve_place_ids
            .as_deref()
            .is_some_and(|ids| !named(ids))
        {
            Some("servePlaceIds does not name it")
        } else {
            None
        }
    }

    /// The folder that has all files of a project in another one at `root`,
    /// which may reach beside its own folder (`../node_modules`) but not out of
    /// the project around it. Its paths then start there. None where its own
    /// folder has them.
    fn around_its_files(&mut self, root: &Path) -> Option<PathBuf> {
        fn plain(path: &Path) -> PathBuf {
            let mut plain = PathBuf::new();
            for part in path.components() {
                match part {
                    Component::CurDir => {}
                    Component::ParentDir if plain.file_name().is_some() => _ = plain.pop(),
                    part => plain.push(part),
                }
            }
            plain
        }
        fn in_children(
            children: &mut BTreeMap<String, Value>,
            change: &mut dyn FnMut(&mut PathBuf),
        ) {
            for child in children.values_mut() {
                if let Ok(mut node) = serde_json::from_value::<ProjectNode>(child.clone()) {
                    in_node(&mut node, change);
                    *child = json!(node);
                }
            }
        }
        fn in_node(node: &mut ProjectNode, change: &mut dyn FnMut(&mut PathBuf)) {
            node.path.iter_mut().for_each(&mut *change);
            in_children(&mut node.children, change);
        }
        let mut each = |change: &mut dyn FnMut(&mut PathBuf)| {
            change(&mut self.source_root);
            self.tree
                .values_mut()
                .for_each(|node| in_node(node, change));
            let mounts = self.mounts.iter_mut().map(|mount| &mut mount.source);
            let adapters = self.adapters.iter_mut().map(|adapter| &mut adapter.source);
            mounts.chain(adapters).for_each(change);
        };
        let mut above = 0;
        each(&mut |path| {
            let parts = plain(path);
            let up = parts
                .components()
                .take_while(|part| *part == Component::ParentDir);
            above = above.max(up.count());
        });
        let own = absolute_path(root);
        let around = own.ancestors().nth(above).filter(|_| above > 0)?;
        let is_within = around.ancestors().any(|folder| {
            matches!(renium_project_file(folder), Ok(Some(_)))
                || default_project_in(folder).is_some()
        });
        let below = own.strip_prefix(around).ok().filter(|_| is_within)?;
        each(&mut |path| {
            if path.is_relative() {
                *path = plain(&below.join(&*path));
            }
        });
        for glob in &mut self.glob_ignore_paths {
            let (not, pattern) = match glob.strip_prefix('!') {
                Some(pattern) => ("!", pattern),
                None => ("", glob.as_str()),
            };
            if !pattern.starts_with("**/") {
                *glob = format!("{not}{}/{pattern}", path_slash(below));
            }
        }
        Some(around.to_path_buf())
    }

    /// Moves the folders of the services out of a source root that the tree or
    /// a mount maps to an instance, which would get their scripts too.
    fn keep_services_apart(&mut self) {
        let nodes = project_tree_nodes(&self.tree).into_iter();
        let covers = |source: &Path| {
            let source = source.strip_prefix(".").unwrap_or(source);
            !source.as_os_str().is_empty() && self.source_root.starts_with(source)
        };
        if nodes
            .filter_map(|(_, node)| node.path)
            .any(|path| covers(&path))
            || self.mounts.iter().any(|mount| covers(&mount.source))
        {
            self.source_root = PathBuf::from(SOURCES_APART);
        }
    }

    /// `keep_services_apart` of a Rojo project in the folder `root`, also from
    /// what the project files it maps, and those in them, take. Notes how far
    /// beside the project any of that is.
    fn keep_services_apart_of_libraries(&mut self, root: &Path) {
        self.keep_services_apart();
        let services = absolute_path(&root.join(&self.source_root));
        let own = absolute_path(root);
        let (mut holds_services, mut reach) = (false, 0);
        let mut read = HashSet::new();
        let mut parts = parts_of(self, &[], root);
        while let Some(part) = parts.pop() {
            let source = absolute_path(&part.root.join(&part.source));
            let (at, _) = resolve_by_name(&source);
            let above = own.ancestors().position(|folder| at.starts_with(folder));
            reach = reach.max(above.unwrap_or_default());
            // What is wrong with it is told where the project is put together.
            if is_nested_project_path(&source)
                && read.insert(source.clone())
                && let Ok((library, root)) = load_instance_project(&source)
            {
                parts.extend(parts_of(&library, &[], &root));
                parts.push(MappedPart {
                    source: library.source_root,
                    root,
                    ..part
                });
            } else {
                holds_services |= services.starts_with(&source);
            }
        }
        if holds_services {
            self.source_root = PathBuf::from(SOURCES_APART);
        }
        note_reach(&own, reach);
    }
}

impl ReniumProject {
    /// Takes what a place holds beside the files as well, wherever the tree
    /// says to leave it alone.
    pub(crate) fn take_unknown_instances(&mut self) {
        fn take(node: &mut Value) {
            if let Value::Object(fields) = node {
                fields.remove("$ignoreUnknownInstances");
                fields.values_mut().for_each(take);
            }
        }
        self.root.ignore_unknown_instances = None;
        for node in self.tree.values_mut() {
            node.ignore_unknown_instances = None;
            node.children.values_mut().for_each(take);
        }
    }
}

impl Default for ReniumProject {
    fn default() -> Self {
        Self {
            schema: Some(PROJECT_SCHEMA_URL.to_string()),
            schema_version: PROJECT_SCHEMA_VERSION,
            name: None,
            rojo_project: None,
            source_root: PathBuf::from("src"),
            build_target: None,
            optional_root: false,
            names_its_sources: false,
            at_their_place: Vec::new(),
            root: ProjectNode::default(),
            tree: BTreeMap::new(),
            mounts: Vec::new(),
            adapters: Vec::new(),
            sync_rules: Vec::new(),
            glob_ignore_paths: Vec::new(),
            filters: Vec::new(),
            serve_place_ids: None,
            blocked_place_ids: Vec::new(),
            script_extension: ScriptExtensionPolicy::default(),
            export_naming: ExportNaming::default(),
            settings: Value::Object(Map::new()),
        }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ProjectNode {
    #[serde(rename = "$id", skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(rename = "$path", skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    #[serde(rename = "$className", skip_serializing_if = "Option::is_none")]
    pub class_name: Option<String>,
    #[serde(rename = "$properties", skip_serializing_if = "Map::is_empty")]
    pub properties: Map<String, Value>,
    #[serde(rename = "$attributes", skip_serializing_if = "Map::is_empty")]
    pub attributes: Map<String, Value>,
    #[serde(rename = "$tags", skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(
        rename = "$ignoreUnknownInstances",
        skip_serializing_if = "Option::is_none"
    )]
    pub ignore_unknown_instances: Option<bool>,
    #[serde(flatten)]
    pub children: BTreeMap<String, Value>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectMount {
    pub source: PathBuf,
    pub target: ProjectTarget,
    #[serde(default, skip_serializing_if = "is_default")]
    pub ownership: MountOwnership,
    #[serde(default, skip_serializing_if = "is_default")]
    pub optional: bool,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum MountOwnership {
    #[default]
    Exclusive,
    Overlay,
    ReadOnly,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdapterSpec {
    pub source: PathBuf,
    pub target: ProjectTarget,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub direction: AdapterDirection,
    #[serde(default, skip_serializing_if = "is_default")]
    pub generated: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncRule {
    pub pattern: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude: Option<String>,
    #[serde(rename = "use")]
    pub middleware: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suffix: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum AdapterDirection {
    #[default]
    ToProject,
    FromProject,
    TwoWay,
}

#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct FilterRule {
    #[serde(skip_serializing_if = "is_default")]
    pub action: FilterAction,
    #[serde(skip_serializing_if = "is_default")]
    pub direction: FilterDirection,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub glob: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    /// A class with all that inherit from it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_a: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attribute: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub property: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum FilterAction {
    Include,
    #[default]
    Ignore,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum FilterDirection {
    #[default]
    Both,
    StudioToFiles,
    FilesToStudio,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ScriptExtensionPolicy {
    #[default]
    Preserve,
    Luau,
    Lua,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct ExportNaming {
    pub server_suffix: String,
    pub client_suffix: String,
    pub module_suffix: String,
    pub plugin_suffix: String,
    pub client_run_context_suffix: String,
    pub server_run_context: ServerRunContext,
}

/// The RunContext a Script gets that is made from a file with the
/// `serverSuffix`.
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub enum ServerRunContext {
    #[default]
    Legacy,
    Server,
}

impl ServerRunContext {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Legacy => "Legacy",
            Self::Server => "Server",
        }
    }
}

impl Default for ExportNaming {
    fn default() -> Self {
        Self {
            server_suffix: ".server".to_string(),
            client_suffix: ".client".to_string(),
            module_suffix: String::new(),
            plugin_suffix: ".plugin".to_string(),
            client_run_context_suffix: ".run-client".to_string(),
            server_run_context: ServerRunContext::Legacy,
        }
    }
}

impl ExportNaming {
    /// The names of a Rojo project with `emitLegacyScripts` off: `.client`
    /// and `.server` files are Scripts that run by their RunContext.
    fn without_legacy_scripts() -> Self {
        Self {
            client_suffix: ".local".to_string(),
            client_run_context_suffix: ".client".to_string(),
            server_run_context: ServerRunContext::Server,
            ..Self::default()
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ProjectScriptNaming {
    pub extension: ScriptExtensionPolicy,
    pub server_suffix: String,
    pub client_suffix: String,
    pub module_suffix: String,
    pub plugin_suffix: String,
    pub client_run_context_suffix: String,
    pub server_run_context: ServerRunContext,
    /// A script in a folder of its own stays there when it loses its children
    /// too: the project maps these files, and a library in them may map that
    /// folder.
    #[serde(default)]
    pub keeps_folders: bool,
    /// Each file of one name is an instance, as Rojo has it.
    #[serde(default)]
    pub apart: bool,
}

impl ProjectScriptNaming {
    fn from_export(extension: ScriptExtensionPolicy, naming: ExportNaming) -> Self {
        Self {
            extension,
            server_suffix: naming.server_suffix,
            client_suffix: naming.client_suffix,
            module_suffix: naming.module_suffix,
            plugin_suffix: naming.plugin_suffix,
            client_run_context_suffix: naming.client_run_context_suffix,
            server_run_context: naming.server_run_context,
            keeps_folders: false,
            apart: false,
        }
    }
}

impl Default for ProjectScriptNaming {
    fn default() -> Self {
        Self::from_export(ScriptExtensionPolicy::Preserve, ExportNaming::default())
    }
}

#[derive(Args)]
pub struct FmtProjectArgs {
    #[arg(help = "Project file (default: the one of this folder)")]
    pub project: Option<PathBuf>,
    #[arg(long, help = "Change nothing and fail where it is not formatted")]
    pub check: bool,
}

#[derive(Args)]
pub struct ExplainPathArgs {
    #[arg(help = "File or folder of the project")]
    pub path: PathBuf,
    #[arg(long, help = "Project file (default: the one of this folder)")]
    pub project: Option<PathBuf>,
    #[arg(long, help = "Print the JSON over several lines")]
    pub pretty: bool,
}

#[derive(Args)]
pub struct ConfigArgs {
    #[command(subcommand)]
    pub command: ConfigCommand,
}

#[derive(Subcommand)]
pub enum ConfigCommand {
    /// Print one setting, or all of them.
    Get(ConfigGetArgs),
    /// Change a setting.
    Set(ConfigSetArgs),
    /// Go back to the default of a setting.
    Unset(ConfigUnsetArgs),
    /// Go back to the defaults of a whole settings file.
    Reset(ConfigScopeArgs),
    /// List every setting with its value.
    List(ConfigListArgs),
    /// Open a settings file in the editor.
    Edit(ConfigScopeArgs),
    /// Print where a settings file is.
    Path(ConfigScopeArgs),
    /// Print the settings that were changed as JSON.
    Export(ConfigExportArgs),
}

#[derive(Args)]
pub struct ConfigGetArgs {
    #[arg(help = "Setting to print; all of them when left out")]
    pub key: Option<String>,
    #[arg(long, value_enum, default_value_t = ConfigScope::Merged, help = READ_HELP)]
    pub scope: ConfigScope,
    #[arg(long, default_value = ".", help = "Project folder")]
    pub root: PathBuf,
}

const READ_HELP: &str = "Whose settings; merged is what holds here";

const SCOPE_HELP: &str =
    "How far the setting reaches: the place, or every place for the ones of Studio itself";

#[derive(Args)]
pub struct ConfigSetArgs {
    #[arg(help = "Setting, or KEY=VALUE as `rbx cfg list` prints it")]
    pub key: String,
    #[arg(help = "New value; a list as A,B", allow_hyphen_values = true)]
    pub value: Option<String>,
    #[arg(long, value_enum, help = SCOPE_HELP)]
    pub scope: Option<ConfigScope>,
    #[arg(long, default_value = ".", help = "Project folder")]
    pub root: PathBuf,
}

#[derive(Args)]
pub struct ConfigUnsetArgs {
    #[arg(help = "Setting")]
    pub key: String,
    #[arg(long, value_enum, help = SCOPE_HELP)]
    pub scope: Option<ConfigScope>,
    #[arg(long, default_value = ".", help = "Project folder")]
    pub root: PathBuf,
}

#[derive(Args)]
pub struct ConfigScopeArgs {
    #[arg(long, value_enum, default_value_t = ConfigScope::Place, help = "Whose settings file")]
    pub scope: ConfigScope,
    #[arg(long, default_value = ".", help = "Project folder")]
    pub root: PathBuf,
}

#[derive(Args)]
pub struct ConfigListArgs {
    #[arg(long, value_enum, default_value_t = ConfigScope::Merged, help = READ_HELP)]
    pub scope: ConfigScope,
    #[arg(long, default_value = ".", help = "Project folder")]
    pub root: PathBuf,
    #[arg(long, help = "Name the file that each value comes from")]
    pub origins: bool,
}

#[derive(Args)]
pub struct ConfigExportArgs {
    #[arg(short, long, help = "File to write instead of printing")]
    pub output: Option<PathBuf>,
    #[arg(long, default_value = ".", help = "Project folder")]
    pub root: PathBuf,
}

#[derive(Clone, Copy, PartialEq, clap::ValueEnum)]
pub enum ConfigScope {
    User,
    Workspace,
    Experience,
    Place,
    Merged,
}

struct ConfigSettingSpec {
    key: &'static str,
    kind: &'static str,
    default_json: Option<&'static str>,
    values: &'static [&'static str],
}

include!(concat!(env!("OUT_DIR"), "/config_settings.rs"));

/// Settings of earlier versions that a settings file can still hold.
const RETIRED_SETTINGS: &[&str] = &[
    "liveSync.conflictResolution",
    "liveSync.diffLinesLimit",
    "playTeleportEnabled",
    "playTeleportNative",
    "runImport",
    "studioLiveSyncPollMs",
];

impl ConfigSettingSpec {
    /// The value a command line gives, in the form `rbx cfg list` prints it or
    /// as JSON; a list also as names with commas between them.
    fn parse(&self, text: &str) -> Result<Value> {
        let json = serde_json::from_str::<Value>(text).ok();
        let value = match (self.kind, json) {
            ("string", Some(Value::String(text))) => Value::String(text),
            ("array", Some(Value::Array(items))) => Value::Array(items),
            ("array", _) => {
                // A shell takes the quotes out of a JSON array.
                let items = text.trim().trim_start_matches('[').trim_end_matches(']');
                let items = items.split(',').map(|item| item.trim().trim_matches('"'));
                items.filter(|item| !item.is_empty()).collect()
            }
            ("boolean" | "number" | "integer", Some(value)) => value,
            _ => Value::String(text.to_string()),
        };
        self.check(&value)?;
        if self.key == "services" {
            let mut named = value
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str);
            named.try_for_each(crate::bytecode::target::check_service)?;
        }
        Ok(value)
    }

    fn check(&self, value: &Value) -> Result<()> {
        let (fits, wanted) = match self.kind {
            "boolean" => (value.is_boolean(), "true or false".to_string()),
            "number" => (value.is_number(), "a number".to_string()),
            "integer" => (
                value.is_i64() || value.is_u64(),
                "a whole number".to_string(),
            ),
            "array" => {
                let items = value.as_array();
                let fits = items.is_some_and(|items| items.iter().all(Value::is_string));
                (fits, "a list of names".to_string())
            }
            _ if self.values.is_empty() => (value.is_string(), "text".to_string()),
            _ => {
                let value = value.as_str();
                let fits = value.is_some_and(|value| self.values.contains(&value));
                (fits, format!("one of {}", self.values.join(", ")))
            }
        };
        if !fits {
            bail!("{} takes {wanted}, as in {}", self.key, self.example());
        }
        Ok(())
    }

    fn example(&self) -> String {
        let default = self.default_json.map(serde_json::from_str::<Value>);
        let value = match default {
            Some(Ok(Value::Array(items))) => {
                let items = items.iter().filter_map(Value::as_str).take(2);
                items.collect::<Vec<_>>().join(",")
            }
            Some(Ok(Value::String(text))) if !text.is_empty() => text,
            Some(Ok(value)) if !value.is_string() => value.to_string(),
            _ => "VALUE".to_string(),
        };
        format!("`rbx cfg set {} {value}`", self.key)
    }
}

/// The setting a full key names. One that lacks its group or is misspelled is
/// an error with the key it means.
fn config_setting(key: &str) -> Result<&'static ConfigSettingSpec> {
    if let Some(setting) = CONFIG_SETTING_SPECS.iter().find(|spec| spec.key == key) {
        return Ok(setting);
    }
    let leaf = |key: &'static str| key.rsplit('.').next().unwrap_or(key);
    let keys = || CONFIG_SETTING_SPECS.iter().map(|spec| spec.key);
    let mut meant = keys()
        .filter(|full| full.eq_ignore_ascii_case(key) || leaf(full).eq_ignore_ascii_case(key))
        .collect::<Vec<_>>();
    if meant.is_empty() {
        let wanted = key.rsplit('.').next().unwrap_or(key);
        let near = crate::bytecode::closest_property_names(wanted, keys().map(leaf));
        meant.extend(keys().filter(|full| near.iter().any(|near| near == leaf(full))));
    }
    if meant.is_empty() {
        bail!("Unknown setting '{key}'; `rbx cfg list` prints every setting");
    }
    bail!(
        "Unknown setting '{key}'; did you mean {}?",
        meant.join(" or ")
    )
}

#[derive(Args)]
pub struct AdaptersArgs {
    #[command(subcommand)]
    pub command: AdaptersCommand,
}

#[derive(Subcommand)]
pub enum AdaptersCommand {
    #[command(about = "Check `adapters` in the project file")]
    Validate(AdapterProjectArgs),
    #[command(about = "Write what the adapters make of their source files")]
    Build(AdapterBuildArgs),
    #[command(about = "Write instance edits back into the source files of two-way adapters")]
    Syncback(AdapterSyncbackArgs),
    #[command(about = "Build again whenever a source file changes")]
    Watch(AdapterWatchArgs),
}

#[derive(Args)]
pub struct AdapterProjectArgs {
    #[arg(long, help = "Project file or folder [default: the current one]")]
    pub project: Option<PathBuf>,
}

#[derive(Args)]
pub struct AdapterBuildArgs {
    #[arg(long, help = "Project file or folder [default: the current one]")]
    pub project: Option<PathBuf>,
    #[arg(long, help = "Write nothing, and fail when something is out of date")]
    pub check: bool,
}

#[derive(Args)]
pub struct AdapterSyncbackArgs {
    #[arg(long, help = "Project file or folder [default: the current one]")]
    pub project: Option<PathBuf>,
    #[arg(
        long,
        conflicts_with = "preview",
        help = "Write nothing, and fail when a source is out of date"
    )]
    pub check: bool,
    #[arg(long, help = "Show what would change")]
    pub preview: bool,
}

#[derive(Args)]
pub struct AdapterWatchArgs {
    #[arg(long, help = "Project file or folder [default: the current one]")]
    pub project: Option<PathBuf>,
    #[arg(
        long,
        default_value_t = 250,
        help = "Milliseconds between two looks at the files"
    )]
    pub interval_ms: u64,
}

#[derive(Args)]
pub struct ImportRojoArgs {
    #[arg(
        help = "Rojo project file, or a folder that holds one (default: the current folder)",
        value_name = "PATH"
    )]
    pub path: Option<PathBuf>,
    #[arg(
        long,
        conflicts_with = "apply",
        help = "Print the converted project instead of writing it"
    )]
    pub preview: bool,
    #[arg(long, help = "Write renium.project.jsonc next to the Rojo project")]
    pub apply: bool,
    #[arg(
        short,
        long,
        value_name = "PATH",
        help = "Write the converted project to this file beside the Rojo project"
    )]
    pub output: Option<PathBuf>,
    #[arg(
        long,
        help = "Replace an existing renium.project.jsonc that differs from the conversion"
    )]
    pub force: bool,
}

#[derive(Serialize)]
struct ProjectionEntry {
    id: String,
    kind: String,
    source: String,
    target: String,
    ownership: Option<MountOwnership>,
    direction: Option<AdapterDirection>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CompiledProjection {
    schema_version: u32,
    project: String,
    entries: Vec<ProjectionEntry>,
}

/// Fields it does not know are passed over, as Rojo does.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct MetadataSidecar {
    #[serde(rename = "$schema")]
    _schema: Option<String>,
    schema_version: Option<u32>,
    #[serde(rename = "$id", alias = "id")]
    id: Option<String>,
    #[serde(rename = "$className", alias = "className")]
    class_name: Option<String>,
    #[serde(rename = "$properties", alias = "properties")]
    properties: Map<String, Value>,
    #[serde(rename = "$attributes", alias = "attributes")]
    attributes: Map<String, Value>,
    #[serde(rename = "$tags", alias = "tags")]
    tags: Option<Vec<String>>,
    #[serde(rename = "$ignoreUnknownInstances", alias = "ignoreUnknownInstances")]
    ignore_unknown_instances: Option<bool>,
}

#[derive(Clone)]
pub struct LoadedProject {
    pub path: PathBuf,
    pub root: PathBuf,
    pub project: ReniumProject,
    owners: projection::KnownOwners,
}

impl LoadedProject {
    pub(crate) fn new(path: PathBuf, root: PathBuf, project: ReniumProject) -> Self {
        Self {
            path,
            root,
            project,
            owners: Default::default(),
        }
    }

    /// The file with the tree of the project: the Rojo project where the
    /// project goes by one.
    pub(crate) fn tree_file(&self) -> Cow<'_, Path> {
        match &self.project.rojo_project {
            Some(file) => Cow::Owned(self.root.join(file)),
            None => Cow::Borrowed(&self.path),
        }
    }

    /// The files that say how the project is laid out.
    pub(crate) fn own_files(&self) -> BTreeSet<PathBuf> {
        BTreeSet::from([self.path.clone(), self.tree_file().into_owned()])
    }

    /// Whether Rojo reads the tree of the project too.
    pub(crate) fn shares_with_rojo(&self) -> bool {
        is_rojo_project(&self.tree_file())
    }

    /// What this project in another one takes in from outside of the folder that
    /// it stands for.
    fn sources_elsewhere(&self) -> Vec<PathBuf> {
        let folder = self.path.parent().map(absolute_path).unwrap_or_default();
        let is_folder = self.path.file_name().is_some_and(is_default_project);
        if is_folder && absolute_path(&self.root) == folder {
            return Vec::new();
        }
        let mut sources = projection::source_paths(self);
        if !self.project.names_its_sources {
            sources.push(absolute_path(&self.root.join(&self.project.source_root)));
        }
        sources.retain(|source| !is_folder || !source.starts_with(&folder));
        sources
    }

    /// Whether a mapped folder has no part of another one inside it. In a Rojo
    /// project it has, and the files there stand in both places.
    fn keeps_sources_apart(&self) -> bool {
        !self.shares_with_rojo()
    }

    /// Whether what Studio holds goes back into the file of `adapter`. A Rojo
    /// project tells no direction.
    pub(crate) fn takes_back(&self, adapter: &AdapterSpec) -> bool {
        let is_reversible = || adapter_format(adapter).is_ok_and(|it| it.is_reversible());
        adapter.direction != AdapterDirection::ToProject
            || self.shares_with_rojo() && is_reversible()
    }
}

pub struct ProjectionStage {
    root: PathBuf,
    /// The copy the project is staged in; none where its source root serves.
    copy: Option<Arc<StageRoot>>,
    services: BTreeMap<String, Arc<StageRecord>>,
    /// The services that are read in the project's own folders and stores, as
    /// nothing is composed for them.
    own: HashMap<String, PathBuf>,
    /// How many files each service had as `dated` found them; none of a stage
    /// that is not written back.
    dated: BTreeMap<String, usize>,
    /// Where the copy is kept for the next stage.
    kept: Option<ProjectionCacheEntry>,
}

/// Scripts by their ids, each with a class and a RunContext.
pub(crate) type ScriptKinds = HashMap<String, (String, Option<Value>)>;

/// Gives the instances of `document` that are in `kinds` the kinds they have
/// there.
pub(crate) fn turn_back(document: &mut SettingsBytecode, kinds: &ScriptKinds) {
    if kinds.is_empty() {
        return;
    }
    for instance in &mut document.instances {
        if let Some((class, context)) = kinds.get(&instance.settings_id) {
            instance.class_name.clone_from(class);
            instance.properties.remove("RunContext");
            let context = context
                .clone()
                .map(|context| ("RunContext".into(), context));
            instance.properties.extend(context);
        }
    }
}

/// What staging a service found, beside what it wrote into the copy.
#[derive(Default, Serialize, Deserialize)]
struct StageRecord {
    transforms: Vec<ProjectionTransform>,
    /// What the metadata sidecars give of the instances they describe.
    sidecars: Vec<ProjectionFieldOwner>,
    /// Metadata sidecars whose instance the project does not have.
    orphans: Vec<PathBuf>,
    identities: HashMap<String, ProjectionIdentity>,
    /// The hash of the bytes each store of the project was read from.
    stores: BTreeMap<PathBuf, [u8; 32]>,
    /// Instances no store of the project holds yet, such as those of new
    /// script files.
    adopted: HashSet<String>,
    /// Scripts whose file makes them another kind than their store has, each with
    /// its class and RunContext there.
    #[serde(default)]
    turned: ScriptKinds,
    /// Instances whose RunContext the project or a metadata file gives.
    #[serde(skip)]
    contexts: HashSet<String>,
    /// Instances that have the folder of their name, as they are projects of
    /// their own with others beside them.
    #[serde(skip)]
    of_projects: HashSet<String>,
    /// The scripts of the copy that no source has as they stand there, such as
    /// those of a model, by their places in it.
    made: BTreeSet<PathBuf>,
    /// The files that gave those of these that stand beside others of their
    /// name, by the places of the scripts.
    #[serde(default)]
    given: BTreeMap<PathBuf, PathBuf>,
    /// The folders that are projects of their own beside others of their name,
    /// by their project files, each with its target.
    #[serde(default)]
    projects: Vec<(PathBuf, Vec<String>)>,
    /// All folders that are projects of their own, each with its target.
    #[serde(skip)]
    folder_projects: Vec<(PathBuf, Vec<String>)>,
    /// What the projects in it take in from outside of their folders.
    #[serde(default)]
    elsewhere: BTreeSet<PathBuf>,
    /// The other services its files refer to by path.
    outward: BTreeSet<String>,
    /// Whether they refer to an instance by a Rojo id that this service does
    /// not have.
    #[serde(default)]
    outward_by_id: bool,
    /// Whether the staged store is more than the bytes of one store.
    composed: bool,
    /// The staged stores, changed here until the service is complete.
    #[serde(skip)]
    documents: BTreeMap<PathBuf, SettingsBytecode>,
    /// The scripts that stand in the copy already.
    #[serde(skip)]
    standing: HashSet<PathBuf>,
    /// Whether its scripts are left at their sources (`lent`).
    #[serde(skip)]
    lends: bool,
    /// Whether a folder that a file makes a script is one at once.
    #[serde(skip)]
    sends: bool,
    /// Whether it has folders that a file makes scripts, which a copy that
    /// `sends` has as those.
    #[serde(default)]
    leaves_folders: bool,
    /// Whether files of one name are an instance each (`rows_of_folder`).
    apart: bool,
    /// The scripts of the copy that stand for one file or its data, each with
    /// the folder of what is below its instance.
    #[serde(skip)]
    alone: Vec<(PathBuf, PathBuf)>,
    /// The scripts whose rows have other names than they, below its folder.
    scripts: lent::ScriptsOfRows,
}

impl StageRecord {
    /// Has the record name the files of the project at `from` in the one at
    /// `to`, which has the same.
    fn move_files(&mut self, from: &Path, to: &Path) {
        let moved = |file: &Path| file.strip_prefix(from).ok().map(|below| to.join(below));
        let files = (self.transforms.iter_mut().map(|made| &mut made.source))
            .chain(self.sidecars.iter_mut().map(|owner| &mut owner.file))
            .chain(&mut self.orphans)
            .chain(self.given.values_mut())
            .chain(self.projects.iter_mut().map(|(project, _)| project))
            .chain(self.identities.values_mut().map(|held| &mut held.source));
        for file in files {
            if let Some(now) = moved(file) {
                *file = now;
            }
        }
        self.elsewhere = (std::mem::take(&mut self.elsewhere).into_iter())
            .map(|source| moved(&source).unwrap_or(source))
            .collect();
        self.stores = (std::mem::take(&mut self.stores).into_iter())
            .map(|(store, digest)| (moved(&store).unwrap_or(store), digest))
            .collect();
    }
}

/// The folder of a staged copy, there until the last stage in it ends.
struct StageRoot(PathBuf);

/// The project file of each staged copy there is, by the name of its folder,
/// of which there is one.
static STAGED_PROJECTS: Mutex<BTreeMap<OsString, PathBuf>> = Mutex::new(BTreeMap::new());

impl StageRoot {
    fn of(loaded: &LoadedProject, folder: PathBuf) -> Self {
        let copy = Self(folder);
        copy.is_now_of(loaded);
        copy
    }

    fn is_now_of(&self, loaded: &LoadedProject) {
        let name = self.0.file_name().unwrap_or_default().to_os_string();
        let mut projects = STAGED_PROJECTS.lock_recover();
        projects.insert(name, loaded.path.clone());
    }
}

impl Drop for StageRoot {
    fn drop(&mut self) {
        let name = self.0.file_name().unwrap_or_default();
        STAGED_PROJECTS.lock_recover().remove(name);
        lent::take_back_below(&self.0);
        lent::forget_scripts_of_rows(&self.0);
        remove_cached_script_naming(&self.0);
        if self.0.exists() {
            discard_directory(&self.0);
        }
    }
}

#[derive(Serialize, Deserialize)]
struct ProjectionTransform {
    target: Vec<String>,
    source: PathBuf,
    script_class_name: Option<Cow<'static, str>>,
    /// What the file is where it is no script.
    format: Option<AdapterFormat>,
    /// Whether the project names the file, which then has to stay there.
    #[serde(default)]
    is_named: bool,
}

impl ProjectionTransform {
    /// Whether the file is a project of its own, which takes its instances
    /// back into the files it maps.
    fn is_project(&self) -> bool {
        self.format == Some(AdapterFormat::NestedProject)
    }

    fn names(&self) -> Option<Vec<String>> {
        names_alone(&self.target)
    }
}

#[derive(Serialize, Deserialize)]
struct ProjectionIdentity {
    source: PathBuf,
    settings_id: String,
}

struct CachedProjection {
    copy: Arc<StageRoot>,
    /// The folder of the project that the records name their files in.
    root: PathBuf,
    project_hash: String,
    inputs: Arc<ProjectionInputs>,
    services: BTreeMap<String, Arc<StageRecord>>,
    /// The scripts of services to compose anew that stand in the copy as at
    /// their sources already.
    standing: BTreeMap<String, HashSet<PathBuf>>,
    /// The services to compose anew since a command wrote their stores, with
    /// what the `made` of their records has.
    rewritten: BTreeMap<String, BTreeSet<PathBuf>>,
    /// The files of the copy as another process left it, until one changes.
    left_files: Option<Vec<(PathBuf, ProjectionInputStamp)>>,
    /// Whether scripts that come into the copy are left at their sources.
    lends: bool,
}

/// Has the readers of the copy find the scripts of `services` whose rows have
/// other names.
fn name_scripts_of_rows(copy: &StageRoot, services: &BTreeMap<String, Arc<StageRecord>>) {
    for (service, record) in services {
        let folder = copy.0.join(service);
        let scripts = (record.scripts.iter()).map(|(row, below)| (row.clone(), folder.join(below)));
        lent::name_scripts_of_rows(&folder, scripts.collect());
    }
}

impl ProjectionStage {
    fn of_copy(copy: StageRoot, services: BTreeMap<String, Arc<StageRecord>>) -> Self {
        name_scripts_of_rows(&copy, &services);
        Self {
            root: copy.0.clone(),
            copy: Some(Arc::new(copy)),
            services,
            own: HashMap::new(),
            dated: BTreeMap::new(),
            kept: None,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// What the staging noted of each service.
    #[cfg(test)]
    pub(crate) fn records(&self) -> Value {
        let mut records = serde_json::to_value(&self.services).unwrap();
        for record in records.as_object_mut().unwrap().values_mut() {
            let adopted = record["adopted"].as_array_mut().unwrap();
            adopted.sort_by_key(Value::to_string);
        }
        records
    }

    pub(crate) fn stores(&self) -> ServiceFolders<'_> {
        ServiceFolders {
            root: &self.root,
            elsewhere: Some(&self.own),
        }
    }

    /// The folders of all services, in the order of their names.
    pub(crate) fn service_folders(&self) -> Result<Vec<PathBuf>> {
        let mut folders = super::storage::service_directories(&self.root)?;
        if self.is_temporary() {
            // The copy may have more, for another command.
            let name = |folder: &PathBuf| Some(folder.file_name()?.to_str()?.to_string());
            folders.retain(|at| name(at).is_some_and(|name| self.services.contains_key(&name)));
        }
        folders.extend(self.own.values().cloned());
        folders.sort_by(|one, other| one.file_name().cmp(&other.file_name()));
        Ok(folders)
    }

    pub fn is_temporary(&self) -> bool {
        self.copy.is_some()
    }

    fn transforms(&self) -> impl Iterator<Item = &ProjectionTransform> {
        self.services.values().flat_map(|record| &record.transforms)
    }

    fn sidecars(&self) -> impl Iterator<Item = &ProjectionFieldOwner> {
        self.services.values().flat_map(|record| &record.sidecars)
    }

    fn projects(&self) -> impl Iterator<Item = &(PathBuf, Vec<String>)> {
        self.services.values().flat_map(|record| &record.projects)
    }

    fn orphans(&self) -> impl Iterator<Item = &PathBuf> {
        self.services.values().flat_map(|record| &record.orphans)
    }

    /// The instances of the staged copy that no store of the project holds.
    pub(crate) fn adopted(&self) -> HashSet<String> {
        (self.services.values())
            .flat_map(|record| record.adopted.iter().cloned())
            .collect()
    }

    /// The scripts that are of another kind in the staged copy than in the stores
    /// of the project, each as it is there, by service.
    pub(crate) fn turned(&self) -> HashMap<String, ScriptKinds> {
        (self.services.iter())
            .filter(|(_, record)| !record.turned.is_empty())
            .map(|(service, record)| (service.clone(), record.turned.clone()))
            .collect()
    }

    /// The instances that the metadata file at `source` describes, where they
    /// share their names with others.
    pub(crate) fn described_among_others(&self, source: &Path) -> Vec<Vec<String>> {
        let source = absolute_path(source);
        self.sidecars()
            .filter(|owner| absolute_path(&owner.file) == source)
            .map(|owner| owner.target.clone())
            .filter(|target| target.iter().any(|name| name_and_row(name).1.is_some()))
            .collect()
    }

    /// The targets the files of sync rules make.
    fn made_targets(&self) -> Vec<ProjectTarget> {
        (self.transforms())
            .map(|made| ProjectTarget::from_parts(made.target.clone(), Vec::new()))
            .collect()
    }

    pub fn transformed_source_for_target(&self, target: &[String]) -> Option<&Path> {
        self.transforms()
            .find(|transform| transform.names().as_deref() == Some(target))
            .map(|transform| transform.source.as_path())
    }

    /// The instances a source file becomes through the project's sync rules.
    pub fn transformed_targets_for_source(&self, source: &Path) -> Vec<Vec<String>> {
        let source = absolute_path(source);
        self.transforms()
            .filter(|transform| absolute_path(&transform.source) == source)
            .map(|transform| transform.target.clone())
            .collect()
    }

    pub fn transformed_scripts(&self) -> impl Iterator<Item = (Vec<String>, &Path, &str)> {
        self.transforms().filter_map(|transform| {
            let class_name = transform.script_class_name.as_deref()?;
            Some((transform.names()?, transform.source.as_path(), class_name))
        })
    }

    /// The data file that gave the script at `staged` beside others of its name.
    pub(crate) fn file_that_gave(&self, staged: &Path) -> Option<&Path> {
        let service = self.services.get(staged.iter().next()?.to_str()?)?;
        service.given.get(staged).map(PathBuf::as_path)
    }

    pub fn target_is_transformed(&self, target: &[String]) -> bool {
        self.transforms()
            .filter_map(ProjectionTransform::names)
            .any(|made| target.starts_with(&made))
    }

    pub fn canonical_identity(&self, service: &str, staged_id: &str) -> Option<(&Path, &str)> {
        self.services
            .get(service)?
            .identities
            .get(staged_id)
            .map(|identity| (identity.source.as_path(), identity.settings_id.as_str()))
    }

    /// The model, data or metadata file that makes the instance at `target`.
    pub(crate) fn source_of(&self, target: &str) -> Option<&Path> {
        let is = |made: &[String], holds: bool| {
            let rest = target.strip_prefix(&made.join("."));
            rest.is_some_and(|rest| rest.is_empty() || holds && rest.starts_with('.'))
        };
        let is_named = |target: &[String], holds: bool| {
            names_alone(target).is_some_and(|made| is(&made, holds))
        };
        let made = (self.transforms()).find(|made| is_named(&made.target, true));
        let described = || self.sidecars().find(|owner| is_named(&owner.target, false));
        made.map(|made| made.source.as_path())
            .or_else(|| Some(described()?.file.as_path()))
    }
}

/// Between the name and the id of an instance in a target, where others in its
/// folder have the same name.
const ROW_IN_NAME: char = '\u{1}';

fn with_row(name: &str, settings_id: &str) -> String {
    format!("{name}{ROW_IN_NAME}{settings_id}")
}

/// The name that a part of a target says, and the id where it has one.
pub(crate) fn name_and_row(part: &str) -> (&str, Option<&str>) {
    match part.split_once(ROW_IN_NAME) {
        Some((name, id)) => (name, Some(id)),
        None => (part, None),
    }
}

fn names_of(target: &[String]) -> Vec<String> {
    let names = target.iter().map(|part| name_and_row(part).0.to_string());
    names.collect()
}

/// The names of `target`, unless its last one is that of several instances.
fn names_alone(target: &[String]) -> Option<Vec<String>> {
    let is_alone = target
        .last()
        .is_none_or(|part| name_and_row(part).1.is_none());
    is_alone.then(|| names_of(target))
}

/// Runs a part of the staging and returns what it noted.
fn recording_stage<T>(work: impl FnOnce() -> Result<T>) -> Result<(T, StageRecord)> {
    STAGE_RECORDS.with(|records| records.borrow_mut().push(StageRecord::default()));
    let result = work();
    let record = STAGE_RECORDS.with(|records| {
        records
            .borrow_mut()
            .pop()
            .expect("stage records are balanced")
    });
    Ok((result?, record))
}

/// Notes something of the service being staged; adapters staged by
/// themselves are not recorded.
fn note_stage<T>(note: impl FnOnce(&mut StageRecord) -> T) -> Option<T> {
    STAGE_RECORDS.with(|records| records.borrow_mut().last_mut().map(note))
}

/// The staged store at `settings`, taken for a change; `keep_stage_document`
/// puts it back.
fn take_stage_document(settings: &Path) -> Result<Option<SettingsBytecode>> {
    if let Some(document) = note_stage(|record| record.documents.remove(settings)).flatten() {
        return Ok(Some(document));
    }
    settings
        .is_file()
        .then(|| SettingsBytecode::read_file(settings))
        .transpose()
}

fn keep_stage_document(settings: PathBuf, document: SettingsBytecode) -> Result<()> {
    let mut document = Some(document);
    note_stage(|record| {
        record
            .documents
            .insert(settings.clone(), document.take().expect("kept once"))
    });
    document.map_or(Ok(()), |document| document.write_file(&settings))
}

fn record_projection_identity(staged_id: &str, source: &Path, settings_id: &str) {
    note_stage(|record| {
        record.identities.insert(
            staged_id.to_string(),
            ProjectionIdentity {
                source: absolute_path(source),
                settings_id: settings_id.to_string(),
            },
        )
    });
}

pub struct FilterCandidate<'a> {
    pub id: &'a str,
    pub path: &'a str,
    pub name: &'a str,
    pub class: &'a str,
    pub tags: &'a BTreeSet<String>,
    pub attributes: &'a BTreeSet<String>,
    pub properties: &'a BTreeSet<String>,
}

pub struct FilterCandidateFields {
    pub tags: BTreeSet<String>,
    pub attributes: BTreeSet<String>,
    pub properties: BTreeSet<String>,
}

impl FilterCandidateFields {
    pub fn candidate<'a>(
        &'a self,
        id: &'a str,
        path: &'a str,
        name: &'a str,
        class: &'a str,
    ) -> FilterCandidate<'a> {
        FilterCandidate {
            id,
            path,
            name,
            class,
            tags: &self.tags,
            attributes: &self.attributes,
            properties: &self.properties,
        }
    }
}

pub fn filter_candidate_fields(
    properties: &Map<String, Value>,
    attributes: &Map<String, Value>,
) -> FilterCandidateFields {
    FilterCandidateFields {
        tags: properties
            .get("Tags")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        attributes: attributes.keys().cloned().collect(),
        properties: properties.keys().cloned().collect(),
    }
}

pub(crate) fn filter_path_segments(segments: &[String]) -> String {
    segments
        .iter()
        .map(|segment| segment.replace('~', "~0").replace('/', "~1"))
        .collect::<Vec<_>>()
        .join("/")
}

fn json_string_array(value: Option<&Value>) -> Option<Vec<String>> {
    value?.as_array().map(|values| {
        values
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    })
}

struct OwnedFilterCandidate {
    id: String,
    path: String,
    name: String,
    class: String,
    tags: BTreeSet<String>,
    attributes: BTreeSet<String>,
    properties: BTreeSet<String>,
}

impl OwnedFilterCandidate {
    fn borrowed(&self) -> FilterCandidate<'_> {
        FilterCandidate {
            id: &self.id,
            path: &self.path,
            name: &self.name,
            class: &self.class,
            tags: &self.tags,
            attributes: &self.attributes,
            properties: &self.properties,
        }
    }
}

struct ReverseOwner {
    target: Vec<String>,
    source: PathBuf,
    ownership: MountOwnership,
    ignore_unknown_instances: bool,
    optional: bool,
}

impl ReverseOwner {
    fn place(&self) -> ProjectTarget {
        ProjectTarget::from_parts(self.target.clone(), Vec::new())
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct ProjectionFieldOwner {
    target: Vec<String>,
    /// The file that gives the fields, for a node of the project's own tree
    /// the part of the project file its service has.
    file: PathBuf,
    /// The names of the nodes that lead to this one in the tree of the file.
    pointer: Vec<String>,
    class_name: bool,
    settings_id: bool,
    properties: BTreeSet<String>,
    attributes: BTreeSet<String>,
    tags: bool,
}

#[derive(Clone)]
struct ReverseSource {
    text: String,
    extension: String,
    /// Whether the file is the `init` of a folder.
    in_folder: bool,
}

#[derive(Serialize, Deserialize, Default)]
struct AdapterBaseline {
    #[serde(default)]
    entries: BTreeMap<String, AdapterBaselineEntry>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdapterBaselineEntry {
    source_hash: String,
    target_hash: String,
    format: Option<String>,
    output: Option<String>,
    output_hash: Option<String>,
    #[serde(default)]
    output_owned: bool,
    model_json_hierarchical: Option<bool>,
}

pub fn project_source_roots(loaded: &LoadedProject) -> Result<Vec<PathBuf>> {
    let mut roots = BTreeSet::new();
    let mut visited = BTreeSet::new();
    project_source_roots_into(loaded, &mut roots, &mut visited)?;
    Ok(roots.into_iter().collect())
}

#[derive(Default)]
pub(crate) struct ProjectWatchInputs {
    pub(crate) files: BTreeSet<PathBuf>,
    pub(crate) directories: BTreeSet<PathBuf>,
    pub(crate) full_push: BTreeSet<PathBuf>,
}

pub(crate) fn project_watch_inputs(loaded: &LoadedProject) -> Result<ProjectWatchInputs> {
    let mut inputs = ProjectWatchInputs::default();
    project_watch_inputs_into(loaded, &mut inputs, &mut BTreeSet::new())?;
    for source in sources_elsewhere(loaded)? {
        record_project_watch_input(&mut inputs, &source);
    }
    Ok(inputs)
}

fn project_watch_inputs_into(
    loaded: &LoadedProject,
    inputs: &mut ProjectWatchInputs,
    visited: &mut BTreeSet<PathBuf>,
) -> Result<()> {
    let project_path = absolute_path(&loaded.path);
    if !visited.insert(project_path.clone()) {
        return Ok(());
    }
    let own = loaded.own_files().into_iter();
    let own = own.map(|file| absolute_path(&file)).collect::<Vec<_>>();
    inputs.files.extend(own.iter().cloned());
    inputs.full_push.extend(own);
    let source_root = absolute_path(&loaded.root.join(&loaded.project.source_root));
    inputs.directories.insert(source_root.clone());
    inputs.full_push.insert(source_root);
    inputs.directories.insert(loaded.root.join("instances"));

    let tree_sources = project_tree_nodes(&loaded.project.tree)
        .into_iter()
        .filter_map(|(_, node)| node.path);
    let mount_sources = loaded
        .project
        .mounts
        .iter()
        .map(|mount| mount.source.clone());
    for source in tree_sources.chain(mount_sources) {
        let path = absolute_path(&loaded.root.join(source));
        record_project_watch_input(inputs, &path);
        if is_nested_project_path(&path) {
            inputs.full_push.insert(path.clone());
            if path.is_file() {
                project_watch_inputs_into(&load_nested_project(&path)?, inputs, visited)?;
            }
        }
    }
    for adapter in &loaded.project.adapters {
        if adapter.direction == AdapterDirection::FromProject {
            continue;
        }
        let source = absolute_path(&loaded.root.join(&adapter.source));
        record_project_watch_input(inputs, &source);
        if adapter_format(adapter)? == AdapterFormat::NestedProject {
            inputs.full_push.insert(source.clone());
            if source.is_file() {
                project_watch_inputs_into(&load_nested_project(&source)?, inputs, visited)?;
            }
        }
    }
    Ok(())
}

fn record_project_watch_input(inputs: &mut ProjectWatchInputs, path: &Path) {
    if path.is_dir() || (!path.exists() && path.extension().is_none()) {
        inputs.directories.insert(path.to_path_buf());
        inputs.full_push.insert(path.to_path_buf());
    } else {
        inputs.files.insert(path.to_path_buf());
    }
}

pub(crate) fn project_adapter_output_path(
    loaded: &LoadedProject,
    adapter: &AdapterSpec,
) -> Result<Option<PathBuf>> {
    adapter_output_path(loaded, adapter, adapter_format(adapter)?)
}

pub fn project_config_paths(loaded: &LoadedProject) -> Result<Vec<PathBuf>> {
    fn collect(
        loaded: &LoadedProject,
        paths: &mut BTreeSet<PathBuf>,
        visited: &mut BTreeSet<PathBuf>,
    ) -> Result<()> {
        let project_path =
            fs::canonicalize(&loaded.path).unwrap_or_else(|_| absolute_path(&loaded.path));
        if !visited.insert(project_path.clone()) {
            return Ok(());
        }
        paths.insert(project_path);
        if loaded.project.rojo_project.is_some() {
            let file = loaded.tree_file();
            paths.insert(fs::canonicalize(&file).unwrap_or_else(|_| absolute_path(&file)));
        }
        for (_, node) in project_tree_nodes(&loaded.project.tree) {
            if let Some(path) = node.path {
                let path = loaded.root.join(path);
                if path.is_file() && is_nested_project_path(&path) {
                    collect(&load_nested_project(&path)?, paths, visited)?;
                }
            }
        }
        for mount in &loaded.project.mounts {
            let path = loaded.root.join(&mount.source);
            if path.is_file() && is_nested_project_path(&path) {
                collect(&load_nested_project(&path)?, paths, visited)?;
            }
        }
        for adapter in &loaded.project.adapters {
            if adapter.direction == AdapterDirection::FromProject {
                continue;
            }
            let path = loaded.root.join(&adapter.source);
            if path.is_file() && adapter_format(adapter)? == AdapterFormat::NestedProject {
                collect(&load_nested_project(&path)?, paths, visited)?;
            }
        }
        Ok(())
    }

    let mut paths = BTreeSet::new();
    collect(loaded, &mut paths, &mut BTreeSet::new())?;
    Ok(paths.into_iter().collect())
}

fn project_source_roots_into(
    loaded: &LoadedProject,
    roots: &mut BTreeSet<PathBuf>,
    visited: &mut BTreeSet<PathBuf>,
) -> Result<()> {
    let project_path = absolute_path(&loaded.path);
    if !visited.insert(project_path.clone()) {
        bail!("Nested project cycle includes {}", project_path.display());
    }
    roots.insert(loaded.root.join(&loaded.project.source_root));
    roots.insert(loaded.root.join("instances"));
    let tree_sources = project_tree_nodes(&loaded.project.tree)
        .into_iter()
        .filter_map(|(_, node)| node.path);
    let mount_sources = loaded
        .project
        .mounts
        .iter()
        .map(|mount| mount.source.clone());
    for source in tree_sources.chain(mount_sources) {
        let path = loaded.root.join(source);
        roots.insert(if path.is_file() {
            path.parent().unwrap_or(&loaded.root).to_path_buf()
        } else {
            path.clone()
        });
        if path.is_file() && is_nested_project_path(&path) {
            project_source_roots_into(&load_nested_project(&path)?, roots, visited)?;
        }
    }
    for adapter in &loaded.project.adapters {
        if adapter.direction == AdapterDirection::FromProject {
            continue;
        }
        let source = loaded.root.join(&adapter.source);
        roots.insert(source.parent().unwrap_or(&loaded.root).to_path_buf());
        if source.is_file() && adapter_format(adapter)? == AdapterFormat::NestedProject {
            project_source_roots_into(&load_nested_project(&source)?, roots, visited)?;
        }
        if let Some(output) = project_adapter_output_path(loaded, adapter)? {
            roots.insert(output.parent().unwrap_or(&loaded.root).to_path_buf());
        }
    }
    visited.remove(&project_path);
    Ok(())
}

fn path_segments(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(value) => value.to_str().map(str::to_string),
            _ => None,
        })
        .collect()
}

/// The project a folder describes with its own default.project.json, as Rojo
/// reads it: the folder is the instance of that project.
fn folder_project(loaded: &LoadedProject, folder: &Path) -> Result<Option<LoadedProject>> {
    if !maps_folder_projects(loaded)? || absolute_path(folder) == absolute_path(&loaded.root) {
        return Ok(None);
    }
    default_project_in(folder)
        .map(|project| load_nested_project(&project))
        .transpose()
}

const DEFAULT_PROJECTS: [&str; 2] = ["default.project.json", "default.project.jsonc"];

/// The project file Rojo reads for a folder.
pub(crate) fn default_project_in(folder: &Path) -> Option<PathBuf> {
    default_projects_of(folder).find(|path| path.is_file())
}

pub(crate) fn is_default_project(name: &OsStr) -> bool {
    DEFAULT_PROJECTS.iter().any(|project| name == *project)
}

pub(crate) fn default_projects_of(folder: &Path) -> impl Iterator<Item = PathBuf> {
    DEFAULT_PROJECTS.iter().map(|name| folder.join(name))
}

fn maps_folder_projects(loaded: &LoadedProject) -> Result<bool> {
    let mut nested = false;
    for rule in &loaded.project.sync_rules {
        let file = Path::new("default.project.json");
        if projection::sync_rule_matches(rule, file, file)? {
            nested = projection::normalize_sync_middleware(&rule.middleware) == "nested-project";
        }
    }
    Ok(nested)
}

/// What the projects in the mapped folders take in from other places.
pub(crate) fn sources_elsewhere(loaded: &LoadedProject) -> Result<Vec<PathBuf>> {
    let own = mapped_sources(loaded);
    let taken = taken_elsewhere(loaded)?;
    let taken = taken.iter().map(|(source, _)| source);
    let is_new = |source: &&PathBuf| !own.iter().any(|own| source.starts_with(own));
    let taken = taken.filter(is_new).collect::<BTreeSet<_>>().into_iter();
    Ok(taken.cloned().collect())
}

/// These sources, each with the project file that names it.
type TakenElsewhere = Arc<[(PathBuf, PathBuf)]>;

#[cfg(test)]
thread_local! {
    /// How often this thread worked out the places of a project, and what
    /// projects in its folders take in from elsewhere. Both take longer the more
    /// it maps.
    pub(crate) static LOOKED_UP: [std::cell::Cell<usize>; 2] = const { [const { std::cell::Cell::new(0) }; 2] };
}

fn taken_elsewhere(loaded: &LoadedProject) -> Result<TakenElsewhere> {
    #[cfg(test)]
    LOOKED_UP.with(|[_, elsewhere]| elsewhere.update(|count| count + 1));
    if !maps_folder_projects(loaded)? {
        return Ok(Arc::default());
    }
    let mut searched = mapped_sources(loaded);
    searched.reverse();
    let asked = (loaded.path.clone(), searched.clone());
    let search = || {
        let (mut next, mut taken) = (0, Vec::new());
        while let Some(source) = searched.get(next).cloned() {
            let is_known = searched[..next]
                .iter()
                .any(|known| source.starts_with(known));
            next += 1;
            if is_known {
                continue;
            }
            let files = Listing::projects_under(&source).into_par_iter();
            let leads_out = |file: &PathBuf| {
                !file.file_name().is_some_and(is_default_project)
                    || fs::read(file).is_ok_and(|text| memchr::memmem::find(&text, b"..").is_some())
            };
            for file in files.filter(leads_out).collect::<Vec<_>>() {
                // What is wrong with it is told where the project is put together.
                let Ok((project, root)) = load_instance_project(&file) else {
                    continue;
                };
                let nested = LoadedProject::new(file.clone(), root, project);
                for source in nested.sources_elsewhere() {
                    searched.push(source.clone());
                    taken.push((source, file.clone()));
                }
            }
        }
        Ok(TakenElsewhere::from(taken))
    };
    let stands = |taken: &TakenElsewhere| taken.iter().all(|(_, file)| file.is_file());
    said_once(asked, stands, search)
}

/// The name of the instance a project file in a mapped folder describes.
pub(crate) fn nested_project_name(nested: &LoadedProject) -> String {
    nested.project.name.clone().unwrap_or_else(|| {
        let file = nested
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        match file.trim_end_matches('c').strip_suffix(".project.json") {
            Some(name) if name != "default" => name.to_string(),
            _ => folder_name(Some(&nested.root)),
        }
    })
}

/// The first folder on the way from `owner` along `segments` that is a project
/// of its own, and how many of the segments lead to it.
fn folder_project_along(
    loaded: &LoadedProject,
    owner: &Path,
    segments: &[String],
) -> Result<Option<(LoadedProject, usize)>> {
    let project_in = |folder: &Path| folder_project(loaded, folder);
    folder_project_among(loaded, owner, segments, project_in, Kind::behind)
}

/// `folder_project_along` with what `project_in` says a folder is, and
/// `kind_of` what stands somewhere.
fn folder_project_among<P: std::borrow::Borrow<LoadedProject>>(
    loaded: &LoadedProject,
    owner: &Path,
    segments: &[String],
    mut project_in: impl FnMut(&Path) -> Result<Option<P>>,
    mut kind_of: impl FnMut(&Path) -> Option<Kind>,
) -> Result<Option<(P, usize)>> {
    if !maps_folder_projects(loaded)? {
        return Ok(None);
    }
    let mut folder = owner.to_path_buf();
    for (depth, segment) in segments.iter().enumerate() {
        if let Some(project) = project_in(&folder)? {
            return Ok(Some((project, depth)));
        }
        let below = folder.join(segment);
        match kind_of(&below) {
            Some(Kind::Folder) => {
                folder = below;
                continue;
            }
            Some(Kind::File) => return Ok(None),
            _ if kind_of(&folder) != Some(Kind::Folder) => return Ok(None),
            _ => {}
        }
        let script = infer_source_script(segment, &project_script_naming(&loaded.project));
        let name = script.and_then(|(_, stem, _)| stem);
        let name = name.as_deref().unwrap_or(segment);
        for entry in reach(&folder, |at| fs::read_dir(at))? {
            if let Some(project) = project_in(&entry?.path())?
                && nested_project_name(project.borrow()) == name
            {
                return Ok(Some((project, depth + 1)));
            }
        }
        return Ok(None);
    }
    Ok(project_in(&folder)?.map(|project| (project, segments.len())))
}

pub fn staged_path_to_project_source(
    loaded: &LoadedProject,
    staged_relative: &Path,
) -> Result<PathBuf> {
    StagedSources::of(loaded)?.source_of(staged_relative)
}

/// The file of the project that one in a staged copy is made from, for a
/// message.
pub(crate) fn project_file_of(path: &Path) -> PathBuf {
    let staged = || {
        let project = |folder: &Path| {
            let projects = STAGED_PROJECTS.lock_recover();
            projects.get(folder.file_name()?).cloned()
        };
        let mut above = path.ancestors();
        let (copy, project) = above.find_map(|folder| Some((folder, project(folder)?)))?;
        let loaded = load_project(Some(&project), None).ok()?;
        staged_path_to_project_source(&loaded, path.strip_prefix(copy).ok()?).ok()
    };
    staged().unwrap_or_else(|| path.to_path_buf())
}

/// Leads the paths of a staged copy back to the files of its project, whose
/// files are read once for all of them.
pub(crate) struct StagedSources<'a> {
    loaded: Cow<'a, LoadedProject>,
    /// What the project maps, the longest target first.
    mappings: Vec<ProjectTargetSourceMapping>,
    /// Which of these map one file.
    files: Vec<bool>,
    seen: FoldersSeen,
    nested: HashMap<PathBuf, StagedSources<'static>>,
}

/// The folders on the way to files, each looked at once.
#[derive(Default)]
struct FoldersSeen {
    /// Those that are projects of their own, and those that are none.
    projects: AHashMap<PathBuf, Option<Arc<LoadedProject>>>,
    kinds: AHashMap<PathBuf, Option<Kind>>,
}

impl FoldersSeen {
    /// `folder_project_along` with what was seen before.
    fn project_along(
        &mut self,
        loaded: &LoadedProject,
        owner: &Path,
        segments: &[String],
    ) -> Result<Option<(Arc<LoadedProject>, usize)>> {
        let (projects, kinds) = (&mut self.projects, &mut self.kinds);
        let project_in = |folder: &Path| {
            if let Some(known) = projects.get(folder) {
                return Ok(known.clone());
            }
            let project = folder_project(loaded, folder)?.map(Arc::new);
            projects.insert(folder.to_path_buf(), project.clone());
            Ok(project)
        };
        let kind_of = |path: &Path| match kinds.get(path) {
            Some(known) => *known,
            None => {
                let kind = Kind::behind(path);
                kinds.insert(path.to_path_buf(), kind);
                kind
            }
        };
        folder_project_among(loaded, owner, segments, project_in, kind_of)
    }
}

impl<'a> StagedSources<'a> {
    pub(crate) fn of(loaded: &'a LoadedProject) -> Result<Self> {
        Self::mounted(Cow::Borrowed(loaded), false)
    }

    fn mounted(loaded: Cow<'a, LoadedProject>, mounted: bool) -> Result<Self> {
        let mut mappings = project_target_source_mappings(&loaded, mounted)?;
        mappings.sort_by_key(|mapping| std::cmp::Reverse(mapping.target.len()));
        let files = mappings.iter().map(|mapping| mapping.source.is_file());
        Ok(Self {
            files: files.collect(),
            loaded,
            mappings,
            seen: FoldersSeen::default(),
            nested: HashMap::new(),
        })
    }

    /// Whether the project maps one file to `target`.
    pub(crate) fn is_a_file(&self, target: &[String]) -> bool {
        let mut mappings = self.mappings.iter().zip(&self.files);
        mappings.any(|(mapping, is_file)| *is_file && mapping.target == target)
    }

    pub(crate) fn source_of(&mut self, staged_relative: &Path) -> Result<PathBuf> {
        self.of_segments(&path_segments(staged_relative))
    }

    fn of_segments(&mut self, segments: &[String]) -> Result<PathBuf> {
        let mut owner = self.loaded.root.join(&self.loaded.project.source_root);
        let mut rest = segments;
        let above = segments.len().saturating_sub(1);
        for (mapping, is_file) in self.mappings.iter().zip(&self.files) {
            let ProjectTargetSourceMapping {
                target,
                source,
                naming,
                ..
            } = mapping;
            if !segments[..above].starts_with(&target[..target.len().min(above)]) {
                continue;
            }
            let script = (segments.last()).and_then(|name| infer_source_script(name, naming));
            let instance = match script {
                Some((_, leaf, _)) => [&segments[..above], leaf.as_slice()].concat(),
                None => segments.to_vec(),
            };
            if instance.starts_with(target) {
                if *is_file {
                    if instance == *target {
                        return Ok(source.clone());
                    }
                    continue;
                }
                owner.clone_from(source);
                rest = &segments[target.len()..];
                break;
            }
        }
        let found = self.seen.project_along(&self.loaded, &owner, rest)?;
        let Some((nested, depth)) = found else {
            return Ok(owner.join(rest.iter().collect::<PathBuf>()));
        };
        let nested = match self.nested.entry(nested.path.clone()) {
            Entry::Occupied(known) => known.into_mut(),
            Entry::Vacant(new) => {
                new.insert(StagedSources::mounted(Cow::Owned((*nested).clone()), true)?)
            }
        };
        nested.of_segments(&rest[depth..])
    }
}

pub struct ProjectWriteResolution {
    pub path: PathBuf,
    pub source_root: PathBuf,
    pub owner: &'static str,
    pub consumed_segments: usize,
    pub naming: ProjectScriptNaming,
}

pub fn resolve_project_write_path(
    loaded: &LoadedProject,
    staged_relative: &Path,
) -> Result<ProjectWriteResolution> {
    let segments = path_segments(staged_relative);
    resolve_project_write_segments_inner(loaded, &segments, false)
}

pub fn resolve_project_write_segments(
    loaded: &LoadedProject,
    segments: &[String],
) -> Result<ProjectWriteResolution> {
    resolve_project_write_segments_inner(loaded, segments, false)
}

fn resolve_nested_project_write(
    nested: &LoadedProject,
    segments: &[String],
    consumed: usize,
) -> Result<ProjectWriteResolution> {
    let mut resolved = resolve_project_write_segments_inner(nested, &segments[consumed..], true)?;
    resolved.consumed_segments += consumed;
    Ok(resolved)
}

fn resolve_project_write_segments_inner(
    loaded: &LoadedProject,
    segments: &[String],
    mounted_root: bool,
) -> Result<ProjectWriteResolution> {
    let mut candidates = Vec::new();
    for (target, node) in project_tree_nodes(&loaded.project.tree) {
        if let Some(source) = node.path
            && segments.starts_with(&target)
        {
            let source_root = loaded.root.join(source);
            candidates.push((
                target.len(),
                "tree",
                source_root.join(segments[target.len()..].iter().collect::<PathBuf>()),
                source_root,
                true,
            ));
        }
    }
    for mount in &loaded.project.mounts {
        let target = target_segments(&mount.target)?;
        if segments.starts_with(&target) {
            let source_root = loaded.root.join(&mount.source);
            candidates.push((
                target.len(),
                "mount",
                source_root.join(segments[target.len()..].iter().collect::<PathBuf>()),
                loaded.root.join(&mount.source),
                mount.ownership != MountOwnership::ReadOnly,
            ));
        }
    }
    for adapter in &loaded.project.adapters {
        let target = target_segments(&adapter.target)?;
        if segments.starts_with(&target) {
            let source = loaded.root.join(&adapter.source);
            let writable =
                adapter.direction != AdapterDirection::ToProject && is_nested_project_path(&source);
            candidates.push((target.len(), "adapter", source.clone(), source, writable));
        }
    }
    let longest = candidates.iter().map(|candidate| candidate.0).max();
    if let Some(longest) = longest {
        let mut matches = candidates
            .into_iter()
            .filter(|candidate| candidate.0 == longest);
        let (_, owner, path, source_root, writable) =
            matches.next().expect("longest owner candidate disappeared");
        if matches.next().is_some() {
            bail!(
                "Projected path '{}' has more than one equally specific owner",
                segments.join("/")
            );
        }
        if !writable {
            bail!(
                "Projected path '{}' is owned by a non-writable {owner}",
                segments.join("/")
            );
        }
        let nested = if is_nested_project_path(&source_root) && segments.len() > longest {
            Some((load_nested_project(&source_root)?, 0))
        } else {
            folder_project_along(loaded, &source_root, &segments[longest..])?
        };
        if let Some((nested, depth)) = nested {
            return resolve_nested_project_write(&nested, segments, longest + depth);
        }
        if source_root.is_file() && segments.len() > longest {
            bail!(
                "Projected path '{}' descends through file owner {}",
                segments.join("/"),
                path.display()
            );
        }
        return Ok(ProjectWriteResolution {
            path,
            source_root,
            owner,
            consumed_segments: longest,
            naming: project_script_naming(&loaded.project),
        });
    }
    let source_root = loaded.root.join(&loaded.project.source_root);
    if let Some((nested, depth)) = folder_project_along(loaded, &source_root, segments)? {
        return resolve_nested_project_write(&nested, segments, depth);
    }
    if mounted_root {
        return Ok(ProjectWriteResolution {
            path: source_root.join(segments.iter().collect::<PathBuf>()),
            source_root,
            owner: "sourceRoot",
            consumed_segments: 0,
            naming: project_script_naming(&loaded.project),
        });
    }
    let service_root = segments
        .first()
        .map_or_else(|| source_root.clone(), |service| source_root.join(service));
    Ok(ProjectWriteResolution {
        path: source_root.join(segments.iter().collect::<PathBuf>()),
        source_root: service_root,
        owner: "sourceRoot",
        consumed_segments: usize::from(!segments.is_empty()),
        naming: project_script_naming(&loaded.project),
    })
}

pub(crate) fn project_source_to_staged_paths(
    loaded: &LoadedProject,
    places: &mut StagedPlaces<'_>,
    source: &Path,
    stage_root: &Path,
) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    let deleted_script = !source.exists()
        && source
            .file_name()
            .and_then(OsStr::to_str)
            .and_then(|name| infer_source_script(name, &project_script_naming(&loaded.project)))
            .is_some();
    // A file in a mapped folder has its own name in the copy already. Another
    // one is the script of the folder that its instance has there.
    let copy_at = |mapped: &Path| match mapped.file_name() == source.file_name() {
        true => mapped.to_path_buf(),
        false => {
            let of_folder = file_target_destination(loaded, source, &mapped.join("init"));
            match of_folder.is_file() {
                true => of_folder,
                false => file_target_destination(loaded, source, mapped),
            }
        }
    };
    for relative in places.of_source(source)? {
        let mapped = stage_root.join(&relative);
        if mapped.is_file() {
            paths.push(mapped);
        } else if deleted_script {
            paths.push(copy_at(&mapped));
        } else if source.is_file() {
            let copied = copy_at(&mapped);
            if copied.is_file() {
                paths.push(copied);
            }
        }
        if let Some(Component::Normal(service)) = relative.components().next() {
            let settings = service_settings_path(&stage_root.join(service));
            if settings.is_file() {
                paths.push(settings);
            }
        }
    }
    collect_generated_adapter_staged_paths(
        loaded,
        source,
        stage_root,
        &[],
        &mut BTreeSet::new(),
        &mut paths,
    )?;
    paths.sort();
    paths.dedup();
    Ok(paths)
}

fn collect_generated_adapter_staged_paths(
    loaded: &LoadedProject,
    source: &Path,
    stage_root: &Path,
    prefix: &[String],
    visiting: &mut BTreeSet<PathBuf>,
    output: &mut Vec<PathBuf>,
) -> Result<()> {
    let project_path = fs::canonicalize(&loaded.path)
        .with_context(|| format!("Failed to resolve {}", loaded.path.display()))?;
    if !visiting.insert(project_path.clone()) {
        bail!("Nested project cycle includes {}", loaded.path.display());
    }
    let source = absolute_path(source);
    for adapter in &loaded.project.adapters {
        if adapter.direction == AdapterDirection::FromProject {
            continue;
        }
        let adapter_source = absolute_path(&loaded.root.join(&adapter.source));
        let format = adapter_format(adapter)?;
        if adapter_source == source && format.generates_module() {
            let mut target = prefix.to_vec();
            target.extend(target_segments(&adapter.target)?);
            let path = adapter_target_script_path(loaded, stage_root, &target);
            if path.is_file() {
                output.push(path);
            }
        }
    }
    for (target, nested) in nested_project_targets(loaded, prefix)? {
        collect_generated_adapter_staged_paths(
            &nested, &source, stage_root, &target, visiting, output,
        )?;
    }
    visiting.remove(&project_path);
    Ok(())
}

fn project_source_to_staged_relative(
    loaded: &LoadedProject,
    source: &Path,
) -> Result<Option<PathBuf>> {
    Ok(project_source_to_staged_relatives(loaded, source)?
        .into_iter()
        .next())
}

/// The instance a metadata sidecar describes, for the sidecar's staged path.
pub(crate) fn metadata_sidecar_instance(
    loaded: &LoadedProject,
    staged_relative: &Path,
) -> Result<Option<Vec<String>>> {
    if !projection::is_metadata_sidecar(staged_relative) {
        return Ok(None);
    }
    projection::metadata_sidecar_target(loaded, staged_relative).map(Some)
}

pub fn project_source_to_staged_relatives(
    loaded: &LoadedProject,
    source: &Path,
) -> Result<Vec<PathBuf>> {
    StagedPlaces::of(loaded)?.of_source(source)
}

/// Leads the files of a project to their places in a staged copy. What the
/// project maps and the folders on the way are looked at once for all of them.
pub(crate) struct StagedPlaces<'a> {
    loaded: Cow<'a, LoadedProject>,
    source_root: PathBuf,
    /// Each source with its target, and whether it is kept apart.
    owners: Vec<(PathBuf, PathBuf, bool)>,
    seen: FoldersSeen,
    nested: HashMap<PathBuf, StagedPlaces<'static>>,
    /// What projects in mapped folders take in from other places.
    elsewhere: Option<TakenElsewhere>,
    /// Where each of those projects stands.
    others: HashMap<PathBuf, (Vec<PathBuf>, StagedPlaces<'static>)>,
}

impl<'a> StagedPlaces<'a> {
    pub(crate) fn of(loaded: &'a LoadedProject) -> Result<Self> {
        Self::mounted(Cow::Borrowed(loaded), false)
    }

    fn mounted(loaded: Cow<'a, LoadedProject>, mounted: bool) -> Result<Self> {
        #[cfg(test)]
        LOOKED_UP.with(|[places, _]| places.update(|count| count + 1));
        let mappings = project_target_source_mappings(&loaded, mounted)?.into_iter();
        let owners = mappings.map(|mapping| {
            let target = mapping.target.iter().collect();
            (absolute_path(&mapping.source), target, mapping.apart)
        });
        Ok(Self {
            source_root: absolute_path(&loaded.root.join(&loaded.project.source_root)),
            owners: owners.collect(),
            loaded,
            seen: FoldersSeen::default(),
            nested: HashMap::new(),
            elsewhere: None,
            others: HashMap::new(),
        })
    }

    pub(crate) fn of_source(&mut self, source: &Path) -> Result<Vec<PathBuf>> {
        let source = absolute_path(source);
        let folder = self.loaded.root.join(&self.loaded.project.source_root);
        if let Some(service) = super::storage::service_for_store(&folder, &source) {
            return Ok(vec![
                PathBuf::from(service).join(crate::system::files::SERVICE_SETTINGS_FILE_NAME),
            ]);
        }
        let mut mapped = Vec::new();
        self.everywhere(&source, &mut Vec::new(), &mut mapped)?;
        mapped.sort();
        mapped.dedup();
        Ok(mapped)
    }

    /// `below`, and where projects in mapped folders have the `source` too, but
    /// for those that are looked up already, `within` which this one is.
    fn everywhere(
        &mut self,
        source: &Path,
        within: &mut Vec<PathBuf>,
        mapped: &mut Vec<PathBuf>,
    ) -> Result<()> {
        self.below(source, Path::new(""), mapped)?;
        let elsewhere = match &self.elsewhere {
            Some(elsewhere) => Arc::clone(elsewhere),
            None => taken_elsewhere(&self.loaded)?,
        };
        self.elsewhere = Some(Arc::clone(&elsewhere));
        for (taken, file) in &*elsewhere {
            if !source.starts_with(taken) || within.contains(file) {
                continue;
            }
            let (places, mut nested) = match self.others.remove(file) {
                Some(known) => known,
                None => {
                    let is_folder = file.file_name().is_some_and(is_default_project);
                    let above = file.ancestors().nth(1 + usize::from(is_folder));
                    let mut places = Vec::new();
                    within.push(file.clone());
                    self.everywhere(above.unwrap_or(file), within, &mut places)?;
                    within.pop();
                    let nested = load_nested_project(file)?;
                    let name = nested_project_name(&nested);
                    let places = places.iter().map(|place| place.join(&name)).collect();
                    (places, StagedPlaces::mounted(Cow::Owned(nested), true)?)
                }
            };
            for place in &places {
                nested.below(source, place, mapped)?;
            }
            self.others.insert(file.clone(), (places, nested));
        }
        Ok(())
    }

    fn below(&mut self, source: &Path, target: &Path, mapped: &mut Vec<PathBuf>) -> Result<()> {
        let mut owners = (self.owners.iter())
            .filter(|(owner, ..)| source.starts_with(owner))
            .cloned()
            .collect::<Vec<_>>();
        if owners.is_empty() && source.starts_with(&self.source_root) {
            owners.push((self.source_root.clone(), PathBuf::new(), true));
        }
        let longest = owners
            .iter()
            .map(|(owner, ..)| owner.components().count())
            .max();
        owners.retain(|(owner, _, apart)| !apart || Some(owner.components().count()) == longest);
        for (owner, owner_target, _) in owners {
            let relative = source.strip_prefix(&owner)?;
            let mut staged = target.join(owner_target);
            let segments = path_segments(relative);
            let nested = (self.seen).project_along(&self.loaded, &owner, &segments)?;
            // A script beside a project can have its name, and can be gone.
            let is_in = |folder: &Path| source.starts_with(absolute_path(folder));
            let nested = nested.filter(|(nested, _)| nested.path.parent().is_some_and(is_in));
            if let Some((nested, depth)) = nested {
                if depth > 0 {
                    staged.extend(relative.components().take(depth - 1));
                    staged.push(nested_project_name(&nested));
                }
                // The folder of a library stands for the instance that it makes.
                if source == absolute_path(&nested.root) {
                    mapped.push(staged);
                    continue;
                }
                let nested = match self.nested.entry(nested.path.clone()) {
                    Entry::Occupied(known) => known.into_mut(),
                    Entry::Vacant(new) => {
                        new.insert(StagedPlaces::mounted(Cow::Owned((*nested).clone()), true)?)
                    }
                };
                nested.below(source, &staged, mapped)?;
            } else if relative.as_os_str().is_empty() {
                mapped.push(staged);
            } else {
                mapped.push(staged.join(relative));
            }
        }
        Ok(())
    }
}

/// Those of `files`, the script files under the source folder `folder`, that
/// staging takes as scripts of that folder: no ignore glob, sync rule or
/// source folder further down has them.
pub(crate) fn scripts_of_folder<T>(
    loaded: &LoadedProject,
    folder: &Path,
    mut files: Vec<(PathBuf, T)>,
) -> Result<Vec<(PathBuf, T)>> {
    // Which folders are sources can take a listing of them all.
    if files.is_empty() {
        return Ok(files);
    }
    let project = &loaded.project;
    let owners = projection::source_owners(loaded);
    let at = projection_path_key(folder);
    let apart = loaded.keeps_sources_apart() || !owners.contains_key(&at);
    let inner = (owners.keys())
        .filter(|owner| apart && **owner != at && key_contains(&at, owner))
        .collect::<Vec<_>>();
    let staged = match project.sync_rules.is_empty() {
        true => Vec::new(),
        false => {
            // Looking for who else takes the folder in reads all that is mapped.
            let (mut places, mut own) = (StagedPlaces::of(loaded)?, Vec::new());
            places.below(&absolute_path(folder), Path::new(""), &mut own)?;
            match own.is_empty() {
                true => places.of_source(folder)?,
                false => own,
            }
        }
    };
    let mut kept = Vec::with_capacity(files.len());
    for (path, file) in files.drain(..) {
        let mut taken = (!project.glob_ignore_paths.is_empty()
            && projection::path_is_ignored(loaded, &path)?)
            || !inner.is_empty() && {
                let key = projection_path_key(&path);
                inner.iter().any(|owner| key_contains(owner, &key))
            };
        for staged in &staged {
            let staged = staged.join(path.strip_prefix(folder)?);
            taken = taken || projection::matching_sync_rule(loaded, &staged, &path)?.is_some();
        }
        if !taken {
            kept.push((path, file));
        }
    }
    Ok(kept)
}

/// What the tree and the mounts map.
fn named_sources(loaded: &LoadedProject) -> impl Iterator<Item = PathBuf> {
    let nodes = project_tree_nodes(&loaded.project.tree).into_iter();
    let nodes = nodes.filter_map(|(_, node)| node.path);
    let mounts = loaded.project.mounts.iter();
    let sources = nodes.chain(mounts.map(|mount| mount.source.clone()));
    sources.map(|source| absolute_path(&loaded.root.join(source)))
}

/// The source root and what the tree and the mounts map, the deepest first.
fn mapped_sources(loaded: &LoadedProject) -> Vec<PathBuf> {
    let mut sources = vec![absolute_path(
        &loaded.root.join(&loaded.project.source_root),
    )];
    sources.extend(named_sources(loaded));
    sources.sort_by_key(|source| {
        (
            std::cmp::Reverse(source.components().count()),
            source.clone(),
        )
    });
    sources.dedup();
    sources
}

fn source_owner_relative_path(loaded: &LoadedProject, source: &Path) -> Option<PathBuf> {
    let source = absolute_path(source);
    mapped_sources(loaded).into_iter().find_map(|root| {
        if root.is_file() {
            (source == root).then(|| root.file_name().map(PathBuf::from).unwrap_or_default())
        } else {
            source.strip_prefix(root).ok().map(Path::to_path_buf)
        }
    })
}

pub(crate) struct ProjectTargetSourceMapping {
    pub(crate) target: Vec<String>,
    pub(crate) source: PathBuf,
    naming: ProjectScriptNaming,
    /// `keeps_sources_apart` of the project that maps it.
    apart: bool,
}

/// The sources of a project by the targets they map to; `mounted` for a
/// project that is an instance of another one, whose source root it is.
pub(crate) fn project_target_source_mappings(
    loaded: &LoadedProject,
    mounted: bool,
) -> Result<Vec<ProjectTargetSourceMapping>> {
    fn append(
        loaded: &LoadedProject,
        prefix: &[String],
        include_source_root: bool,
        visiting: &mut BTreeSet<PathBuf>,
        mappings: &mut Vec<ProjectTargetSourceMapping>,
    ) -> Result<()> {
        let project_path = fs::canonicalize(&loaded.path)
            .with_context(|| format!("Failed to resolve {}", loaded.path.display()))?;
        if !visiting.insert(project_path.clone()) {
            bail!("Nested project cycle includes {}", loaded.path.display());
        }
        if include_source_root {
            mappings.push(ProjectTargetSourceMapping {
                target: prefix.to_vec(),
                source: loaded.root.join(&loaded.project.source_root),
                naming: project_script_naming(&loaded.project),
                apart: loaded.keeps_sources_apart(),
            });
        }
        let mut add = |target: Vec<String>, source: PathBuf, nested: bool| -> Result<()> {
            if nested {
                let project = load_nested_project(&source)?;
                append(&project, &target, true, visiting, mappings)
            } else {
                mappings.push(ProjectTargetSourceMapping {
                    target,
                    source,
                    naming: project_script_naming(&loaded.project),
                    apart: loaded.keeps_sources_apart(),
                });
                Ok(())
            }
        };
        for (target, node) in project_tree_nodes(&loaded.project.tree) {
            let Some(source) = node.path.as_deref() else {
                continue;
            };
            let source = loaded.root.join(source);
            let mut target_with_prefix = prefix.to_vec();
            target_with_prefix.extend(target);
            add(
                target_with_prefix,
                source.clone(),
                is_nested_project_path(&source),
            )?;
        }
        for mount in &loaded.project.mounts {
            let source = loaded.root.join(&mount.source);
            let mut target = prefix.to_vec();
            target.extend(target_segments(&mount.target)?);
            add(target, source.clone(), is_nested_project_path(&source))?;
        }
        for adapter in &loaded.project.adapters {
            if adapter.direction == AdapterDirection::FromProject {
                continue;
            }
            let source = loaded.root.join(&adapter.source);
            let mut target = prefix.to_vec();
            target.extend(target_segments(&adapter.target)?);
            add(
                target,
                source,
                adapter_format(adapter)? == AdapterFormat::NestedProject,
            )?;
        }
        visiting.remove(&project_path);
        Ok(())
    }

    let mut mappings = Vec::new();
    append(loaded, &[], mounted, &mut BTreeSet::new(), &mut mappings)?;
    Ok(mappings)
}

/// What the project at `root` maps below its services: the source of each
/// place.
pub(crate) fn mapped_places(root: &Path) -> Result<BTreeMap<Vec<String>, String>> {
    let Some(loaded) = try_load_project(None, Some(root))? else {
        return Ok(BTreeMap::new());
    };
    let mounts = (loaded.project.mounts.iter())
        .map(|mount| Ok((target_segments(&mount.target)?, mount.source.clone())))
        .collect::<Result<Vec<_>>>()?;
    let nodes = project_tree_nodes(&loaded.project.tree).into_iter();
    let nodes = nodes.filter_map(|(target, node)| Some((target, node.path?)));
    Ok((nodes.chain(mounts))
        .filter(|(target, _)| target.len() > 1)
        .map(|(target, source)| (target, path_slash(&source)))
        .collect())
}

pub(crate) fn project_tree_nodes(
    tree: &BTreeMap<String, ProjectNode>,
) -> Vec<(Vec<String>, ProjectNode)> {
    fn visit(
        target: &mut Vec<String>,
        node: &ProjectNode,
        output: &mut Vec<(Vec<String>, ProjectNode)>,
    ) {
        output.push((target.clone(), node.clone()));
        for (name, value) in &node.children {
            if name.starts_with('$') {
                continue;
            }
            if let Ok(child) = serde_json::from_value::<ProjectNode>(value.clone()) {
                target.push(name.clone());
                visit(target, &child, output);
                target.pop();
            }
        }
    }
    let mut output = Vec::new();
    for (name, node) in tree {
        let mut target = vec![name.clone()];
        visit(&mut target, node, &mut output);
    }
    output
}

/// The values that the project tree and the metadata files give to instances.
/// They win over those of the stores.
#[derive(Default)]
pub(crate) struct FileValues {
    project_file: PathBuf,
    /// The folder of the store's root, and the names above that instance.
    root_folder: PathBuf,
    above: Vec<String>,
    nodes: Vec<(Vec<String>, ProjectNode)>,
    /// The folder of each instance asked about and of those above it, where it
    /// has one: only a folder holds metadata files.
    folders: RefCell<HashMap<usize, Option<PathBuf>>>,
}

impl FileValues {
    /// Those for the store at `settings_file`.
    pub(crate) fn of(loaded: &LoadedProject, settings_file: &Path) -> Self {
        let mut nodes = project_tree_nodes(&loaded.project.tree);
        nodes.retain(|(_, node)| !node.properties.is_empty() || !node.attributes.is_empty());
        Self {
            project_file: loaded.tree_file().into_owned(),
            root_folder: crate::project::storage::source_directory(settings_file),
            above: crate::project::storage::names_above(settings_file),
            nodes,
            folders: RefCell::default(),
        }
    }

    /// Refuses to store a value of the instance at `row`, under the name typed
    /// or the one it is saved under, where a file has one.
    pub(crate) fn reject(
        &self,
        document: &SettingsBytecode,
        row: usize,
        names: [&str; 2],
        scope: PropertyScope,
    ) -> Result<()> {
        let file = self.metadata_file(document, row);
        if self.nodes.is_empty() && file.is_none() {
            return Ok(());
        }
        let above = |row: &usize| document.instances[*row].parent_index;
        let mut path = std::iter::successors(Some(row), above)
            .map(|row| document.instances[row].name.as_str())
            .chain(self.above.iter().rev().map(String::as_str))
            .collect::<Vec<_>>();
        path.reverse();
        let class_name = document.instances[row].class_name.as_str();
        let sets = |properties: &Map<String, Value>, attributes: &Map<String, Value>| {
            let values = match scope {
                PropertyScope::Attribute => attributes,
                _ => properties,
            };
            let named = |given: &&String| {
                if names.contains(&given.as_str()) || scope == PropertyScope::Attribute {
                    return names.contains(&given.as_str());
                }
                if given.as_str() == "Disabled" {
                    return names.contains(&"Enabled");
                }
                if let Some(derived) = property_derived_from(class_name, given) {
                    return names.contains(&derived);
                }
                let saved = stored_property_values(class_name, given, Value::Null);
                (saved.iter().flatten()).any(|(saved, _)| names.contains(&saved.as_str()))
            };
            values.keys().find(named).cloned()
        };
        let name = path.join(".");
        let node = self.nodes.iter().find(|(names, _)| *names == path);
        if let Some(given) = node.and_then(|(_, node)| sets(&node.properties, &node.attributes)) {
            let file = self.project_file.file_name().unwrap_or_default().display();
            bail!(
                "{name} has its {given} from {file} under tree.{name}, which wins over the store; change it there"
            );
        }
        let Some(file) = file else {
            return Ok(());
        };
        let metadata = read_metadata_sidecar(&file)?;
        if let Some(given) = sets(&metadata.properties, &metadata.attributes) {
            let file = file.strip_prefix(self.project_file.parent().unwrap_or(&file));
            bail!(
                "{name} has its {given} from {}, which wins over the store; change it there",
                path_slash(file.unwrap_or(Path::new("its metadata file")))
            );
        }
        Ok(())
    }

    fn folder(&self, document: &SettingsBytecode, row: usize) -> Option<PathBuf> {
        if let Some(folder) = self.folders.borrow().get(&row) {
            return folder.clone();
        }
        let instance = &document.instances[row];
        let folder = match instance.parent_index {
            Some(parent) => {
                let above = self.folder(document, parent);
                above.map(|above| above.join(&instance.name))
            }
            None => Some(self.root_folder.clone()),
        };
        let folder = folder.filter(|folder| folder.is_dir());
        self.folders.borrow_mut().insert(row, folder.clone());
        folder
    }

    fn metadata_file(&self, document: &SettingsBytecode, row: usize) -> Option<PathBuf> {
        let instance = &document.instances[row];
        let own = match instance.parent_index {
            Some(parent) => self.folder(document, parent)?.join(&instance.name),
            None => self.root_folder.clone(),
        };
        let name = own.file_name()?.to_string_lossy();
        let mut files = ["meta.json", "meta.jsonc"].into_iter().flat_map(|ending| {
            [
                own.join(format!("init.{ending}")),
                own.with_file_name(format!("{name}.{ending}")),
            ]
        });
        files.find(|file| file.is_file())
    }
}

fn read_metadata_sidecar(source: &Path) -> Result<MetadataSidecar> {
    let (_, value) =
        read_saved(source).with_context(|| format!("Failed to read {}", source.display()))?;
    let mut metadata = value
        .and_then(|value| Ok(serde_json::from_value::<MetadataSidecar>(value)?))
        .with_context(|| format!("Invalid metadata sidecar {}", source.display()))?;
    take_record_properties(&mut metadata.properties, &mut metadata.attributes);
    Ok(metadata)
}

/// Takes what a file for Rojo may say among the properties, and an instance
/// has beside them: its attributes, and a name, which is that of the file.
fn take_record_properties(
    properties: &mut Map<String, Value>,
    attributes: &mut Map<String, Value>,
) {
    properties.remove("Name");
    take_attributes_among(properties, attributes);
}

fn take_attributes_among(properties: &mut Map<String, Value>, attributes: &mut Map<String, Value>) {
    if let Some(Value::Object(given)) = properties.get_mut("Attributes") {
        for (name, value) in std::mem::take(given) {
            attributes.entry(name).or_insert(value);
        }
        properties.remove("Attributes");
    }
}

/// A part of a Rojo project that Rojo writes in a form of its own.
#[derive(Clone, Copy, PartialEq)]
enum RojoPart {
    Project,
    Node,
    SyncRules,
    /// The properties or attributes of a node.
    Values,
    /// One of them, which names its type or is a number, a text or a list.
    Told,
    /// What has fractions in all its numbers, with half or full precision.
    Singles,
    Doubles,
    /// A scale and an offset, or two such pairs.
    Scales,
    Other,
}

impl RojoPart {
    fn place_of(self, field: &str) -> usize {
        let order: &[&str] = match self {
            Self::Project => &[
                "$schema",
                "name",
                "tree",
                "servePort",
                "servePlaceIds",
                "blockedPlaceIds",
                "placeId",
                "gameId",
                "serveAddress",
                "serveAllowedHosts",
                "emitLegacyScripts",
                "globIgnorePaths",
                "syncbackRules",
                "syncRules",
            ],
            // The empty one is for the instances in it.
            Self::Node => &[
                "$className",
                "$id",
                "",
                "$properties",
                "$attributes",
                "$ignoreUnknownInstances",
                "$path",
            ],
            Self::SyncRules => &["pattern", "exclude", "use", "suffix"],
            Self::Singles => &[
                "position",
                "orientation",
                "origin",
                "direction",
                "time",
                "value",
                "color",
                "envelope",
            ],
            _ => &[],
        };
        let field = match self {
            Self::Node if !field.starts_with('$') => "",
            _ => field,
        };
        let place = order.iter().position(|name| *name == field);
        place.unwrap_or(order.len())
    }

    fn of_field(self, field: &str) -> Self {
        match (self, field) {
            (Self::Project, "tree") => Self::Node,
            (Self::Project, "syncRules") => Self::SyncRules,
            (Self::Node, "$properties" | "$attributes")
            | (Self::Values | Self::Told, "Attributes") => Self::Values,
            (Self::Node, name) if !name.starts_with('$') => Self::Node,
            (Self::Values, _) => Self::Told,
            (Self::Told, "Float64") => Self::Doubles,
            (Self::Told, "UDim" | "UDim2") => Self::Scales,
            (
                Self::Told,
                "Float32" | "Vector2" | "Vector3" | "CFrame" | "OptionalCFrame" | "Color3"
                | "NumberRange" | "Rect" | "Ray" | "NumberSequence" | "ColorSequence",
            )
            | (Self::Singles, _) => Self::Singles,
            _ => Self::Other,
        }
    }

    fn of_item(self, index: usize, item: &Value) -> Self {
        match self {
            Self::Told => Self::Doubles,
            Self::Scales if index == 0 && item.is_number() => Self::Singles,
            Self::Scales if item.is_number() => Self::Other,
            part => part,
        }
    }
}

struct AsRojoWritesIt<'a>(&'a Value, RojoPart);

impl Serialize for AsRojoWritesIt<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let Self(value, part) = *self;
        match value {
            Value::Object(fields) if part != RojoPart::Other => {
                let mut fields = fields.iter().collect::<Vec<_>>();
                fields.retain(|(_, value)| part != RojoPart::Project || !value.is_null());
                fields.sort_by_key(|(name, _)| part.place_of(name));
                let fields = fields.into_iter();
                serializer.collect_map(
                    fields.map(|(name, value)| (name, Self(value, part.of_field(name)))),
                )
            }
            Value::Array(items) if part != RojoPart::Other => {
                let items = items.iter().enumerate();
                serializer.collect_seq(items.map(|(at, item)| Self(item, part.of_item(at, item))))
            }
            Value::Number(number) => match (part, number.as_f64()) {
                (RojoPart::Told | RojoPart::Doubles, Some(number)) => {
                    serializer.serialize_f64(number)
                }
                (RojoPart::Singles, Some(number)) => serializer.serialize_f32(number as f32),
                _ => number.serialize(serializer),
            },
            _ => value.serialize(serializer),
        }
    }
}

pub fn run_fmt_project(args: FmtProjectArgs, global_project: Option<&Path>) -> Result<()> {
    let named = args.project.as_deref().or(global_project);
    let mut project_path = resolve_project_path(named, None)?;
    if named.is_none_or(Path::is_dir) {
        // A project that only names a Rojo file has its tree there.
        project_path = load_project(Some(&project_path), None)
            .map_or(project_path, |it| it.tree_file().into_owned());
    }
    let text = fs::read_to_string(&project_path)
        .with_context(|| format!("Failed to read {}", project_path.display()))?;
    let value = parse_jsonc_value(&text)
        .with_context(|| format!("Invalid JSONC in {}", project_path.display()))?;
    let formatted = if has_jsonc_comments(&text)? {
        let formatted = format_jsonc(&text)?;
        if parse_jsonc_value(&formatted)? != value {
            bail!(
                "Formatting {} would change its parsed value",
                project_path.display()
            );
        }
        formatted
    } else if value.get("schemaVersion").is_none() {
        serde_json::to_string_pretty(&AsRojoWritesIt(&value, RojoPart::Project))?
    } else {
        serde_json::to_string_pretty(&value)? + "\n"
    };
    if args.check {
        if text != formatted {
            bail!("{} is not formatted", project_path.display());
        }
        return crate::app::output::emit_global_output(
            &json!({ "ok": true, "path": project_path, "formatted": true }),
            &format!("{} is formatted", project_path.display()),
        );
    }
    let changed = text != formatted;
    if changed {
        write_utf8_file(&project_path, &formatted)?;
    }
    crate::app::output::emit_global_output(
        &json!({ "ok": true, "path": project_path, "formatted": true, "changed": changed }),
        &if changed {
            format!("Formatted {}", project_path.display())
        } else {
            format!("{} is already formatted", project_path.display())
        },
    )
}

fn explain_filter_candidate(
    loaded: &LoadedProject,
    candidate: &FilterCandidate<'_>,
    candidate_path: &str,
) -> Result<(Value, Vec<Value>)> {
    let mut candidate_rules = Vec::new();
    let mut property_filters = BTreeSet::new();
    let mut attribute_filters = BTreeSet::new();
    for (rule_index, rule) in loaded.project.filters.iter().enumerate() {
        if !filter_matches(rule, candidate, FilterScope::Any)? {
            continue;
        }
        let mut entry = Map::new();
        entry.insert("index".to_string(), json!(rule_index));
        entry.insert("action".to_string(), json!(rule.action));
        entry.insert("direction".to_string(), json!(rule.direction));
        entry.insert("candidatePath".to_string(), json!(candidate_path));
        for (key, value) in [
            ("glob", rule.glob.as_ref()),
            ("name", rule.name.as_ref()),
            ("class", rule.class.as_ref()),
            ("isA", rule.is_a.as_ref()),
            ("tag", rule.tag.as_ref()),
            ("attribute", rule.attribute.as_ref()),
            ("property", rule.property.as_ref()),
            ("id", rule.id.as_ref()),
        ] {
            if let Some(value) = value {
                entry.insert(key.to_string(), json!(value));
            }
        }
        candidate_rules.push(Value::Object(entry));
        property_filters.extend(rule.property.iter().cloned());
        attribute_filters.extend(rule.attribute.iter().cloned());
    }
    let mut field_filters = Map::new();
    for property in property_filters {
        field_filters.insert(
            format!("property:{property}"),
            filter_scope_decisions(
                &loaded.project.filters,
                candidate,
                FilterScope::Property(&property),
            )?,
        );
    }
    for attribute in attribute_filters {
        field_filters.insert(
            format!("attribute:{attribute}"),
            filter_scope_decisions(
                &loaded.project.filters,
                candidate,
                FilterScope::Attribute(&attribute),
            )?,
        );
    }
    let mut result = json!({
        "path": candidate_path,
        "id": candidate.id,
        "filesToStudio": if filter_allows_instance(
            &loaded.project.filters,
            FilterDirection::FilesToStudio,
            candidate,
        )? { "include" } else { "ignore" },
        "studioToFiles": if filter_allows_instance(
            &loaded.project.filters,
            FilterDirection::StudioToFiles,
            candidate,
        )? { "include" } else { "ignore" },
        "matchingFilters": candidate_rules,
    });
    if !field_filters.is_empty() {
        result["fieldFilters"] = Value::Object(field_filters);
    }
    let matching = result["matchingFilters"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    Ok((result, matching))
}

fn explain_staged_filter_candidates(
    loaded: &LoadedProject,
    (projection, services): (&ProjectionStage, &[String]),
    staged_absolute: &HashSet<PathBuf>,
    sidecar_target: Option<&[String]>,
    requested_absolute: &Path,
) -> Result<(Vec<Value>, Vec<Value>)> {
    let mut candidates = Vec::new();
    let mut matching_filters = Vec::new();
    for name in services {
        let service = projection.root().join(name);
        let settings = service_settings_path(&service);
        if !settings.is_file() {
            continue;
        }
        let (mut document, mut rows) = crate::bytecode::read_whole_store(&settings)?;
        let source_paths =
            crate::editor::paths::build_editor_source_paths_by_index(&document, name, &service);
        let paths = projection_instance_paths(&document);
        let named = |(index, source_path): (usize, &Option<PathBuf>)| {
            let source_matches = source_path
                .as_deref()
                .is_some_and(|source_path| staged_absolute.contains(&absolute_path(source_path)));
            let transformed_matches = projection
                .transformed_source_for_target(&paths[index])
                .is_some_and(|source| absolute_path(source) == requested_absolute);
            (source_matches
                || transformed_matches
                || sidecar_target == Some(paths[index].as_slice()))
            .then_some(index)
        };
        let named = (source_paths.iter().enumerate())
            .filter_map(named)
            .collect::<Vec<_>>();
        crate::bytecode::fill_rows(&mut document, rows.as_mut(), &named)?;
        for index in named {
            let instance = &document.instances[index];
            let fields = filter_candidate_fields(&instance.properties, &instance.attributes);
            let candidate_path = filter_path_segments(&paths[index]);
            let candidate = fields.candidate(
                &instance.settings_id,
                &candidate_path,
                &instance.name,
                &instance.class_name,
            );
            let (result, matching) = explain_filter_candidate(loaded, &candidate, &candidate_path)?;
            candidates.push(result);
            matching_filters.extend(matching);
        }
    }
    Ok((candidates, matching_filters))
}

pub fn run_explain_path(args: ExplainPathArgs, global_project: Option<&Path>) -> Result<()> {
    let loaded = load_project(args.project.as_deref().or(global_project), None)?;
    let own = own_files(&loaded)?;
    let path = project_path(&loaded.root, &args.path.to_string_lossy());
    let absolute = loaded.root.join(path);
    let relative = absolute
        .strip_prefix(&loaded.root)
        .with_context(|| {
            format!(
                "{} is outside project {}",
                absolute.display(),
                loaded.root.display()
            )
        })?
        .to_path_buf();
    let relative_text = path_slash(&relative);
    let staged_relatives = project_source_to_staged_relatives(&loaded, &absolute)?;
    let maps_to_target = |target: &[String]| {
        let target = target.iter().collect::<PathBuf>();
        staged_relatives
            .iter()
            .any(|relative| relative == &target || relative.starts_with(&target))
    };
    let mut matches = Vec::new();
    for (target, node) in project_tree_nodes(&loaded.project.tree) {
        if let Some(source) = node.path.as_deref() {
            let source = path_slash(source);
            if relative_text == source
                || relative_text.starts_with(&(source.clone() + "/"))
                || maps_to_target(&target)
            {
                matches.push(json!({
                    "kind": "tree",
                    "source": source,
                    "target": target.join("."),
                }));
            }
        }
    }
    for mount in &loaded.project.mounts {
        let source = path_slash(&mount.source);
        if relative_text == source
            || relative_text.starts_with(&(source.clone() + "/"))
            || maps_to_target(&mount.target.segments())
        {
            matches.push(json!({
                "kind": "mount",
                "source": source,
                "target": mount.target,
                "ownership": mount.ownership,
            }));
        }
    }
    for adapter in &loaded.project.adapters {
        let source = path_slash(&adapter.source);
        let output = project_adapter_output_path(&loaded, adapter)?
            .as_deref()
            .and_then(|path| path.strip_prefix(&loaded.root).ok())
            .map(path_slash);
        if relative_text == source
            || output.as_deref() == Some(relative_text.as_str())
            || maps_to_target(&adapter.target.segments())
        {
            matches.push(json!({
                "kind": "adapter",
                "source": source,
                "output": output,
                "target": adapter.target,
                "direction": adapter.direction,
            }));
        }
    }
    let rule_relative = source_owner_relative_path(&loaded, &absolute).unwrap_or(relative);
    let mut rule_matches = Vec::new();
    for (index, rule) in loaded.project.sync_rules.iter().enumerate() {
        if !compile_glob(&rule.pattern)?.is_match(&rule_relative) {
            continue;
        }
        let excluded = match rule.exclude.as_deref() {
            Some(pattern) => compile_glob(pattern)?.is_match(&rule_relative),
            None => false,
        };
        rule_matches.push((index, rule, excluded));
    }
    let selected_rule = rule_matches
        .iter()
        .filter_map(|(index, _, excluded)| (!excluded).then_some(*index))
        .next_back();
    let has_owner_match = !matches.is_empty() || selected_rule.is_some();
    for (index, rule, excluded) in rule_matches {
        let mut entry = Map::new();
        entry.insert("kind".to_string(), json!("syncRule"));
        entry.insert("index".to_string(), json!(index));
        entry.insert("selected".to_string(), json!(selected_rule == Some(index)));
        entry.insert("excluded".to_string(), json!(excluded));
        entry.insert("pattern".to_string(), json!(rule.pattern));
        entry.insert("use".to_string(), json!(rule.middleware));
        entry.insert(
            "targetName".to_string(),
            json!(sync_rule_instance_name(rule, &rule_relative, &absolute)?),
        );
        if let Some(exclude) = &rule.exclude {
            entry.insert("exclude".to_string(), json!(exclude));
        }
        if let Some(suffix) = &rule.suffix {
            entry.insert("suffix".to_string(), json!(suffix));
        }
        matches.push(Value::Object(entry));
    }
    let ignored_by_path = path_is_ignored(&loaded, &absolute)?;
    let services = services_of_source(&loaded, &absolute)?;
    let named = services.iter().map(String::as_str).collect::<Vec<_>>();
    let projection = stage_some(&loaded, own.as_ref().as_ref(), &named, false)?;
    let places = &mut StagedPlaces::of(&loaded)?;
    let staged_absolute =
        project_source_to_staged_paths(&loaded, places, &absolute, projection.root())?;
    let staged_paths = staged_absolute
        .iter()
        .map(|path| {
            path.strip_prefix(projection.root())
                .map_or_else(|_| path_slash(path), path_slash)
        })
        .collect::<Vec<_>>();
    let staged_absolute = staged_absolute
        .into_iter()
        .map(|path| absolute_path(&path))
        .collect::<HashSet<_>>();
    let sidecar_target = if is_metadata_sidecar(&absolute) {
        project_source_to_staged_relative(&loaded, &absolute)?
            .map(|relative| metadata_sidecar_target(&loaded, &relative))
            .transpose()?
    } else {
        None
    };
    let requested_absolute = absolute_path(&absolute);
    let (filter_candidates, matching_filters) = explain_staged_filter_candidates(
        &loaded,
        (&projection, &services),
        &staged_absolute,
        sidecar_target.as_deref(),
        &requested_absolute,
    )?;
    let result = json!({
        "ok": true,
        "project": loaded.path,
        "path": relative_text,
        "matches": matches,
        "filters": matching_filters,
        "filterCandidates": filter_candidates,
        "selectedSyncRule": selected_rule,
        "stagedPaths": staged_paths,
        "ignored": ignored_by_path,
        "owned": has_owner_match && !ignored_by_path,
    });
    let mut result = result;
    crate::app::output::strip_empty(&mut result);
    print_json(&result, args.pretty)
}

fn config_value_text(value: &Value) -> Result<String> {
    match value {
        Value::String(value) => Ok(value.clone()),
        Value::Null => Ok("unset".to_string()),
        _ => Ok(serde_json::to_string(value)?),
    }
}

fn load_config_scope_with_defaults(scope: ConfigScope, root: &Path) -> Result<Value> {
    let configured = load_config_scope(scope, root)?;
    if scope != ConfigScope::Merged {
        return Ok(configured);
    }
    let mut values = json!({});
    for setting in CONFIG_SETTING_SPECS {
        if let Some(default) = setting.default_json {
            set_dotted(&mut values, setting.key, serde_json::from_str(default)?)?;
        }
    }
    merge_json(&mut values, configured);
    Ok(values)
}

fn list_config_settings(args: ConfigListArgs) -> Result<()> {
    let scope = if args.origins {
        ConfigScope::Merged
    } else {
        args.scope
    };
    let values = load_config_scope_with_defaults(scope, &args.root)?;
    let origins = if args.origins {
        config_with_origins(&args.root)?
            .get("origins")
            .and_then(Value::as_object)
            .cloned()
    } else {
        None
    };
    let mut rows = Vec::with_capacity(CONFIG_SETTING_SPECS.len());
    let mut lines = Vec::with_capacity(CONFIG_SETTING_SPECS.len());
    for setting in CONFIG_SETTING_SPECS {
        let value = get_dotted(&values, setting.key)
            .cloned()
            .unwrap_or(Value::Null);
        let choices = if setting.kind == "boolean" {
            "true|false".to_string()
        } else if setting.values.is_empty() {
            setting.kind.to_string()
        } else {
            setting.values.join("|")
        };
        let origin = origins
            .as_ref()
            .and_then(|origins| origins.get(setting.key))
            .and_then(Value::as_str)
            .unwrap_or("default");
        let mut row = json!({ "name": setting.key, "value": value });
        if setting.kind == "boolean" {
            row["values"] = json!([true, false]);
        } else if setting.values.is_empty() {
            row["type"] = Value::String(setting.kind.to_string());
        } else {
            row["values"] = json!(setting.values);
        }
        if args.origins {
            row["origin"] = Value::String(origin.to_string());
        }
        let origin_text = if args.origins {
            format!(" @{origin}")
        } else {
            String::new()
        };
        lines.push(format!(
            "{}={} [{}]{}",
            setting.key,
            config_value_text(&value)?,
            choices,
            origin_text
        ));
        rows.push(row);
    }
    crate::app::output::emit_global_output(&json!({ "settings": rows }), &lines.join("\n"))
}

pub fn run_config(args: ConfigArgs) -> Result<()> {
    match args.command {
        ConfigCommand::Get(args) => {
            let value = load_config_scope_with_defaults(args.scope, &args.root)?;
            let selected = match args.key.as_deref() {
                Some(key) => match get_dotted(&value, key) {
                    Some(value) => value.clone(),
                    None => {
                        config_setting(key)?;
                        Value::Null
                    }
                },
                None => value,
            };
            crate::app::output::emit_global_output(&selected, &config_value_text(&selected)?)
        }
        ConfigCommand::Set(args) => {
            let (key, text) = match (args.key.split_once('='), args.value) {
                (_, Some(value)) => (args.key, value),
                (Some((key, value)), None) => (key.to_string(), value.to_string()),
                (None, None) => {
                    let setting = config_setting(&args.key)?;
                    bail!("{} needs a value, as in {}", setting.key, setting.example());
                }
            };
            let setting = config_setting(&key)?;
            if text == "unset" {
                return run_config(ConfigArgs {
                    command: ConfigCommand::Unset(ConfigUnsetArgs {
                        key,
                        scope: args.scope,
                        root: args.root,
                    }),
                });
            }
            let scope = scope_of(args.scope, setting.key);
            ensure_writable_scope(scope)?;
            let path = writable_config_scope_path(scope, &args.root)?;
            let mut value = read_json_object_or_empty(&path)?;
            // A stored place applies in every folder of the project, so a path
            // to a place file is kept in full instead of relative to this one.
            let parsed = match setting.parse(&text)? {
                Value::String(place) if setting.key == "place" => {
                    Value::String(crate::studio::target::resolved_place_selector(&place))
                }
                parsed => parsed,
            };
            set_dotted(&mut value, setting.key, parsed.clone())?;
            validate_config_scope_change(scope, &args.root, &path, &value)?;
            write_json(&path, &value)?;
            apply_user_audio_change(scope, Some(setting.key))?;
            apply_user_fps_change(scope, Some(setting.key))?;
            crate::app::output::emit_global_output(
                &json!({ "ok": true, "key": setting.key, "value": parsed }),
                &format!("{}={}", setting.key, config_value_text(&parsed)?),
            )
        }
        ConfigCommand::Unset(args) => {
            let scope = scope_of(args.scope, &args.key);
            ensure_writable_scope(scope)?;
            let path = writable_config_scope_path(scope, &args.root)?;
            let mut value = read_json_object_or_empty(&path)?;
            if !remove_dotted(&mut value, &args.key)? {
                config_setting(&args.key)?;
                bail!("{} is not set in {}", args.key, path.display());
            }
            validate_config_scope_change(scope, &args.root, &path, &value)?;
            write_config_scope(&path, &value)?;
            apply_user_audio_change(scope, Some(&args.key))?;
            apply_user_fps_change(scope, Some(&args.key))?;
            crate::app::output::emit_global_output(
                &json!({ "ok": true, "action": "unset", "key": args.key, "path": path }),
                &format!("Removed {} from {}", args.key, path.display()),
            )
        }
        ConfigCommand::Reset(args) => {
            ensure_writable_scope(args.scope)?;
            let path = writable_config_scope_path(args.scope, &args.root)?;
            validate_config_scope_change(args.scope, &args.root, &path, &json!({}))?;
            remove_config_scope(&path)?;
            apply_user_audio_change(args.scope, None)?;
            apply_user_fps_change(args.scope, None)?;
            crate::app::output::emit_global_output(
                &json!({ "ok": true, "action": "reset", "path": path }),
                &format!("Reset {}", path.display()),
            )
        }
        ConfigCommand::List(args) => list_config_settings(args),
        ConfigCommand::Edit(args) => {
            ensure_writable_scope(args.scope)?;
            let path = writable_config_scope_path(args.scope, &args.root)?;
            if !path.exists() {
                write_json(&path, &json!({ "schemaVersion": 1 }))?;
            }
            open_in_editor(&path)
        }
        ConfigCommand::Path(args) => {
            ensure_writable_scope(args.scope)?;
            let path = config_scope_path(args.scope, &args.root)?;
            crate::app::output::emit_global_output(
                &json!({ "ok": true, "path": path }),
                &path.display().to_string(),
            )
        }
        ConfigCommand::Export(args) => {
            let value = load_config_scope(ConfigScope::Merged, &args.root)?;
            let text = serde_json::to_string_pretty(&value)? + "\n";
            if let Some(output) = args.output {
                atomic_write_file(&output, text.as_bytes())?;
                crate::app::output::emit_global_output(
                    &json!({ "ok": true, "path": output }),
                    &format!("Wrote {}", output.display()),
                )
            } else {
                print!("{text}");
                Ok(())
            }
        }
    }
}

pub fn run_validate_project(args: AdapterProjectArgs, global_project: Option<&Path>) -> Result<()> {
    let loaded = load_project(args.project.as_deref().or(global_project), None)?;
    let stage = stage_to_read(&loaded, None)?;
    let projection = compile_projection(&loaded);
    let notes = [
        unbuilt_sources_note(&loaded, &stage)?,
        other_rojo_note(&loaded)?,
    ];
    let notes = notes.into_iter().flatten().collect::<Vec<_>>();
    crate::app::output::emit_with_warning(
        json!({
            "ok": true,
            "entries": projection.entries.len(),
            "adapters": loaded.project.adapters.len(),
            "mounts": loaded.project.mounts.len(),
            "project": loaded.path,
        }),
        format!("Validated {}", loaded.path.display()),
        (!notes.is_empty()).then(|| notes.join(" ")),
    )
}

/// Tells of a Rojo project beside the project file that says something else.
fn other_rojo_note(loaded: &LoadedProject) -> Result<Option<String>> {
    if loaded.project.rojo_project.is_some() || loaded.shares_with_rojo() {
        return Ok(None);
    }
    let path = loaded.root.join("default.project.json");
    if !path.is_file() {
        return Ok(None);
    }
    let rojo = convert_rojo_project(&path)?;
    let maps = |project: &ReniumProject| {
        let sources = (&project.source_root, &project.tree, &project.mounts);
        serde_json::to_value((sources, &project.adapters))
    };
    if maps(&rojo)? == maps(&loaded.project)? {
        return Ok(None);
    }
    let file = loaded.path.file_name().unwrap_or_default().display();
    Ok(Some(format!(
        "{file} and default.project.json map different things, and Renium reads {file} alone. For teammates who use Rojo, write \"rojoProject\": \"default.project.json\" into {file} in place of its tree and mounts: both programs then go by one tree."
    )))
}

pub fn run_adapters(args: AdaptersArgs, global_project: Option<&Path>) -> Result<()> {
    match args.command {
        AdaptersCommand::Validate(args) => run_validate_project(args, global_project),
        AdaptersCommand::Build(args) => {
            let loaded = load_project(args.project.as_deref().or(global_project), None)?;
            validate_project(&loaded)?;
            build_adapters(&loaded, args.check)
        }
        AdaptersCommand::Syncback(args) => {
            let loaded = load_project(args.project.as_deref().or(global_project), None)?;
            validate_project(&loaded)?;
            if args.preview {
                let projection = stage_adapter_syncback_projection(&loaded)?;
                let plan = plan_adapter_syncback(&loaded, projection.root())?;
                let mut operations = plan
                    .writes
                    .iter()
                    .map(|(path, _)| {
                        json!({
                            "action": "write",
                            "path": path,
                            "kind": "adapter-source",
                        })
                    })
                    .collect::<Vec<_>>();
                if plan.baseline_changed {
                    operations.push(json!({
                        "action": "write",
                        "path": plan.baseline_path,
                        "kind": "adapter-baseline",
                    }));
                }
                print_json(
                    &json!({
                        "ok": true,
                        "project": loaded.path,
                        "operations": operations,
                    }),
                    crate::app::output::global_pretty_output(false),
                )?;
                return Ok(());
            }
            let changed = syncback_project_adapters(&loaded, args.check)?;
            crate::app::output::emit_global_output(
                &json!({
                    "ok": true,
                    "checked": args.check,
                    "changed": changed,
                    "project": loaded.path,
                }),
                &format!(
                    "{} {changed} adapter source{}",
                    if args.check { "Checked" } else { "Updated" },
                    if changed == 1 { "" } else { "s" }
                ),
            )
        }
        AdaptersCommand::Watch(args) => {
            let loaded = load_project(args.project.as_deref().or(global_project), None)?;
            validate_project(&loaded)?;
            watch_adapters(&loaded, args.interval_ms)
        }
    }
}

pub fn run_import_rojo(args: ImportRojoArgs) -> Result<()> {
    let requested = args
        .path
        .or_else(crate::app::context::project_override)
        .unwrap_or_else(|| PathBuf::from("."));
    let source = if requested.is_dir() {
        rojo_project_in(&requested)?
            .with_context(|| format!("No *.project.json file exists in {}", requested.display()))?
    } else {
        requested
    };
    // One that went by the Rojo file so far keeps what it says beside it.
    let folder = absolute_path(&source).parent().map(Path::to_path_buf);
    let linked = folder
        .as_deref()
        .and_then(|folder| renium_project_file(folder).transpose())
        .transpose()?
        .map(|path| Ok::<_, anyhow::Error>((load_project_schema(&path, convert_rojo_game)?, path)))
        .transpose()?
        .filter(|(project, _)| {
            project.rojo_project.as_deref().map(Path::as_os_str) == source.file_name()
        });
    let (text, linked) = match linked {
        Some((mut project, path)) => {
            project.rojo_project = None;
            (project_text(&project)?, Some(path))
        }
        None => (rojo_project_text(&source)?, None),
    };
    let left_out = rojo_left_out(&source)?;
    let note = left_out_note(&left_out);
    if args.preview || !(args.apply || args.output.is_some()) {
        print!("{text}");
        if !note.is_empty() {
            crate::app::output::log_global(3, format_args!("[renium] {}{note}", source.display()));
        }
        return Ok(());
    }
    let explicit_output = args.output.is_some();
    let output = args.output.unwrap_or_else(|| {
        source
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(PROJECT_FILE_NAME)
    });
    if absolute_path(&output).parent() != absolute_path(&source).parent() {
        bail!(
            "The paths of {} start at its folder; write the conversion there",
            source.display()
        );
    }
    if output.exists() {
        let current =
            fs::read(&output).with_context(|| format!("Failed to read {}", output.display()))?;
        if current == text.as_bytes() {
            return crate::app::output::emit_global_output(
                &json!({
                    "ok": true,
                    "source": source,
                    "output": output,
                    "changed": false,
                    "leftOut": left_out,
                }),
                &format!(
                    "{} already matches {}{note}",
                    output.display(),
                    source.display()
                ),
            );
        }
        if !args.force && linked != Some(absolute_path(&output)) {
            bail!(
                "{} already exists and differs from the conversion; use --force to replace it",
                output.display()
            );
        }
    }
    atomic_write_file(&output, text.as_bytes())?;
    if !explicit_output {
        let output = absolute_path(&output);
        crate::project::workflows::guide_new_project(
            output.parent().unwrap_or_else(|| Path::new(".")),
        )?;
    }
    crate::app::output::emit_global_output(
        &json!({
            "ok": true,
            "source": source,
            "output": output,
            "changed": true,
            "leftOut": left_out,
        }),
        &format!(
            "Imported {} into {}{note}",
            source.display(),
            output.display()
        ),
    )
}

/// The fields of a Rojo project that its conversion has no place for, each
/// with its value.
pub(crate) fn rojo_left_out(source: &Path) -> Result<Vec<String>> {
    fn unknown_node_fields(path: &str, node: &Value, fields: &mut Vec<String>) {
        const KNOWN: [&str; 7] = [
            "$attributes",
            "$className",
            "$id",
            "$ignoreUnknownInstances",
            "$path",
            "$properties",
            "$tags",
        ];
        for (name, value) in node.as_object().into_iter().flatten() {
            let path = format!("{path}.{name}");
            if !name.starts_with('$') {
                unknown_node_fields(&path, value, fields);
            } else if !KNOWN.contains(&name.as_str()) {
                fields.push(format!("{path} {value}"));
            }
        }
    }
    let project = rojo_project_value(read_jsonc(source)?)?;
    let mut fields = Vec::new();
    for (name, value) in project.as_object().into_iter().flatten() {
        match name.as_str() {
            "$schema" | "globIgnorePaths" | "name" | "syncRules" | "servePlaceIds"
            | "blockedPlaceIds" => {}
            // Studio and Renium find each other without an address.
            "servePort" | "serveAddress" | "serveAllowedHosts" => {}
            "emitLegacyScripts" if value.is_boolean() => {}
            "syncbackRules" => {
                let rules = value.as_object().into_iter().flatten();
                let unknown = rules.filter(|(name, value)| match name.as_str() {
                    "ignoreTrees" | "ignoreProperties" => false,
                    "syncCurrentCamera" => **value == Value::Bool(true),
                    "syncUnscriptable" => **value == Value::Bool(false),
                    _ => true,
                });
                fields.extend(unknown.map(|(rule, value)| format!("{name}.{rule} {value}")));
            }
            "tree" => unknown_node_fields("tree", value, &mut fields),
            _ => fields.push(format!("{name} {value}")),
        }
    }
    Ok(fields)
}

/// What a conversion says about the fields it left out, after its own text.
pub(crate) fn left_out_note(left_out: &[String]) -> String {
    if left_out.is_empty() {
        return String::new();
    }
    format!(
        "; not taken over, as Renium has no setting for it: {}",
        left_out.join(", ")
    )
}

pub(crate) fn rojo_project_text(source: &Path) -> Result<String> {
    project_text(&convert_rojo_project(&absolute_path(source))?)
}

fn project_text(project: &ReniumProject) -> Result<String> {
    let value = serde_json::to_value(project)?;
    Ok(serde_json::to_string_pretty(&value)? + "\n")
}

pub(crate) fn engine_container_class(target: &str) -> Option<&'static str> {
    let (parent, name) = target.split_once('.')?;
    Some(crate::roblox::services::container_class(parent, name)).filter(|class| *class != "Folder")
}

pub fn load_project(explicit: Option<&Path>, start: Option<&Path>) -> Result<LoadedProject> {
    try_load_project(explicit, start)?.ok_or_else(|| no_project(start))
}

/// The file that a folder of a project's files would have, while a command
/// takes the folder for a project without one.
static TAKEN: Mutex<Option<PathBuf>> = Mutex::new(None);

fn is_taken(project_file: &Path) -> bool {
    (TAKEN.lock_recover().as_ref()).is_some_and(|taken| {
        let folder = project_file.parent().and_then(|it| canonical_path(it).ok());
        taken.parent() == folder.as_deref() && taken.file_name() == project_file.file_name()
    })
}

/// The project, or what would be one if a folder of its files, such as a copy
/// of them, had a project file. It is one until the guard drops.
pub(crate) fn load_project_or_files(
    project: Option<&Path>,
) -> Result<(LoadedProject, Option<OnDrop<impl FnOnce() + use<>>>)> {
    if let Some(loaded) = try_load_project(project, None)? {
        return Ok((loaded, None));
    }
    let named = crate::app::context::named_root();
    let start = canonical_path(&resolution_start(named.as_deref())?)?;
    let mut folders = start
        .ancestors()
        .take(if named.is_some() { 1 } else { usize::MAX });
    let folder = folders.find(|folder| {
        let mut services = DEFAULT_SYNC_SERVICES.iter();
        services.any(|service| folder.join("src").join(service).is_dir())
    });
    let folder = folder.ok_or_else(|| no_project(None))?;
    *TAKEN.lock_recover() = Some(folder.join(PROJECT_FILE_NAME));
    let guard = OnDrop::new(|| *TAKEN.lock_recover() = None);
    Ok((load_project(Some(folder), None)?, Some(guard)))
}

/// What decides which project a load gives, while its files stay as they are.
#[derive(PartialEq)]
struct AskedProject {
    explicit: Option<PathBuf>,
    start: Option<PathBuf>,
    place: Option<String>,
    named_root: Option<PathBuf>,
    chosen: Option<PathBuf>,
}

pub fn try_load_project(
    explicit: Option<&Path>,
    start: Option<&Path>,
) -> Result<Option<LoadedProject>> {
    let asked = AskedProject {
        explicit: explicit.map(Path::to_path_buf),
        start: start.map(Path::to_path_buf),
        place: crate::app::context::place_selector(),
        named_root: crate::app::context::named_root(),
        chosen: crate::app::context::project_override(),
    };
    let stands = |held: &Option<LoadedProject>| {
        held.as_ref()
            .is_none_or(|loaded| !is_private(&loaded.root) && super::storage::is_prepared(loaded))
    };
    held_once(asked, stands, || read_project(explicit, start))
}

/// The folder of the scripts of the project at `root`.
pub(crate) fn source_root(root: &Path) -> PathBuf {
    let loaded = try_load_project(None, Some(root)).ok().flatten();
    let source = loaded.map(|loaded| loaded.project.source_root);
    root.join(source.as_deref().unwrap_or(Path::new("src")))
}

fn read_project(explicit: Option<&Path>, start: Option<&Path>) -> Result<Option<LoadedProject>> {
    let _span = crate::app::profile::span("project configuration load");
    let Some(path) = try_resolve_project_path(explicit, start)? else {
        return Ok(None);
    };
    let path = absolute_path(&path);
    let mut project = load_project_schema(&path, convert_rojo_game)?;
    project.keep_services_apart();
    let root = path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let loaded = LoadedProject::new(path, root, project);
    if !is_private(&loaded.root) {
        super::git_filter::keep_set_up(&loaded.root);
    }
    super::storage::prepare(&loaded, false)?;
    cache_script_naming(&loaded.root.join(&loaded.project.source_root), &loaded);
    Ok(Some(loaded))
}

/// A file or folder that a project maps, or a library in it does.
#[derive(Clone, PartialEq)]
pub(crate) struct MappedPart {
    pub(crate) target: Vec<String>,
    /// How many names of the target lead to the library.
    pub(crate) above: usize,
    /// The folder of the project file that names the source.
    pub(crate) root: PathBuf,
    pub(crate) source: PathBuf,
    /// Whether the source is a folder, or would be one once it is there.
    pub(crate) is_folder: bool,
}

/// What the file of a project itself maps, and whether a folder there can be a
/// library, which has a project file of its own.
#[derive(Clone, Default, PartialEq)]
pub(crate) struct OwnParts {
    parts: Vec<MappedPart>,
    nests: bool,
}

pub(crate) fn own_parts(loaded: &LoadedProject) -> Result<OwnParts> {
    Ok(OwnParts {
        parts: parts_of(&loaded.project, &[], &loaded.root),
        nests: maps_folder_projects(loaded)?,
    })
}

fn parts_of(project: &ReniumProject, target: &[String], root: &Path) -> Vec<MappedPart> {
    let nodes = project_tree_nodes(&project.tree).into_iter();
    let nodes = nodes.filter_map(|(target, node)| Some((target, node.path?)));
    let mounts = project.mounts.iter();
    let mounts = mounts.map(|mount| (mount.target.segments(), mount.source.clone()));
    let named = |(inside, source): (Vec<_>, _)| MappedPart {
        target: [target, &inside].concat(),
        above: target.len(),
        root: root.to_path_buf(),
        source,
        is_folder: false,
    };
    nodes.chain(mounts).map(named).collect()
}

/// What a project maps, for a library what that one maps, which stays the same
/// while the `looks` stand.
pub(crate) fn mapped_parts(own: &OwnParts, looks: &mut Looks) -> Vec<MappedPart> {
    let mut sources = own.parts.clone();
    let (mut next, mut read) = (0, HashSet::new());
    while let Some(mapped) = sources.get(next).cloned() {
        next += 1;
        let source = mapped.root.join(&mapped.source);
        let is_folder = looks.at(&source);
        sources[next - 1].is_folder = is_folder.unwrap_or_else(|| source.extension().is_none());
        let file = match is_folder {
            Some(true) if own.nests => default_project_in(&source),
            Some(false) => Some(source).filter(|source| is_nested_project_path(source)),
            _ => None,
        };
        let Some(file) = file else { continue };
        looks.at(&file);
        // What is wrong with it is told where the project is put together.
        let library = load_instance_project(&file).ok();
        let library = library.filter(|(it, _)| it.root.class_name.as_deref() != Some("DataModel"));
        if let Some((library, root)) = library
            && read.insert(file.clone())
        {
            let mut inside = parts_of(&library, &mapped.target, &root);
            inside.retain(|it| validate_relative_portable_path(&it.source, "").is_ok());
            sources.append(&mut inside);
            if looks.at(&root.join(&library.source_root)) == Some(true) {
                next -= 1;
                sources[next].root = root;
                sources[next].source = library.source_root;
            }
        }
    }
    sources
}

/// Makes the folders empty that the project at `root`, a copy of a commit, maps
/// and Git does not hold, such as those of packages. Tells of each folder it
/// maps whether that was one.
pub(crate) fn make_missing_folders(root: &Path) -> Result<Vec<(String, bool)>> {
    let loaded = load_project(Some(root), None)?;
    let parts = mapped_parts(&own_parts(&loaded)?, &mut Looks::default());
    let folders = parts.into_iter().filter(|part| part.is_folder);
    folders
        .map(|part| {
            let folder = part.root.join(&part.source);
            let missing = !folder.exists();
            if missing {
                make_folder(&folder)?;
            }
            Ok((path_slash(&part.source), missing))
        })
        .collect()
}

/// Whether `outer` syncs the folder of the project file at `path`.
pub(crate) fn maps_project(outer: &LoadedProject, path: &Path) -> bool {
    if outer.path == path {
        return false;
    }
    let source = absolute_path(&outer.root.join(&outer.project.source_root));
    let inside = path.strip_prefix(source).ok();
    let service = inside.and_then(|inside| inside.iter().next()?.to_str());
    (projection::source_paths(outer).iter()).any(|source| path.starts_with(source))
        || service.is_some_and(super::storage::names_a_service)
}

/// Whether a project in a folder around the one of the project file at `path`
/// maps it.
pub(crate) fn is_mapped_from_around(path: &Path) -> bool {
    path.ancestors().skip(2).any(|folder| {
        let outer = own_project_file(folder).ok().flatten().and_then(|path| {
            let project = load_project_schema(&path, convert_rojo_game).ok()?;
            Some(LoadedProject::new(path, folder.to_path_buf(), project))
        });
        outer.is_some_and(|outer| maps_project(&outer, path))
    })
}

/// A project in another one, and the folder that its paths start from.
fn load_instance_project(path: &Path) -> Result<(ReniumProject, PathBuf)> {
    let mut project = load_project_schema(path, convert_rojo_instance)?;
    let folder = path.parent().unwrap_or_else(|| Path::new("."));
    let root = project.around_its_files(folder);
    Ok((project, root.unwrap_or_else(|| folder.to_path_buf())))
}

/// Whether a project file above `link` maps it by itself.
pub(crate) fn names_source(link: &Path) -> bool {
    let home = home_directory();
    let above = (link.ancestors().skip(1)).take_while(|folder| home.as_deref() != Some(*folder));
    let files = above.flat_map(|folder| {
        let own = renium_project_file(folder).ok().flatten();
        own.into_iter()
            .chain(rojo_project_files(folder).unwrap_or_default())
    });
    (files.map(|file| parts_of_project(&file)))
        .any(|parts| parts.is_ok_and(|parts| parts.contains(link)))
}

/// The project file at `path` with the files and folders it maps, and those of
/// the project files among them.
pub(crate) fn parts_of_project(path: &Path) -> Result<BTreeSet<PathBuf>> {
    let (project, root) = load_instance_project(path)?;
    let loaded = LoadedProject::new(path.to_path_buf(), root, project);
    let mut parts = BTreeSet::from([path.to_path_buf()]);
    projection::projection_input_roots(
        &loaded,
        &mut parts,
        &mut BTreeSet::new(),
        &mut BTreeSet::new(),
    )?;
    Ok(parts.iter().map(|part| absolute_path(part)).collect())
}

pub(crate) fn load_nested_project(path: &Path) -> Result<LoadedProject> {
    let (project, root) = load_instance_project(path)?;
    let loaded = LoadedProject::new(path.to_path_buf(), root, project);
    super::storage::prepare(&loaded, true)?;
    Ok(loaded)
}

fn load_project_schema(
    path: &Path,
    convert_rojo: fn(&Path, Value) -> Result<ReniumProject>,
) -> Result<ReniumProject> {
    let value = match is_taken(path) {
        true => json!({ "schemaVersion": 1 }),
        false => read_jsonc(path)?,
    };
    schema_of(path, value, convert_rojo)
}

/// The project that the file at `path` says with `value`.
fn schema_of(
    path: &Path,
    value: Value,
    convert_rojo: fn(&Path, Value) -> Result<ReniumProject>,
) -> Result<ReniumProject> {
    let of_rojo = |path: &Path, value| {
        convert_rojo(path, value)
            .with_context(|| format!("Invalid Rojo project schema in {}", path.display()))
    };
    if value.get("schemaVersion").is_none() {
        return of_rojo(path, value);
    }
    let own = serde_json::from_value::<ReniumProject>(value)
        .with_context(|| format!("Invalid Renium project schema in {}", path.display()))?;
    let Some(file) = own.rojo_project.clone() else {
        return Ok(own);
    };
    if file.components().count() != 1 || !is_rojo_project(&file) {
        bail!(
            "rojoProject in {} names {}; it takes the name of a Rojo project file in the same folder, such as default.project.json",
            path.display(),
            file.display()
        );
    }
    if !own.tree.is_empty() || !is_default(&own.root) {
        bail!(
            "{} goes by the tree of {}, so it can have none of its own: move its \"tree\" there, or take \"rojoProject\" out",
            path.display(),
            file.display()
        );
    }
    let source = path.with_file_name(&file);
    if !source.is_file() {
        bail!(
            "{} goes by {}, which does not exist; correct \"rojoProject\" there",
            path.display(),
            file.display()
        );
    }
    let value = read_jsonc(&source)?;
    Ok(own.on_top_of(of_rojo(&source, value)?))
}

/// Remembers the script names of the project for `root`, which is its source or
/// a staged copy, and for what it maps.
pub fn cache_script_naming(root: &Path, loaded: &LoadedProject) {
    cache_nested_script_naming(root, loaded, loaded.shares_with_rojo());
}

/// `cache_script_naming` for a project in another one, which says whether files
/// of one name are `apart`.
fn cache_nested_script_naming(root: &Path, loaded: &LoadedProject, apart: bool) {
    let sources = named_sources(loaded).collect::<Vec<_>>();
    let root = absolute_path(root);
    let of_root = ProjectScriptNaming {
        keeps_folders: sources.iter().any(|source| root.starts_with(source)),
        apart,
        ..project_script_naming(&loaded.project)
    };
    let mapped = Arc::new(ProjectScriptNaming {
        keeps_folders: true,
        ..of_root.clone()
    });
    let sources = sources
        .into_iter()
        .map(|source| (naming_key(&source), mapped.clone()));
    let mut cache = SCRIPT_NAMING_CACHE.lock_recover();
    cache.insert(naming_key(&root), Arc::new(of_root));
    cache.extend(sources);
}

/// An absolute folder in the spelling that `Path::ancestors` gives it, with the
/// drive of Windows in a capital letter.
fn naming_key(folder: &Path) -> OsString {
    let folder = folder.components().as_path().as_os_str();
    match folder.to_str().map(str::as_bytes) {
        Some([drive @ b'a'..=b'z', b':', ..]) if cfg!(windows) => {
            let mut upper = OsString::from(char::from(drive.to_ascii_uppercase()).to_string());
            upper.push(&folder.to_str().unwrap_or_default()[1..]);
            upper
        }
        _ => folder.to_os_string(),
    }
}

pub(crate) fn remove_cached_script_naming(root: &Path) {
    super::storage::forget(root);
    let root = naming_key(&absolute_path(root));
    let mut cache = SCRIPT_NAMING_CACHE.lock_recover();
    cache.retain(|path, _| !Path::new(path).starts_with(&root));
}

/// The script names of a staged folder and of those below it that have their
/// own.
fn script_namings_below(folder: &Path) -> Vec<(PathBuf, ProjectScriptNaming)> {
    let folder = naming_key(&absolute_path(folder));
    let cache = SCRIPT_NAMING_CACHE.lock_recover();
    let below = cache.iter().filter_map(|(path, naming)| {
        let below = Path::new(path).strip_prefix(&folder).ok()?;
        Some((below.to_path_buf(), naming.as_ref().clone()))
    });
    below.collect()
}

/// Gives a staged folder the script names of another copy of it.
fn take_script_namings(folder: &Path, namings: Vec<(PathBuf, ProjectScriptNaming)>) {
    let folder = absolute_path(folder);
    let namings = namings.into_iter();
    let namings =
        namings.map(|(below, naming)| (naming_key(&folder.join(below)), Arc::new(naming)));
    SCRIPT_NAMING_CACHE.lock_recover().extend(namings);
}

pub fn project_script_naming(project: &ReniumProject) -> ProjectScriptNaming {
    ProjectScriptNaming::from_export(project.script_extension, project.export_naming.clone())
}

#[cfg(test)]
thread_local! {
    pub(crate) static NAMINGS_ASKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub fn cached_script_naming(root: &Path) -> Arc<ProjectScriptNaming> {
    #[cfg(test)]
    NAMINGS_ASKED.with(|asked| asked.set(asked.get() + 1));
    let root = naming_key(&absolute_path(root));
    let cache = SCRIPT_NAMING_CACHE.lock_recover();
    let mut folders = Path::new(&root).ancestors();
    let naming = folders.find_map(|folder| cache.get(folder.as_os_str()));
    naming.cloned().unwrap_or_default()
}

/// The naming of everything below `root`, where no folder there has one of
/// its own.
pub(crate) fn script_naming_throughout(root: &Path) -> Option<Arc<ProjectScriptNaming>> {
    let absolute = PathBuf::from(naming_key(&absolute_path(root)));
    let has_others = (SCRIPT_NAMING_CACHE.lock_recover().keys())
        .map(Path::new)
        .any(|path| path != absolute && path.starts_with(&absolute));
    (!has_others).then(|| cached_script_naming(root))
}

pub fn resolve_project_path(explicit: Option<&Path>, start: Option<&Path>) -> Result<PathBuf> {
    try_resolve_project_path(explicit, start)?.ok_or_else(|| no_project(start))
}

pub fn try_resolve_project_path(
    explicit: Option<&Path>,
    start: Option<&Path>,
) -> Result<Option<PathBuf>> {
    try_resolve_project_path_for_place(
        explicit,
        start,
        crate::app::context::place_selector().as_deref(),
        crate::app::context::named_root().as_deref(),
    )
}

fn try_resolve_project_path_for_place(
    explicit: Option<&Path>,
    start: Option<&Path>,
    place: Option<&str>,
    named_root: Option<&Path>,
) -> Result<Option<PathBuf>> {
    // A place file names an open Studio, never a place of the project.
    let place = place.filter(|selector| {
        !selector.trim().is_empty() && !crate::studio::target::names_place_file(selector)
    });
    if let Some(explicit) = explicit {
        if explicit.is_dir() {
            return match project_file_in(explicit, explicit, place, true)? {
                None => project_file_in_place(explicit).map(Some),
                found => Ok(found),
            };
        }
        if !explicit.is_file() {
            bail!("Project file does not exist: {}", explicit.display());
        }
        return Ok(Some(explicit.to_path_buf()));
    }
    let real = |path: &Path| canonical_path(path).unwrap_or_else(|_| absolute_path(path));
    let named_root = named_root.map(real);
    let user_stands_here = start.is_none_or(Path::is_relative) || named_root.is_some();
    let start = resolution_start(start)?;
    let is_file = start.is_file();
    let start_dir = if is_file {
        start
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    } else {
        start
    };
    if user_stands_here
        && named_root.is_none()
        && place.is_some()
        && let Some(place) = resolve_experience_place(&start_dir, place)?
    {
        return project_file_in_place(&place.root).map(Some);
    }
    // A file in a library belongs to the project of the command that maps it.
    let project = crate::app::context::project_override().map(|project| real(&project));
    let of_library = |found: &PathBuf, folder: &Path| {
        // One of another name stands for an instance among the files there.
        let is_a_file_there = || is_rojo_project(found) && default_project_in(folder).is_none();
        project.as_ref() != Some(&real(found))
            && ((is_file || *folder != *start_dir) && super::storage::is_mapped_library(found)
                || is_a_file_there() && is_mapped_from_around(found))
    };
    let chosen = project.as_ref().filter(|project| project.is_file());
    let mut current = start_dir.clone();
    loop {
        // The file a command names goes before the usual one beside it.
        if let Some(chosen) = chosen.filter(|chosen| chosen.parent() == Some(&*real(&current))) {
            return Ok(chosen.file_name().map(|name| current.join(name)));
        }
        let found = project_file_in(&current, &start_dir, place, user_stands_here)?
            .filter(|found| !of_library(found, &current));
        if found.is_some()
            || named_root.as_deref() == Some(real(&current).as_path())
            || !current.pop()
        {
            return Ok(found);
        }
    }
}

/// The folder of the project, or the current one where there is no project or
/// none of its places is chosen.
pub(crate) fn project_or_current_folder(project: Option<&Path>) -> Result<PathBuf> {
    match no_place_chosen(try_load_project(project, None))? {
        Some(loaded) => Ok(loaded.root),
        // The folder of several places, of which the command chose none.
        None => match project {
            Some(named) => Ok(absolute_path(named)),
            None => env::current_dir().context("Failed to read the current directory"),
        },
    }
}

pub(crate) fn no_project(start: Option<&Path>) -> anyhow::Error {
    if let Some(root) = crate::app::context::named_root() {
        return anyhow::anyhow!(
            "No Renium project in {}; create one with `rbx init {}`",
            root.display(),
            path_word(&root)
        );
    }
    anyhow::anyhow!(
        "No Renium project in {} or its parents; run the command from the project folder, name that in front of it (`rbx -r DIR COMMAND`), or create one with `rbx init`",
        absolute_path(start.unwrap_or_else(|| Path::new("."))).display()
    )
}

/// The upward search pops path components, so a relative start such as `.`
/// is made absolute first; otherwise it runs out of components at once and
/// never looks above the current directory.
fn resolution_start(start: Option<&Path>) -> Result<PathBuf> {
    match start {
        Some(path) => Ok(absolute_path(path)),
        None => env::current_dir().context("Failed to read the current directory"),
    }
}

/// The project file `directory` itself holds. In the root folder of a project
/// with several places that is the file of the place `start` is in or `place`
/// names, else, for the user who stands there, of the one open in Studio.
fn project_file_in(
    directory: &Path,
    start: &Path,
    place: Option<&str>,
    user_stands_here: bool,
) -> Result<Option<PathBuf>> {
    if let Some(project) = renium_project_file(directory)? {
        return Ok(Some(project));
    }
    if directory.join(EXPERIENCE_FILE).is_file() {
        let root = match resolve_experience_place(start, place) {
            Err(error) if user_stands_here && place.is_none() => {
                crate::daemon::try_daemon_project_root(directory)
                    .ok()
                    .flatten()
                    .ok_or(error)?
            }
            chosen => match chosen? {
                Some(place) => place.root,
                None => return Ok(None),
            },
        };
        return project_file_in_place(&root).map(Some);
    }
    rojo_project_in(directory)
}

fn project_file_in_place(root: &Path) -> Result<PathBuf> {
    own_project_file(root)?
        .with_context(|| format!("No Renium or Rojo project exists in {}", root.display()))
}

/// The Renium or Rojo project file of a folder that is not the root of a
/// project with several places.
pub(crate) fn own_project_file(directory: &Path) -> Result<Option<PathBuf>> {
    match renium_project_file(directory)? {
        None => rojo_project_in(directory),
        found => Ok(found),
    }
}

pub(crate) fn renium_project_file(directory: &Path) -> Result<Option<PathBuf>> {
    let jsonc = directory.join(PROJECT_FILE_NAME);
    let json = directory.join(PROJECT_JSON_FILE_NAME);
    match (jsonc.is_file(), json.is_file()) {
        (true, false) => Ok(Some(jsonc)),
        (false, true) => Ok(Some(json)),
        (true, true) => bail!(
            "{} contains both {} and {}; keep one project file",
            directory.display(),
            PROJECT_FILE_NAME,
            PROJECT_JSON_FILE_NAME
        ),
        (false, false) => Ok(Some(jsonc).filter(|file| is_taken(file))),
    }
}

/// The Rojo project `file` of `directory`, given by its name or a path to it.
pub(crate) fn rojo_project_named(directory: &Path, file: &Path) -> Result<PathBuf> {
    let name = file.file_name().context("--rojo takes a file")?;
    let project = absolute_path(directory).join(name);
    let given = [directory.join(file), file.to_path_buf()];
    if !is_rojo_project(&project)
        || !project.is_file()
        || !given.iter().any(|given| absolute_path(given) == project)
    {
        bail!(
            "{} is no Rojo project file in {}",
            file.display(),
            directory.display()
        );
    }
    Ok(project)
}

/// The Rojo project of a folder: its default.project.json, as in Rojo, or the
/// only one there is.
pub(crate) fn rojo_project_in(directory: &Path) -> Result<Option<PathBuf>> {
    let directory = absolute_path(directory);
    let noted = parts::noted_project_file(&directory);
    if let Some(default) = noted.or_else(|| default_project_in(&directory)) {
        return Ok(Some(default));
    }
    let mut projects = rojo_project_files(&directory)?;
    if projects.len() > 1 {
        let names = projects
            .iter()
            .filter_map(|path| path.file_name()?.to_str())
            .collect::<Vec<_>>()
            .join(", ");
        let first = projects[0].file_name().unwrap_or_default();
        let current = env::current_dir().unwrap_or_default();
        let here = match directory.strip_prefix(current) {
            Ok(here) if here.as_os_str().is_empty() => Path::new("."),
            Ok(here) => here,
            Err(_) => &directory,
        };
        bail!(
            "{} holds several Rojo projects: {names}. Name the one to go by, as in `rbx init {} --rojo {}`",
            directory.display(),
            path_word(here),
            path_word(Path::new(first))
        );
    }
    Ok(projects.pop())
}

pub(crate) fn holds_project(directory: &Path) -> bool {
    [PROJECT_FILE_NAME, PROJECT_JSON_FILE_NAME, EXPERIENCE_FILE]
        .iter()
        .any(|name| directory.join(name).is_file())
        || rojo_project_files(directory).is_ok_and(|projects| !projects.is_empty())
}

pub(crate) fn rojo_project_files(directory: &Path) -> Result<Vec<PathBuf>> {
    if !directory.is_dir() {
        return Ok(Vec::new());
    }
    let mut projects = Vec::new();
    for entry in reach(directory, |at| fs::read_dir(at))? {
        let path = entry?.path();
        if is_rojo_project(&path) && !crate::system::listing::is_apple_double(&path) {
            projects.push(path);
        }
    }
    projects.sort();
    Ok(projects)
}

pub(crate) fn is_rojo_project(path: &Path) -> bool {
    path.file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| {
            (ends_with_ignore_ascii_case(name, ".project.json")
                || ends_with_ignore_ascii_case(name, ".project.jsonc"))
                && !name.eq_ignore_ascii_case(PROJECT_JSON_FILE_NAME)
                && !name.eq_ignore_ascii_case(PROJECT_FILE_NAME)
        })
}

pub fn load_merged_config(root: &Path) -> Result<Value> {
    load_merged_config_with_override(root, None)
}

pub(crate) fn user_studio_audio_mode() -> Result<Value> {
    let config = read_json_object_or_empty(&user_config_path()?)?;
    Ok(config
        .get("studioAudioMode")
        .cloned()
        .unwrap_or(json!("off")))
}

pub(crate) fn set_user_studio_audio_mode(mode: Value) -> Result<()> {
    let mut value = read_json_object_or_empty(&user_config_path()?)?;
    if value.get("studioAudioMode") != Some(&mode) {
        value["studioAudioMode"] = mode;
        validate_merged_config(&value)?;
        write_json(&writable_user_config_path()?, &value)?;
    }
    Ok(())
}

fn apply_user_audio_change(scope: ConfigScope, key: Option<&str>) -> Result<()> {
    if scope == ConfigScope::User && key.is_none_or(|key| key == "studioAudioMode") {
        let status = crate::studio::audio::global::command(crate::studio::audio::Action::Status)?;
        anyhow::ensure!(
            status["ok"] == true,
            "Studio audio setting was saved, but some windows could not apply it: {status}"
        );
    }
    Ok(())
}

/// The settings that only the user can give, for every Studio here.
const USER_SETTINGS: [&str; 6] = [
    reach::SETTING,
    "studioAudioMode",
    "studioFpsMode",
    "studioProgram",
    "studioHeadlessProgram",
    "studioHeadlessTurns",
];

/// Programs the editor starts, which it takes from the user's settings alone.
const PROGRAM_SETTINGS: [&str; 4] = [
    "cliPath",
    "gitSync.gitPath",
    "link.gitPath",
    "wallySync.wallyPath",
];

impl ConfigArgs {
    /// Whether it sets which programs run here, or which projects are trusted.
    pub(crate) fn chooses_programs(&self) -> bool {
        let ConfigCommand::Set(set) = &self.command else {
            return false;
        };
        let key = set.key.split('=').next().unwrap_or_default();
        config_setting(key).is_ok_and(|setting| {
            let own = [reach::SETTING, "studioProgram", "studioHeadlessProgram"];
            own.contains(&setting.key) || PROGRAM_SETTINGS.contains(&setting.key)
        })
    }
}

/// Where a setting goes: the scope a command named, else the only one it can have.
fn scope_of(named: Option<ConfigScope>, key: &str) -> ConfigScope {
    named.unwrap_or(
        match USER_SETTINGS.contains(&key) || PROGRAM_SETTINGS.contains(&key) {
            true => ConfigScope::User,
            false => ConfigScope::Place,
        },
    )
}

fn validate_scope(scope: ConfigScope, value: &Value) -> Result<()> {
    for key in USER_SETTINGS {
        anyhow::ensure!(
            scope == ConfigScope::User || value.get(key).is_none(),
            "{key} is global; set it without `--scope`"
        );
    }
    Ok(())
}

pub(crate) fn user_studio_fps_mode() -> Result<Value> {
    let config = read_json_object_or_empty(&user_config_path()?)?;
    Ok(config
        .get("studioFpsMode")
        .cloned()
        .unwrap_or(json!("default")))
}

/// What the user names to open places with: `roblox`, `renium`, or the program
/// of Renium Studio where it is not installed. A project cannot name it: it
/// would choose what runs here.
pub(crate) fn user_studio_program() -> Result<Option<String>> {
    user_program("studioProgram")
}

/// The program that runs Studio without a window, where it is not installed.
pub(crate) fn user_headless_program() -> Result<Option<PathBuf>> {
    Ok(user_program("studioHeadlessProgram")?.map(PathBuf::from))
}

/// The kind of Studio that a turn opens for itself, where the user chose one.
pub(crate) fn user_turn_studio() -> Option<crate::studio::renium::Kind> {
    let config = read_json_object_or_empty(&user_config_path().ok()?).ok()?;
    Some(match config["studioHeadlessTurns"].as_bool()? {
        true => crate::studio::renium::Kind::Headless,
        false => crate::studio::renium::Kind::Usual,
    })
}

fn user_program(key: &str) -> Result<Option<String>> {
    let config = read_json_object_or_empty(&user_config_path()?)?;
    let program = config[key].as_str().filter(|program| !program.is_empty());
    Ok(program.map(str::to_owned))
}

pub(crate) fn set_user_studio_fps_mode(mode: Value) -> Result<()> {
    let mut value = read_json_object_or_empty(&user_config_path()?)?;
    if value.get("studioFpsMode") != Some(&mode) {
        value["studioFpsMode"] = mode;
        validate_merged_config(&value)?;
        write_json(&writable_user_config_path()?, &value)?;
    }
    Ok(())
}

fn apply_user_fps_change(scope: ConfigScope, key: Option<&str>) -> Result<()> {
    if scope == ConfigScope::User && key.is_none_or(|key| key == "studioFpsMode") {
        if crate::studio::fps::helpers_disabled()
            && (key.is_none() || user_studio_fps_mode().ok() == Some(json!("default")))
        {
            return Ok(());
        }
        let status = crate::studio::fps::global::command(crate::studio::fps::Action::Status)?;
        anyhow::ensure!(
            status["ok"] == true,
            "Studio FPS setting was saved, but some windows could not apply it: {status}"
        );
    }
    Ok(())
}

fn load_merged_config_with_override(
    root: &Path,
    scope_override: Option<(&Path, &Value)>,
) -> Result<Value> {
    let mut merged = json!({ "schemaVersion": 1 });
    let (layers, project) = merged_layers(root)?;
    for (scope, path) in layers {
        if let Some((override_path, override_value)) = scope_override
            && absolute_path(override_path) == absolute_path(&path)
        {
            validate_scope(scope, override_value)?;
            merge_json(&mut merged, override_value.clone());
        } else if path.is_file() {
            let value = read_json_object_or_empty(&path)?;
            validate_scope(scope, &value)?;
            merge_json(&mut merged, value);
        }
    }
    if let Some(project) = project.filter(|loaded| loaded.project.settings.is_object()) {
        validate_scope(ConfigScope::Place, &project.project.settings)?;
        merge_json(&mut merged, project.project.settings);
    }
    validate_merged_config(&merged)?;
    Ok(merged)
}

fn validate_config_scope_change(
    scope: ConfigScope,
    root: &Path,
    path: &Path,
    value: &Value,
) -> Result<()> {
    if scope == ConfigScope::Merged {
        bail!("Merged configuration has no writable path");
    }
    load_merged_config_with_override(root, Some((path, value))).map(drop)
}

fn validate_merged_config(value: &Value) -> Result<()> {
    fn visit(prefix: &str, value: &Value) -> Result<()> {
        let object = value
            .as_object()
            .with_context(|| format!("Configuration key '{prefix}' must be an object"))?;
        for (key, value) in object {
            let path = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            match path.as_str() {
                "gitSync" | "wallySync" | "liveSync" | "link" => visit(&path, value)?,
                "schemaVersion" if value.as_u64() == Some(1) => {}
                "schemaVersion" => bail!("Configuration key 'schemaVersion' must be the integer 1"),
                path if RETIRED_SETTINGS.contains(&path) => {}
                path => config_setting(path)?.check(value)?,
            }
        }
        Ok(())
    }

    visit("", value)
}

#[derive(Clone, Copy)]
enum FilterScope<'a> {
    Any,
    Instance,
    Property(&'a str),
    Attribute(&'a str),
}

pub fn filter_allows_instance(
    rules: &[FilterRule],
    direction: FilterDirection,
    candidate: &FilterCandidate<'_>,
) -> Result<bool> {
    filter_allows_scope(rules, direction, candidate, FilterScope::Instance)
}

pub fn filter_allows_property(
    rules: &[FilterRule],
    direction: FilterDirection,
    candidate: &FilterCandidate<'_>,
    property: &str,
) -> Result<bool> {
    filter_allows_scope(rules, direction, candidate, FilterScope::Property(property))
}

pub fn filter_allows_attribute(
    rules: &[FilterRule],
    direction: FilterDirection,
    candidate: &FilterCandidate<'_>,
    attribute: &str,
) -> Result<bool> {
    filter_allows_scope(
        rules,
        direction,
        candidate,
        FilterScope::Attribute(attribute),
    )
}

fn filter_allows_scope(
    rules: &[FilterRule],
    direction: FilterDirection,
    candidate: &FilterCandidate<'_>,
    scope: FilterScope<'_>,
) -> Result<bool> {
    let mut allowed = true;
    for rule in rules {
        if rule.direction != FilterDirection::Both && rule.direction != direction {
            continue;
        }
        let applies = match scope {
            FilterScope::Any => true,
            FilterScope::Instance => rule.property.is_none() && rule.attribute.is_none(),
            FilterScope::Property(property) => {
                rule.attribute.is_none()
                    && rule
                        .property
                        .as_deref()
                        .is_none_or(|expected| expected == property)
            }
            FilterScope::Attribute(attribute) => {
                rule.property.is_none()
                    && rule
                        .attribute
                        .as_deref()
                        .is_none_or(|expected| expected == attribute)
            }
        };
        if !applies {
            continue;
        }
        if filter_matches(rule, candidate, scope)? {
            allowed = matches!(&rule.action, FilterAction::Include);
        }
    }
    Ok(allowed)
}

fn filter_scope_decisions(
    rules: &[FilterRule],
    candidate: &FilterCandidate<'_>,
    scope: FilterScope<'_>,
) -> Result<Value> {
    Ok(json!({
        "filesToStudio": if filter_allows_scope(
            rules,
            FilterDirection::FilesToStudio,
            candidate,
            scope,
        )? { "include" } else { "ignore" },
        "studioToFiles": if filter_allows_scope(
            rules,
            FilterDirection::StudioToFiles,
            candidate,
            scope,
        )? { "include" } else { "ignore" },
    }))
}

fn filter_matches(
    rule: &FilterRule,
    candidate: &FilterCandidate<'_>,
    scope: FilterScope<'_>,
) -> Result<bool> {
    if let Some(pattern) = rule.glob.as_deref() {
        let matcher = compile_glob(pattern)?;
        if !matcher.is_match(candidate.path) {
            return Ok(false);
        }
    }
    if let Some(name) = rule.name.as_deref()
        && candidate.name != name
    {
        return Ok(false);
    }
    if let Some(class) = rule.class.as_deref()
        && candidate.class != class
    {
        return Ok(false);
    }
    if let Some(class) = rule.is_a.as_deref()
        && !crate::bytecode::inherits(candidate.class, class)
    {
        return Ok(false);
    }
    if let Some(tag) = rule.tag.as_deref()
        && !candidate.tags.contains(tag)
    {
        return Ok(false);
    }
    if !matches!(scope, FilterScope::Attribute(_))
        && let Some(attribute) = rule.attribute.as_deref()
        && !candidate.attributes.contains(attribute)
    {
        return Ok(false);
    }
    if !matches!(scope, FilterScope::Property(_))
        && let Some(property) = rule.property.as_deref()
        && !candidate.properties.contains(property)
    {
        return Ok(false);
    }
    if let Some(id) = rule.id.as_deref()
        && candidate.id != id
    {
        return Ok(false);
    }
    Ok(rule.glob.is_some()
        || rule.name.is_some()
        || rule.class.is_some()
        || rule.is_a.is_some()
        || rule.tag.is_some()
        || rule.attribute.is_some()
        || rule.property.is_some()
        || rule.id.is_some())
}

fn read_jsonc(path: &Path) -> Result<Value> {
    let (_, value) =
        read_saved(path).with_context(|| format!("Failed to read {}", path.display()))?;
    value.with_context(|| format!("Invalid JSONC in {}", path.display()))
}

/// How long the save of a JSON file may take, which is empty or half there
/// meanwhile, and which Windows may not let others read.
const ONE_SAVE: Duration = Duration::from_millis(100);

/// The text of the JSON file `path` and what it says, once a save that is
/// under way has ended.
pub(super) fn read_saved(path: &Path) -> std::io::Result<(Vec<u8>, Result<Value>)> {
    let started = Instant::now();
    loop {
        let read = fs::read(path).map(|text| {
            let value = std::str::from_utf8(&text).map_err(anyhow::Error::from);
            let value = value.and_then(parse_jsonc_value);
            (text, value)
        });
        let is_whole = matches!(&read, Ok((_, Ok(_))));
        if is_whole || started.elapsed() > ONE_SAVE || !is_just_written(path) {
            return read;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn is_just_written(path: &Path) -> bool {
    let written = fs::metadata(path).and_then(|file| file.modified());
    // The clock of a file can be ahead of ours.
    written.is_ok_and(|at| at.elapsed().is_ok_and(|ago| ago < ONE_SAVE) || at.elapsed().is_err())
}

fn rojo_project_value(value: Value) -> Result<Value> {
    if !value.is_object() {
        bail!("Rojo project root must be an object");
    }
    if !value["tree"].is_object() {
        bail!("Rojo project is missing an object-valued tree");
    }
    Ok(value)
}

/// A Rojo project as the game it builds. One that describes an instance
/// instead, as a library does, is a game with that instance in
/// ReplicatedStorage, and builds the instance alone.
pub(crate) fn convert_rojo_project(path: &Path) -> Result<ReniumProject> {
    convert_rojo_game(path, read_jsonc(path)?)
}

fn convert_rojo_game(path: &Path, value: Value) -> Result<ReniumProject> {
    let root = path.parent().unwrap_or_else(|| Path::new("."));
    let mut value = rojo_project_value(value)?;
    let class_name = value["tree"].get("$className").and_then(Value::as_str);
    let describes_a_game = class_name.map_or_else(
        || value["tree"].get("$path").is_none(),
        |name| name == "DataModel",
    );
    if describes_a_game {
        let mut project = convert_rojo_value(path, &value)?;
        project.keep_services_apart_of_libraries(root);
        return Ok(project);
    }
    let name = match value.get("name").and_then(Value::as_str) {
        Some(name) => name.to_string(),
        None => folder_name(path.parent()),
    };
    value["tree"] = json!({ "ReplicatedStorage": { name.as_str(): value["tree"].take() } });
    let mut project = convert_rojo_value(path, &value)?;
    project.keep_services_apart_of_libraries(root);
    project.build_target = Some(rojo_target(&["ReplicatedStorage".to_string(), name]));
    Ok(project)
}

/// A Rojo project that another one maps. Where its tree has no `$path` of its
/// own it takes no more than its nodes name.
fn convert_rojo_instance(path: &Path, value: Value) -> Result<ReniumProject> {
    let value = rojo_project_value(value)?;
    let mut project = convert_rojo_value(path, &value)?;
    if value["tree"].get("$path").is_none() {
        project.source_root = PathBuf::from(SOURCES_APART);
    }
    Ok(project)
}

fn folder_name(folder: Option<&Path>) -> String {
    folder
        .and_then(Path::file_name)
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

/// The `$path` of a Rojo node, and whether it may be missing.
fn rojo_path(node: &Map<String, Value>) -> Option<(&str, bool)> {
    let path = node.get("$path")?;
    let optional = path.get("optional");
    Some((optional.unwrap_or(path).as_str()?, optional.is_some()))
}

fn rojo_target(segments: &[String]) -> ProjectTarget {
    if segments.iter().any(|segment| segment.contains('.')) {
        ProjectTarget::from_parts(segments.to_vec(), Vec::new())
    } else {
        ProjectTarget::Shorthand(segments.join("."))
    }
}

fn convert_rojo_value(path: &Path, value: &Value) -> Result<ReniumProject> {
    let object = value
        .as_object()
        .context("Rojo project root must be an object")?;
    let tree_value = object
        .get("tree")
        .and_then(Value::as_object)
        .context("Rojo project is missing an object-valued tree")?;
    let mut project = ReniumProject {
        name: object
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string),
        ..ReniumProject::default()
    };
    if let Some((source_root, optional)) = rojo_path(tree_value) {
        project.source_root = PathBuf::from(source_root);
        project.optional_root = optional;
    } else {
        project.names_its_sources = true;
    }
    // Rojo takes the first of the project's rules that matches a file, then its
    // own; here the last match counts.
    project.sync_rules = rojo_default_sync_rules();
    let rules = object.get("syncRules").and_then(Value::as_array);
    let rules = rules.map_or(&[][..], Vec::as_slice);
    for (index, value) in rules.iter().enumerate().rev() {
        let mut rule = value.clone();
        if let Some(rule) = rule.as_object_mut() {
            // Rojo passes over what it does not know.
            rule.retain(|name, _| ["pattern", "exclude", "use", "suffix"].contains(&&**name));
        }
        let rule: SyncRule = serde_json::from_value(rule)
            .with_context(|| format!("Invalid Rojo syncRules[{index}]"))?;
        project.sync_rules.push(rule);
    }
    project.root = convert_rojo_node_fields(tree_value, None, None)?;
    for (name, node) in tree_value {
        if name.starts_with('$') {
            continue;
        }
        let target = std::slice::from_ref(name);
        if let Some(converted) = convert_rojo_node(path, target, node, &mut project)? {
            project.tree.insert(name.clone(), converted);
        }
    }
    project.glob_ignore_paths =
        json_string_array(object.get("globIgnorePaths")).unwrap_or_default();
    if object.get("emitLegacyScripts") == Some(&Value::Bool(false)) {
        project.export_naming = ExportNaming::without_legacy_scripts();
    }
    let places = |name: &str| -> Result<Option<Vec<i64>>> {
        let ids = object.get(name).filter(|ids| !ids.is_null()).cloned();
        ids.map(serde_json::from_value)
            .transpose()
            .with_context(|| format!("{name} is a list of place IDs"))
    };
    project.serve_place_ids = places("servePlaceIds")?;
    project.blocked_place_ids = places("blockedPlaceIds")?.unwrap_or_default();
    if let Some(rules) = object.get("syncbackRules") {
        project.filters = syncback_filters(rules);
    }
    Ok(project)
}

/// What a pull leaves alone as `rojo syncback` does.
fn syncback_filters(rules: &Value) -> Vec<FilterRule> {
    let ignored = FilterRule {
        direction: FilterDirection::StudioToFiles,
        ..FilterRule::default()
    };
    let trees = json_string_array(rules.get("ignoreTrees")).unwrap_or_default();
    let trees = trees.iter().flat_map(|tree| {
        let tree = globset::escape(tree.trim_matches('/'));
        [format!("{tree}/**"), tree]
    });
    let trees = trees.map(|glob| FilterRule {
        glob: Some(glob),
        ..ignored.clone()
    });
    let properties = rules.get("ignoreProperties").and_then(Value::as_object);
    let properties = properties.into_iter().flatten().flat_map(|(class, names)| {
        let names = json_string_array(Some(names)).unwrap_or_default();
        names.into_iter().map(|property| FilterRule {
            is_a: Some(class.clone()),
            property: Some(property),
            ..ignored.clone()
        })
    });
    trees.chain(properties).collect()
}

fn normalize_rojo_node_value(
    class_name: Option<&str>,
    name: &str,
    value: &Value,
    target: Option<&str>,
    attribute: bool,
) -> Result<Value> {
    let normalized = crate::rbx::encode::normalize_project_typed_value(
        if attribute { None } else { class_name },
        if attribute { None } else { Some(name) },
        value,
    );
    // Of an instance that a file makes, the class tells what the value is.
    if class_name.is_none() && !attribute {
        return Ok(normalized.unwrap_or_else(|_| value.clone()));
    }
    if let Some(target) = target {
        normalized.with_context(|| {
            format!(
                "Invalid {} '{name}' in Rojo node '{target}'",
                if attribute { "attribute" } else { "property" }
            )
        })
    } else {
        normalized
    }
}

/// `implied_class` is the class a node without `$className` has by its place
/// in the tree; its `$properties` are typed by it.
fn convert_rojo_node_fields(
    node: &Map<String, Value>,
    target: Option<&str>,
    implied_class: Option<&str>,
) -> Result<ProjectNode> {
    let mut converted = ProjectNode {
        id: node.get("$id").and_then(Value::as_str).map(str::to_string),
        class_name: node
            .get("$className")
            .and_then(Value::as_str)
            .map(str::to_string),
        tags: json_string_array(node.get("$tags")),
        ignore_unknown_instances: node.get("$ignoreUnknownInstances").and_then(Value::as_bool),
        ..ProjectNode::default()
    };
    let class_name = converted.class_name.as_deref().or(implied_class);
    if let Some(properties) = node.get("$properties").and_then(Value::as_object) {
        for (name, value) in properties {
            if name == "Attributes"
                && let Some(attributes) = value.as_object()
            {
                for (attribute, value) in attributes {
                    converted.attributes.insert(
                        attribute.clone(),
                        normalize_rojo_node_value(None, attribute, value, target, true)?,
                    );
                }
            } else if name == "Tags" && value.is_array() {
                let tags = json_string_array(Some(value));
                converted.tags = converted.tags.or(tags);
            } else {
                converted.properties.insert(
                    name.clone(),
                    normalize_rojo_node_value(class_name, name, value, target, false)?,
                );
            }
        }
    }
    if let Some(attributes) = node.get("$attributes").and_then(Value::as_object) {
        for (name, value) in attributes {
            converted.attributes.insert(
                name.clone(),
                normalize_rojo_node_value(None, name, value, target, true)?,
            );
        }
    }
    Ok(converted)
}

/// The tree node of a Rojo node, or none for one that is only a file mapped as
/// a mount or an adapter.
fn convert_rojo_node(
    project_file: &Path,
    segments: &[String],
    value: &Value,
    project: &mut ReniumProject,
) -> Result<Option<ProjectNode>> {
    let target = segments.join(".");
    let target = target.as_str();
    let node = value
        .as_object()
        .with_context(|| format!("Rojo tree node '{target}' must be an object"))?;
    // A top-level node is the service of its name, as the projection reads it.
    let container_class = engine_container_class(target);
    let implied_class = container_class.or((segments.len() == 1).then_some(target));
    let mut converted = convert_rojo_node_fields(node, Some(target), implied_class)?;
    if converted.class_name.is_none()
        && let Some(class_name) = container_class
    {
        converted.class_name = Some(class_name.to_string());
    }
    let mut mapped_apart = false;
    if let Some((path, optional)) = rojo_path(node) {
        let root = project_file.parent().unwrap_or_else(|| Path::new("."));
        let mut source = PathBuf::from(path);
        // The folder of the project itself is what its other project file says.
        if absolute_path(&root.join(&source)) == absolute_path(root)
            && let Some(default) = default_project_in(root)
            && default.file_name() != project_file.file_name()
        {
            source = PathBuf::from(default.file_name().unwrap_or_default());
        }
        let file = root.join(&source);
        // One that is missing takes nothing from an instance whose class is
        // told without it.
        let is_service = || segments.len() == 1 && crate::rbx::model::is_service_class(target);
        let is_told = converted.class_name.is_some() || is_service();
        let missing = !file.exists() && (optional || is_told);
        // A mount is there for a folder that comes later, and has nothing below
        // it but that.
        let optional = optional && node.keys().all(|name| name.starts_with('$'));
        let by_name = format_of_file(&file);
        let by_rule = format_by_rule(project, &source)?.filter(|format| Some(*format) != by_name);
        let format = by_rule.or(by_name).filter(|_| !file.is_dir());
        mapped_apart = optional || format.is_some() || path_extension_is(&file, &["renium"]);
        let adapter = format.filter(|format| {
            !matches!(
                format,
                AdapterFormat::NestedProject | AdapterFormat::Rbxm | AdapterFormat::Rbxmx
            )
        });
        match adapter {
            _ if missing && !optional => {}
            Some(_) if missing => {}
            Some(format) => project.adapters.push(AdapterSpec {
                source,
                target: rojo_target(segments),
                output: None,
                format: by_rule.map(|format| format.as_str().to_string()),
                direction: AdapterDirection::ToProject,
                generated: format.generates_module(),
            }),
            None if mapped_apart => project.mounts.push(ProjectMount {
                source,
                target: rojo_target(segments),
                ownership: MountOwnership::Exclusive,
                optional,
            }),
            // Rojo makes nothing of a file it does not know, and has the class
            // then.
            None if is_told && file.is_file() && !is_source_file(&file) => {}
            None if source
                != project
                    .source_root
                    .join(segments.iter().collect::<PathBuf>()) =>
            {
                converted.path = Some(source);
            }
            None => project.at_their_place.push(segments.to_vec()),
        }
        if missing && !is_told {
            return Ok(None);
        }
    }
    for (name, child) in node {
        if name.starts_with('$') {
            continue;
        }
        let mut child_segments = segments.to_vec();
        child_segments.push(name.clone());
        if let Some(child) = convert_rojo_node(project_file, &child_segments, child, project)? {
            converted
                .children
                .insert(name.clone(), serde_json::to_value(child)?);
        }
    }
    Ok((!mapped_apart || converted != ProjectNode::default()).then_some(converted))
}

/// What a rule of the project makes of the file `source`.
fn format_by_rule(project: &ReniumProject, source: &Path) -> Result<Option<AdapterFormat>> {
    let name = Path::new(source.file_name().unwrap_or_default());
    for rule in project.sync_rules.iter().rev() {
        if projection::sync_rule_matches(rule, name, source)? {
            let middleware = projection::normalize_sync_middleware(&rule.middleware);
            return Ok(AdapterFormat::parse(&middleware));
        }
    }
    Ok(None)
}

fn rojo_default_sync_rules() -> Vec<SyncRule> {
    [
        ("**/*.txt", "txt", ".txt"),
        ("**/*.csv", "csv", ".csv"),
        ("**/*.json", "json", ".json"),
        ("**/*.jsonc", "jsonc", ".jsonc"),
        ("**/*.toml", "toml", ".toml"),
        ("**/*.yaml", "yaml", ".yaml"),
        ("**/*.yml", "yaml", ".yml"),
        ("**/*.rbxm", "rbxm", ".rbxm"),
        ("**/*.rbxmx", "rbxmx", ".rbxmx"),
        ("**/*.model.json", "model-json", ".model.json"),
        ("**/*.model.jsonc", "model-json", ".model.jsonc"),
        (
            "**/*.model.renium.jsonc",
            "model-json",
            ".model.renium.jsonc",
        ),
        ("**/*.project.json", "nested-project", ".project.json"),
        ("**/*.project.jsonc", "nested-project", ".project.jsonc"),
    ]
    .into_iter()
    .map(|(pattern, middleware, suffix)| SyncRule {
        pattern: pattern.to_string(),
        exclude: None,
        middleware: middleware.to_string(),
        suffix: Some(suffix.to_string()),
    })
    .collect()
}

type ConfigLayer = (ConfigScope, PathBuf);

/// The settings files that apply at `root`, a later one over the earlier
/// ones, and the project whose own settings come last. Where nothing says
/// which place is meant, the settings of a place are left out.
fn merged_layers(root: &Path) -> Result<(Vec<ConfigLayer>, Option<LoadedProject>)> {
    let mut layers = Vec::with_capacity(4);
    for scope in [
        ConfigScope::User,
        ConfigScope::Workspace,
        ConfigScope::Experience,
    ] {
        layers.push((scope, config_scope_path(scope, root)?));
    }
    let Ok(project) = try_resolve_project_path(None, Some(root)) else {
        return Ok((layers, None));
    };
    let place = place_config_path(root, project.as_deref());
    if !is_user_file(&layers[0].1, &place) {
        layers.push((ConfigScope::Place, place));
    }
    let project = project
        .filter(|path| !is_rojo_project(path))
        .map(|path| load_project(Some(&path), None))
        .transpose()?;
    Ok((layers, project))
}

fn config_with_origins(root: &Path) -> Result<Value> {
    let mut values = json!({ "schemaVersion": 1 });
    let mut origins = Map::new();
    let (layers, project) = merged_layers(root)?;
    for (_, path) in layers {
        if !path.is_file() {
            continue;
        }
        let value = read_json_object_or_empty(&path)?;
        merge_json_with_origins(&mut values, value, "", &path, &mut origins);
    }
    if let Some(project) = project.filter(|loaded| loaded.project.settings.is_object()) {
        merge_json_with_origins(
            &mut values,
            project.project.settings,
            "",
            &project.path,
            &mut origins,
        );
    }
    Ok(json!({ "values": values, "origins": origins }))
}

fn merge_json_with_origins(
    base: &mut Value,
    overlay: Value,
    prefix: &str,
    path: &Path,
    origins: &mut Map<String, Value>,
) {
    match (base, overlay) {
        (Value::Object(base), Value::Object(overlay)) => {
            for (key, value) in overlay {
                let dotted = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                if value.is_null() {
                    base.remove(&key);
                    remove_origin_subtree(origins, &dotted);
                } else {
                    merge_json_with_origins(
                        base.entry(key).or_insert(Value::Null),
                        value,
                        &dotted,
                        path,
                        origins,
                    );
                }
            }
        }
        (base, overlay) => {
            remove_origin_subtree(origins, prefix);
            *base = overlay;
            record_origin_leaves(base, prefix, path, origins);
        }
    }
}

fn record_origin_leaves(
    value: &Value,
    prefix: &str,
    path: &Path,
    origins: &mut Map<String, Value>,
) {
    if let Some(object) = value.as_object() {
        for (key, value) in object {
            let dotted = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            record_origin_leaves(value, &dotted, path, origins);
        }
    } else if !prefix.is_empty() {
        origins.insert(
            prefix.to_string(),
            Value::String(path.display().to_string()),
        );
    }
}

fn remove_origin_subtree(origins: &mut Map<String, Value>, prefix: &str) {
    if prefix.is_empty() {
        origins.clear();
        return;
    }
    let child_prefix = format!("{prefix}.");
    origins.retain(|key, _| key != prefix && !key.starts_with(&child_prefix));
}

fn load_config_scope(scope: ConfigScope, root: &Path) -> Result<Value> {
    if scope == ConfigScope::Merged {
        if crate::app::context::place_selector().is_some() {
            try_resolve_project_path(None, Some(root))?;
        }
        return load_merged_config(root);
    }
    let path = config_scope_path(scope, root)?;
    read_json_object_or_empty(&path)
}

fn writable_config_scope_path(scope: ConfigScope, root: &Path) -> Result<PathBuf> {
    if scope == ConfigScope::User {
        return writable_user_config_path();
    }
    if scope == ConfigScope::Place && matches!(try_resolve_project_path(None, Some(root)), Ok(None))
    {
        return Err(no_project(Some(root)));
    }
    config_scope_path(scope, root)
}

fn config_scope_path(scope: ConfigScope, root: &Path) -> Result<PathBuf> {
    match scope {
        ConfigScope::User => user_config_path(),
        ConfigScope::Workspace => Ok(config_scope_root(root, ".git")
            .join(".renium")
            .join("workspace.config.json")),
        ConfigScope::Experience => {
            Ok(config_scope_root(root, "renium.experience.json").join("renium.config.json"))
        }
        ConfigScope::Place => {
            let project = try_resolve_project_path(None, Some(root)).map_err(|error| {
                if error.is::<AmbiguousExperiencePlace>() {
                    anyhow::anyhow!("{error}, or use `--scope experience` for all of them")
                } else {
                    error
                }
            })?;
            Ok(place_config_path(root, project.as_deref()))
        }
        ConfigScope::Merged => bail!("Merged configuration has no writable path"),
    }
}

/// Whether a folder's own settings are the `user`'s: in the profile folder on
/// Windows both have the same path.
fn is_user_file(user: &Path, place: &Path) -> bool {
    let folder = user.parent().filter(|folder| folder.ends_with(".renium"));
    let profile = folder.and_then(Path::parent);
    profile.is_some_and(|profile| place_config_path(profile, None) == place)
}

fn place_config_path(root: &Path, project: Option<&Path>) -> PathBuf {
    let root = project
        .and_then(Path::parent)
        .map_or_else(|| absolute_path(root), Path::to_path_buf);
    canonical_path(&root)
        .unwrap_or(root)
        .join(".renium")
        .join("config.json")
}

/// A packaged Windows app can give its processes a private copy of AppData,
/// and a setting saved there from inside one never reaches a Renium process
/// outside it. The profile folder is not redirected.
fn windows_user_config_path() -> Result<PathBuf> {
    let home = env::var_os("USERPROFILE").context("USERPROFILE is not set")?;
    Ok(PathBuf::from(home).join(".renium").join("config.json"))
}

/// Where an earlier version kept the user's settings on Windows.
fn earlier_user_config_path() -> Option<PathBuf> {
    let base = env::var_os("APPDATA").filter(|_| cfg!(windows))?;
    Some(PathBuf::from(base).join("Renium").join("config.json"))
}

/// The file to read: `earlier` until a save has moved it to `path`.
fn current_user_config(path: PathBuf, earlier: Option<PathBuf>) -> PathBuf {
    match earlier {
        Some(earlier) if !path.exists() && earlier.is_file() => earlier,
        _ => path,
    }
}

/// Moves the settings file an earlier version kept at `earlier` to `path`.
fn carry_user_config(path: &Path, earlier: &Path) -> Result<()> {
    if path.exists() || !earlier.is_file() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create {}", parent.display()))?;
    }
    if fs::rename(earlier, path).is_err() && earlier.is_file() {
        fs::copy(earlier, path).with_context(|| {
            format!("Failed to move {} to {}", earlier.display(), path.display())
        })?;
        let _ = fs::remove_file(earlier);
    }
    Ok(())
}

/// The user settings file a save goes to. Only a save moves an earlier
/// version's file, so reading the settings changes nothing on disk.
fn writable_user_config_path() -> Result<PathBuf> {
    if !cfg!(windows) {
        return user_config_path();
    }
    let path = windows_user_config_path()?;
    if let Some(earlier) = earlier_user_config_path() {
        carry_user_config(&path, &earlier)?;
    }
    Ok(path)
}

pub(crate) fn user_config_path() -> Result<PathBuf> {
    if cfg!(windows) {
        return Ok(current_user_config(
            windows_user_config_path()?,
            earlier_user_config_path(),
        ));
    }
    if cfg!(target_os = "macos") {
        let home = env::var_os("HOME").context("HOME is not set")?;
        return Ok(PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("Renium")
            .join("config.json"));
    }
    if let Some(base) = env::var_os("XDG_CONFIG_HOME") {
        return Ok(PathBuf::from(base).join("renium").join("config.json"));
    }
    let home = env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home)
        .join(".config")
        .join("renium")
        .join("config.json"))
}

fn config_scope_root(root: &Path, marker: &str) -> PathBuf {
    let root = find_ancestor_with(root, marker).unwrap_or_else(|| absolute_path(root));
    canonical_path(&root).unwrap_or(root)
}

pub(crate) fn find_ancestor_with(root: &Path, marker: &str) -> Option<PathBuf> {
    let mut current = absolute_path(root);
    loop {
        if current.join(marker).exists() {
            return Some(current);
        }
        if !current.pop() {
            return None;
        }
    }
}

fn projection_path_key(path: &Path) -> String {
    path_key(&fs::canonicalize(path).unwrap_or_else(|_| absolute_path(path)))
}

fn path_key(path: &Path) -> String {
    let key = path.to_string_lossy().replace('\\', "/");
    if cfg!(windows) || cfg!(target_os = "macos") {
        key.to_ascii_lowercase()
    } else {
        key
    }
}

/// Whether the path with the `projection_path_key` `child` is `parent` or in
/// it.
fn key_contains(parent: &str, child: &str) -> bool {
    child
        .strip_prefix(parent)
        .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('/'))
}

fn ensure_writable_scope(scope: ConfigScope) -> Result<()> {
    if scope == ConfigScope::Merged {
        bail!("--scope merged is read-only; choose user, workspace, experience, or place");
    }
    Ok(())
}

fn read_json_object_or_empty(path: &Path) -> Result<Value> {
    if !path.exists() {
        return Ok(json!({}));
    }
    let text =
        fs::read_to_string(path).with_context(|| format!("Failed to read {}", path.display()))?;
    let value =
        parse_jsonc_value(&text).with_context(|| format!("Failed to read {}", path.display()))?;
    if !value.is_object() {
        bail!("{} must contain a JSON object", path.display());
    }
    Ok(value)
}

fn write_json(path: &Path, value: &Value) -> Result<()> {
    atomic_write_file(
        path,
        (serde_json::to_string_pretty(value)? + "\n").as_bytes(),
    )
}

fn write_config_scope(path: &Path, value: &Value) -> Result<()> {
    if value.as_object().is_some_and(Map::is_empty) {
        remove_config_scope(path)
    } else {
        write_json(path, value)
    }
}

fn remove_config_scope(path: &Path) -> Result<()> {
    if path.exists() {
        fs::remove_file(path).with_context(|| format!("Failed to remove {}", path.display()))?;
    }
    let Some(parent) = path.parent().filter(|parent| parent.ends_with(".renium")) else {
        return Ok(());
    };
    match fs::remove_dir(parent) {
        Ok(()) => Ok(()),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(error).with_context(|| format!("Failed to remove {}", parent.display())),
    }
}

fn merge_json(base: &mut Value, overlay: Value) {
    match (base, overlay) {
        (Value::Object(base), Value::Object(overlay)) => {
            for (key, value) in overlay {
                if value.is_null() {
                    base.remove(&key);
                } else {
                    merge_json(base.entry(key).or_insert(Value::Null), value);
                }
            }
        }
        (base, overlay) => *base = overlay,
    }
}

fn get_dotted<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    let mut current = value;
    for segment in dotted_segments(key).ok()? {
        current = current.get(segment)?;
    }
    Some(current)
}

fn set_dotted(value: &mut Value, key: &str, new_value: Value) -> Result<()> {
    let segments = dotted_segments(key)?;
    let (leaf, parents) = segments
        .split_last()
        .context("Configuration key is empty")?;
    let mut current = value;
    for segment in parents {
        let object = current
            .as_object_mut()
            .context("A parent configuration key is not an object")?;
        current = object
            .entry((*segment).to_string())
            .or_insert_with(|| json!({}));
    }
    current
        .as_object_mut()
        .context("A parent configuration key is not an object")?
        .insert((*leaf).to_string(), new_value);
    Ok(())
}

fn remove_dotted(value: &mut Value, key: &str) -> Result<bool> {
    let segments = dotted_segments(key)?;
    fn remove(value: &mut Value, segments: &[&str]) -> Result<bool> {
        let object = value
            .as_object_mut()
            .context("A parent configuration key is not an object")?;
        if segments.len() == 1 {
            return Ok(object.remove(segments[0]).is_some());
        }
        let segment = segments[0];
        let remove_parent = {
            let Some(next) = object.get_mut(segment) else {
                return Ok(false);
            };
            if !remove(next, &segments[1..])? {
                return Ok(false);
            }
            next.as_object().is_some_and(Map::is_empty)
        };
        if remove_parent {
            object.remove(segment);
        }
        Ok(true)
    }
    remove(value, &segments)
}

fn dotted_segments(key: &str) -> Result<Vec<&str>> {
    let segments = key.split('.').collect::<Vec<_>>();
    if segments.is_empty() || segments.iter().any(|segment| segment.trim().is_empty()) {
        bail!("Configuration keys use non-empty dot-separated segments");
    }
    Ok(segments)
}

fn open_in_editor(path: &Path) -> Result<()> {
    let editor = env::var_os("VISUAL").or_else(|| env::var_os("EDITOR"));
    if let Some(editor) = editor {
        let status = child_command(editor)
            .arg(path)
            .status()
            .context("Failed to open the configured editor")?;
        if !status.success() {
            bail!("The configured editor exited with {status}");
        }
        return Ok(());
    }
    println!("{}", path.display());
    Ok(())
}

/// `validate_relative_portable_path` for a folder or file that the tree maps.
/// Rojo also takes one beside the project, such as `../shared`, which several
/// places have in common.
pub(crate) fn validate_mapped_source(
    loaded: &LoadedProject,
    path: &Path,
    field: &str,
) -> Result<()> {
    let is_above = |part: &Component| *part == Component::ParentDir;
    let above = path.components().take_while(is_above).count();
    if above == 0 || !loaded.shares_with_rojo() {
        return validate_relative_portable_path(path, field);
    }
    if absolute_path(&loaded.root).starts_with(absolute_path(&loaded.root.join(path))) {
        bail!(
            "{field} maps {}, the folder that holds the project itself",
            path.display()
        );
    }
    let below = path.components().skip(above).collect::<PathBuf>();
    validate_relative_portable_path(&below, field)
}

pub fn validate_relative_portable_path(path: &Path, field: &str) -> Result<()> {
    if path.as_os_str().is_empty() {
        bail!("{field} cannot be empty");
    }
    if path.is_absolute() {
        bail!("{field} must be relative: {}", path.display());
    }
    for component in path.components() {
        if matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            bail!("{field} cannot leave the project: {}", path.display());
        }
    }
    for segment in path.iter().filter_map(OsStr::to_str) {
        if segment == "." {
            continue;
        }
        if segment.chars().any(|character| {
            character.is_control() || matches!(character, '<' | '>' | ':' | '"' | '|' | '?' | '*')
        }) {
            bail!("{field} contains a non-portable segment '{segment}'");
        }
        let trimmed = segment.trim_end_matches([' ', '.']);
        if trimmed != segment || is_windows_reserved_name(trimmed) {
            bail!("{field} contains a non-portable segment '{segment}'");
        }
    }
    Ok(())
}

fn validate_instance_target(target: &ProjectTarget, field: &str) -> Result<()> {
    let segments = target.segments();
    let ordinals = target.ordinals();
    if segments.is_empty() || segments.iter().any(|segment| segment.trim().is_empty()) {
        bail!("{field} must contain non-empty instance names");
    }
    if !ordinals.is_empty() && ordinals.len() != segments.len() {
        bail!("{field}.ordinals must contain one value per segment");
    }
    if ordinals.contains(&0) {
        bail!("{field}.ordinals values must be at least 1");
    }
    if ordinals.first().is_some_and(|ordinal| *ordinal != 1) {
        bail!("{field}.ordinals must use 1 for the Studio service root");
    }
    Ok(())
}

fn validate_filesystem_target(target: &ProjectTarget, field: &str) -> Result<()> {
    if target.ordinals().iter().any(|ordinal| *ordinal > 1) {
        bail!("{field} cannot select duplicate sibling ordinals for a filesystem-backed owner");
    }
    for segment in target.segments() {
        if segment == "."
            || segment == ".."
            || segment.ends_with(' ')
            || segment.ends_with('.')
            || segment.chars().any(|character| {
                character.is_control()
                    || matches!(
                        character,
                        '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*'
                    )
            })
            || is_windows_reserved_name(&segment)
        {
            bail!("{field} contains an instance name that cannot map to a portable file path");
        }
    }
    Ok(())
}

/// Whether a file gives instances without an adapter.
fn is_source_file(source: &Path) -> bool {
    path_extension_is(source, &["lua", "luau", "renium", "rbxm", "rbxmx"])
        || is_nested_project_path(source)
}

fn validate_direct_owner_source(source: &Path, field: &str) -> Result<()> {
    if super::storage::source_directory_exists(source) || is_source_file(source) {
        return Ok(());
    }
    let name = source
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or_default();
    if !source.exists() {
        let beside = |file| source.with_file_name(file).is_file();
        let way_on = match name {
            "Packages" | "ServerPackages" | "DevPackages" if beside("wally.toml") => {
                "`rbx wally` installs it"
            }
            "out" | "include" if beside("tsconfig.json") => "`npx rbxtsc` compiles it",
            _ if source.iter().any(|part| part == "node_modules") => "`npm install` makes it",
            _ => "create it or correct the path",
        };
        bail!("{field}: {} does not exist; {way_on}", path_word(source));
    }
    bail!("{field} is not a supported direct owner; use an adapter for this file type")
}

fn instance_target_overlaps(left: &ProjectTarget, right: &ProjectTarget) -> bool {
    let left_segments = left.segments();
    let right_segments = right.segments();
    let left_ordinals = left.ordinals();
    let right_ordinals = right.ordinals();
    let shared = left_segments.len().min(right_segments.len());
    if left_segments[..shared] != right_segments[..shared] {
        return false;
    }
    for index in 0..shared {
        let left_ordinal = left_ordinals.get(index).copied().unwrap_or(1);
        let right_ordinal = right_ordinals.get(index).copied().unwrap_or(1);
        if left_ordinal != right_ordinal {
            return false;
        }
    }
    true
}

/// The matcher is shared: a copy of one starts without what matching keeps.
fn compile_glob(pattern: &str) -> Result<Arc<GlobMatcher>> {
    let cache = GLOB_MATCHER_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let existing = cache.lock_recover().get(pattern).cloned();
    if let Some(matcher) = existing {
        return Ok(matcher);
    }
    let matcher = Arc::new(
        Glob::new(pattern)
            .with_context(|| format!("Invalid glob '{pattern}'"))?
            .compile_matcher(),
    );
    cache
        .lock_recover()
        .insert(pattern.to_string(), Arc::clone(&matcher));
    Ok(matcher)
}

fn print_json(value: &Value, pretty: bool) -> Result<()> {
    crate::app::output::print_json_output(value, pretty)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_metadata_or_data_file_is_read_once_its_save_has_ended() {
        let root = crate::tests::support::temp_dir("half-saved");
        let [metadata, data] = ["Jobs.meta.json", "Prices.json"].map(|name| root.join(name));
        let read_while_saved = || {
            for file in [&metadata, &data] {
                fs::write(file, "").unwrap();
            }
            let saved = [metadata.clone(), data.clone()];
            let save = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                for file in saved {
                    fs::write(file, r#"{"attributes":{"Rate":5}}"#).unwrap();
                }
            });
            let read = read_metadata_sidecar(&metadata);
            let data = adapter_format::render_adapter(&data, AdapterFormat::Json);
            save.join().unwrap();
            let data = String::from_utf8(data.ok()?).unwrap();
            Some((read.ok()?.attributes["Rate"].clone(), data))
        };
        // The save takes too long where the computer is busy.
        let (rate, data) = (0..50).find_map(|_| read_while_saved()).unwrap();
        assert_eq!(rate, 5);
        assert!(data.contains("Rate = 5"), "{data}");
        fs::write(&metadata, "{").unwrap();
        assert!(read_metadata_sidecar(&metadata).is_err());
    }

    #[test]
    fn a_project_is_loaded_once_while_a_read_lasts() {
        use crate::system::listing::{ListedOnce, list_again};
        let root = crate::tests::support::temp_dir("project-held");
        let file = root.join(PROJECT_FILE_NAME);
        let put = |source: &str| {
            let project = json!({ "schemaVersion": 1, "sourceRoot": source });
            fs::write(&file, project.to_string()).unwrap();
        };
        let source = |start: &Path| {
            let loaded = load_project(None, Some(start)).unwrap();
            path_slash(&loaded.project.source_root)
        };
        put("one");
        let held = ListedOnce::begin();
        assert_eq!(source(&root), "one");
        put("two");
        assert_eq!(source(&root), "one");
        crate::project::storage::forget(&root);
        assert_eq!(source(&root), "two");
        put("three");
        list_again();
        assert_eq!(source(&root), "three");
        put("four");
        drop(held);
        assert_eq!(source(&root), "four");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn what_a_user_chose_for_studio_is_kept_beside_their_other_settings() -> Result<()> {
        let name = "project::config::tests::what_a_user_chose_for_studio_is_kept_beside_their_other_settings";
        if !crate::tests::support::runs_for_a_new_user(name) {
            return Ok(());
        }
        let first = earlier_user_config_path().map_or_else(user_config_path, Ok)?;
        fs::create_dir_all(first.parent().unwrap())?;
        fs::write(&first, r#"{"studioProgram": "renium"}"#)?;
        assert_eq!(user_studio_program()?.as_deref(), Some("renium"));
        assert_eq!(user_studio_audio_mode()?, "off");
        set_user_studio_audio_mode(json!("auto"))?;
        set_user_studio_fps_mode(json!("unlock"))?;
        assert!(set_user_studio_audio_mode(json!("loud")).is_err());
        assert!(set_user_studio_fps_mode(json!("fast")).is_err());
        assert_eq!(user_studio_audio_mode()?, "auto");
        assert_eq!(user_studio_fps_mode()?, "unlock");
        assert_eq!(user_studio_program()?.as_deref(), Some("renium"));
        let now = user_config_path()?;
        assert!(now.is_file());
        assert_eq!(first.exists(), first == now);
        Ok(())
    }

    /// A Rojo project without a name has that of its folder.
    #[test]
    fn a_library_without_a_name_is_called_as_its_folder() -> Result<()> {
        let root = crate::tests::support::temp_dir("unnamed").join("Kit");
        fs::create_dir_all(root.join("src"))?;
        let file = root.join("default.project.json");
        fs::write(&file, r#"{"tree": {"$path": "src"}}"#)?;
        let target = convert_rojo_project(&file)?.build_target.unwrap();
        assert_eq!(target.segments(), ["ReplicatedStorage", "Kit"]);
        Ok(())
    }

    #[test]
    fn a_file_of_a_project_inside_is_written_where_that_one_keeps_it() -> Result<()> {
        let root = crate::tests::support::temp_dir("write-inside");
        fs::create_dir_all(root.join("lib/source"))?;
        fs::write(
            root.join("default.project.json"),
            r#"{"name": "Game", "tree": {"$className": "DataModel", "ReplicatedStorage": {"Lib": {"$path": "lib"}}}}"#,
        )?;
        fs::write(
            root.join("lib/default.project.json"),
            r#"{"name": "Lib", "tree": {"$path": "source"}}"#,
        )?;
        let loaded = load_project(Some(&root), None)?;
        let place = ["ReplicatedStorage", "Lib", "Deep", "A.luau"].map(str::to_string);
        let found = resolve_project_write_segments(&loaded, &place)?;
        assert_eq!(found.path, loaded.root.join("lib/source/Deep/A.luau"));
        assert_eq!(found.consumed_segments, 2);
        Ok(())
    }

    #[test]
    fn earlier_user_settings_are_read_in_place_and_moved_by_a_save() -> Result<()> {
        let root = crate::tests::support::temp_dir("carry-user-config");
        let earlier = root.join("earlier").join("config.json");
        let path = root.join("shared").join("config.json");
        let read = || current_user_config(path.clone(), Some(earlier.clone()));
        assert_eq!(read(), path);
        carry_user_config(&path, &earlier)?;
        assert!(!path.parent().unwrap().exists());

        fs::create_dir_all(earlier.parent().unwrap())?;
        fs::write(&earlier, r#"{"studioAudioMode":"auto"}"#)?;
        assert_eq!(read(), earlier);
        assert!(!path.exists());

        carry_user_config(&path, &earlier)?;
        assert_eq!(fs::read_to_string(&path)?, r#"{"studioAudioMode":"auto"}"#);
        assert!(!earlier.exists());
        assert_eq!(read(), path);

        remove_config_scope(&path)?;
        carry_user_config(&path, &earlier)?;
        assert!(!path.exists());

        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(&path, r#"{"studioAudioMode":"mute"}"#)?;
        fs::write(&earlier, r#"{"studioAudioMode":"auto"}"#)?;
        carry_user_config(&path, &earlier)?;
        assert_eq!(fs::read_to_string(&path)?, r#"{"studioAudioMode":"mute"}"#);
        assert_eq!(read(), path);
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn a_service_alone_in_its_folder_has_no_more_files() -> Result<()> {
        let mount = r#""mounts":[{"source":"lib","target":"ReplicatedStorage.Lib"}]"#;
        let nested =
            r#""mounts":[{"source":"src/ServerStorage/Kit","target":"ReplicatedStorage.Kit"}]"#;
        let tree = r#""tree":{"ReplicatedStorage":{"Lib":{"$path":"lib"}}}"#;
        let swapped = r#""tree":{"ReplicatedStorage":{"$path":"src/ServerStorage"}}"#;
        let given = r#""tree":{"Lighting":{"$properties":{"ClockTime":3}}}"#;
        let rule = r#""mounts":[{"source":"lib","target":"ReplicatedStorage.Lib"}],"syncRules":[{"pattern":"**/*.txt","suffix":".txt","use":"txt"}]"#;
        let filter = r#""mounts":[{"source":"lib","target":"ReplicatedStorage.Lib"}],"filters":[{"action":"ignore","class":"Part"}]"#;
        let rows = [
            (r#""tree":{}"#, "", ""),
            (mount, "", "ReplicatedStorage"),
            (nested, "", "ReplicatedStorage ServerStorage"),
            (tree, "", "ReplicatedStorage"),
            (swapped, "", "ReplicatedStorage ServerStorage"),
            (given, "", "Lighting"),
            (
                mount,
                "ServerStorage/A.meta.json",
                "ReplicatedStorage ServerStorage",
            ),
            (r#""tree":{}"#, "ServerStorage.meta.json", "ServerStorage"),
            (mount, "ServerStorage/Note.txt", "ReplicatedStorage"),
            (
                rule,
                "ServerStorage/Note.txt",
                "ReplicatedStorage ServerStorage",
            ),
            (rule, "Lighting.txt", "Lighting ReplicatedStorage"),
            (filter, "", "Lighting ReplicatedStorage ServerStorage"),
        ];
        let services = ["Lighting", "ReplicatedStorage", "ServerStorage"].map(String::from);
        for (project, file, more) in rows {
            let root = crate::tests::support::temp_dir("more-files");
            for folder in ["lib", "src/ServerStorage/Kit"] {
                fs::create_dir_all(root.join(folder))?;
            }
            fs::write(
                root.join(PROJECT_FILE_NAME),
                format!(r#"{{"schemaVersion":1,"sourceRoot":"src",{project}}}"#),
            )?;
            if !file.is_empty() {
                fs::write(root.join("src").join(file), "{}")?;
            }
            let loaded = load_project(None, Some(&root))?;
            let own = OwnFiles::of(&loaded)?;
            let found = services.iter().filter(|service| !own.hold(service));
            let found = found.map(String::as_str).collect::<Vec<_>>();
            assert_eq!(found.join(" "), more, "{project} {file}");
            let _ = fs::remove_dir_all(&root);
        }
        Ok(())
    }

    #[test]
    fn many_staged_paths_are_led_to_the_files_each_is_led_to_alone() -> Result<()> {
        let root = crate::tests::support::temp_dir("staged-sources");
        let shared = json!({ "Shared": { "$path": "shared" }, "One": { "$path": "One.luau" } });
        let place = json!({ "name": "Place", "tree": {
            "$className": "DataModel",
            "ReplicatedStorage": shared,
            "ServerStorage": { "Lib": { "$path": "lib" } },
        }});
        let library = json!({ "name": "Named", "tree": { "$path": "src" } });
        for (file, text) in [
            ("default.project.json", place.to_string()),
            ("lib/default.project.json", library.to_string()),
            ("shared/Kit/default.project.json", library.to_string()),
            ("lib/src/Main.luau", String::new()),
            ("shared/Kit/src/Main.luau", String::new()),
            ("shared/Main/init.luau", String::new()),
            ("One.luau", String::new()),
        ] {
            let file = root.join(file);
            fs::create_dir_all(file.parent().unwrap())?;
            fs::write(file, text)?;
        }
        let loaded = load_project(None, Some(&root))?;
        let mut sources = StagedSources::of(&loaded)?;
        for (staged, file) in [
            ("ReplicatedStorage/One.luau", "One.luau"),
            (
                "ReplicatedStorage/Shared/Main/init.luau",
                "shared/Main/init.luau",
            ),
            ("ReplicatedStorage/Shared/New.luau", "shared/New.luau"),
            (
                "ReplicatedStorage/Shared/Named/Main.luau",
                "shared/Kit/src/Main.luau",
            ),
            (
                "ReplicatedStorage/Shared/Named/In/New.luau",
                "shared/Kit/src/In/New.luau",
            ),
            (
                "ReplicatedStorage/Beside.luau",
                "src/ReplicatedStorage/Beside.luau",
            ),
            ("ServerStorage/Lib/Main.luau", "lib/src/Main.luau"),
            ("ServerStorage/Lib/New.luau", "lib/src/New.luau"),
        ] {
            let staged = Path::new(staged);
            let found = sources.source_of(staged)?;
            assert_eq!(found, staged_path_to_project_source(&loaded, staged)?);
            let found = found.strip_prefix(&loaded.root)?;
            assert_eq!(path_slash(found), file, "{}", staged.display());
        }
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn nothing_is_looked_up_elsewhere_for_a_folder_of_the_project() -> Result<()> {
        let root = crate::tests::support::temp_dir("looked-up");
        let shared = root.join("shared");
        fs::create_dir(&shared)?;
        let script = shared.join("A.luau");
        fs::write(&script, "return 1")?;
        let tree = r#"{"name":"x","tree":{"$className":"DataModel","ReplicatedStorage":{"Shared":{"$path":"shared"}}}}"#;
        fs::write(root.join("default.project.json"), tree)?;
        let loaded = load_project(None, Some(&root))?;
        let looked_up = || LOOKED_UP.with(|counts| counts.each_ref().map(|count| count.take()));
        looked_up();
        scripts_of_folder::<()>(&loaded, &shared, Vec::new())?;
        assert_eq!(looked_up(), [0, 0], "a folder without scripts");
        let scripts = scripts_of_folder(&loaded, &shared, vec![(script.clone(), ())])?;
        assert_eq!((scripts.len(), looked_up()), (1, [1, 0]), "a folder");
        drop(stage_project_cached(&loaded, &[])?);
        fs::write(&script, "return 2, 3")?;
        looked_up();
        let stage = stage_project_cached(&loaded, std::slice::from_ref(&script))?;
        assert_eq!(looked_up()[1], 0, "a changed script");
        let staged = stage.root().join("ReplicatedStorage/Shared/A.luau");
        assert_eq!(fs::read_to_string(staged)?, "return 2, 3");
        Ok(())
    }

    /// The files of a folder that Rojo maps inside another one stand in both
    /// places, and a class that the tree gives goes over the usual one there.
    #[test]
    fn a_rojo_project_has_a_folder_inside_another_one_twice() -> Result<()> {
        let root = crate::tests::support::temp_dir("rojo-inside");
        let script = root.join("code/inner/A.luau");
        fs::create_dir_all(script.parent().unwrap())?;
        fs::write(&script, "return 1")?;
        let player = json!({ "StarterPlayerScripts": { "$className": "Folder" } });
        let tree = json!({
            "$className": "DataModel",
            "ReplicatedStorage": { "Code": { "$path": "code" } },
            "ServerStorage": { "Inner": { "$path": "code/inner" } },
            "StarterPlayer": player,
        });
        let project = json!({ "name": "x", "tree": tree });
        fs::write(root.join("default.project.json"), project.to_string())?;
        let loaded = load_project(None, Some(&root))?;
        for folder in ["code", "code/inner"] {
            let held = scripts_of_folder(&loaded, &root.join(folder), vec![(script.clone(), ())])?;
            assert_eq!(held, [(script.clone(), ())], "{folder}");
        }
        let given = serde_json::to_value(&loaded.project.tree)?;
        assert_eq!(given["StarterPlayer"], player);
        Ok(())
    }

    /// An instance goes by its file, whatever its properties say; an attribute
    /// may have any name.
    #[test]
    fn a_name_is_no_property_but_may_be_an_attribute() -> Result<()> {
        let values = Map::from_iter([("Name".to_string(), json!("Other"))]);
        assert!(projection::normalize_property_map(Some("Folder"), &values)?.is_empty());
        assert_eq!(projection::normalize_property_map(None, &values)?, values);
        Ok(())
    }

    #[test]
    fn what_a_library_makes_of_a_model_file_is_told_by_that_file() -> Result<()> {
        let root = crate::tests::support::temp_dir("library-model");
        fs::create_dir(root.join("npm"))?;
        let tree = json!({ "$className": "DataModel", "ReplicatedStorage": { "Lib": { "$path": "npm" } } });
        let item = r#"<roblox version="4"><Item class="Folder" referent="A"><Properties><string name="Name">X</string></Properties></Item></roblox>"#;
        for (file, text) in [
            (
                "default.project.json",
                json!({ "name": "game", "tree": tree }).to_string(),
            ),
            (
                "npm/default.project.json",
                r#"{"name": "lib", "tree": {"$path": "lib.rbxmx"}}"#.into(),
            ),
            ("npm/lib.rbxmx", item.into()),
        ] {
            fs::write(root.join(file), text)?;
        }
        let stage = stage_project(&load_project(None, Some(&root))?)?;
        let source = stage.source_of("ReplicatedStorage.Lib");
        assert_eq!(source, Some(&*root.join("npm/lib.rbxmx")));
        Ok(())
    }

    /// A script in a mapped folder keeps a folder of its own, for a library
    /// may map that one.
    #[test]
    fn only_scripts_of_mapped_folders_keep_their_folders() -> Result<()> {
        let root = crate::tests::support::temp_dir("kept-folders");
        for folder in ["lib/Tool", "src/ServerStorage/Tool"] {
            fs::create_dir_all(root.join(folder))?;
        }
        let project = r#"{"schemaVersion":1,"sourceRoot":"src","mounts":[{"source":"lib","target":"ReplicatedStorage.Lib"}]}"#;
        fs::write(root.join(PROJECT_FILE_NAME), project)?;
        load_project(None, Some(&root))?;
        let keeps = |folder: &str| cached_script_naming(&root.join(folder)).keeps_folders;
        assert!(keeps("lib/Tool") && !keeps("src/ServerStorage/Tool"));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_change_behind_a_linked_folder_is_staged() -> Result<()> {
        let root = crate::tests::support::temp_dir("linked-folder");
        for folder in ["shared", "real"] {
            fs::create_dir(root.join(folder))?;
        }
        let (script, staged) = (
            root.join("real/A.luau"),
            "ReplicatedStorage/Shared/linked/A.luau",
        );
        std::os::unix::fs::symlink("../real", root.join("shared/linked"))?;
        let project =
            r#"{"schemaVersion":1,"tree":{"ReplicatedStorage":{"Shared":{"$path":"shared"}}}}"#;
        fs::write(root.join(PROJECT_FILE_NAME), project)?;
        for text in ["return 1", "return 2, 3"] {
            fs::write(&script, text)?;
            let stage = stage_project_cached(&load_project(None, Some(&root))?, &[])?;
            assert_eq!(fs::read_to_string(stage.root().join(staged))?, text);
        }
        Ok(())
    }

    /// With what it names in another service, which its files name by path.
    #[test]
    fn a_service_composed_alone_is_as_in_the_whole_project() -> Result<()> {
        use crate::tests::support::{settings_document, settings_instance, temp_dir};
        let root = temp_dir("composed-alone");
        let link = |name: &str, path: [&str; 2]| {
            let target = json!({ "_type": "Ref", "pathSegments": path, "pathOrdinals": [1, 1] });
            json!({ "Name": name, "ClassName": "ObjectValue", "Properties": { "Value": target } })
        };
        let links = [
            link("Own", ["Lighting", "Sun"]),
            link("Composed", ["StarterGui", "Ui"]),
        ];
        let project = json!({
            "schemaVersion": 1,
            "mounts": [
                { "source": "lib", "target": "ReplicatedStorage.Lib" },
                { "source": "ui", "target": "StarterGui.Ui" },
            ],
            "syncRules": [
                { "pattern": "**/*.model.json", "suffix": ".model.json", "use": "model-json" },
            ],
        });
        let files = [
            (PROJECT_FILE_NAME, project.to_string()),
            ("ui/Panel.client.luau", "return 1".into()),
            ("src/ServerStorage/Kit.luau", "return 2".into()),
            (
                "lib/Links.model.json",
                json!({ "ClassName": "Folder", "Children": links }).to_string(),
            ),
        ];
        for (file, text) in files {
            let file = root.join(file);
            fs::create_dir_all(file.parent().unwrap())?;
            fs::write(file, text)?;
        }
        fs::create_dir_all(root.join("instances"))?;
        settings_document(vec![
            settings_instance("l", "Lighting", "Lighting", None),
            settings_instance("sun", "Sun", "Folder", Some(0)),
        ])
        .write_file(&root.join("instances/Lighting.renium"))?;

        let loaded = load_project(None, Some(&root))?;
        let whole = stage_project(&loaded)?;
        let store = |stage: &ProjectionStage, service: &str| {
            let store = service_settings_path(&stage.root().join(service));
            let there = store.is_file().then(|| SettingsBytecode::read_file(&store));
            anyhow::Ok(there.transpose()?.map(|document| document.instances))
        };
        for service in [
            "Lighting",
            "ReplicatedStorage",
            "ServerStorage",
            "StarterGui",
        ] {
            let alone = stage_one_service(&loaded, service)?;
            assert_eq!(
                store(&alone, service)?,
                store(&whole, service)?,
                "{service}"
            );
            assert!(!alone.root().join("ServerStorage").is_dir() || alone.copy.is_none());
        }
        let links = store(
            &stage_one_service(&loaded, "ReplicatedStorage")?,
            "ReplicatedStorage",
        )?;
        let named = links.context("no store")?.into_iter();
        let named = named.filter(|link| link.class_name == "ObjectValue");
        let named = named.map(|link| link.properties["Value"]["settingsId"].is_string());
        assert_eq!(named.collect::<Vec<_>>(), [true, true]);
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn an_owner_of_what_the_source_root_holds_is_refused() -> Result<()> {
        let root = crate::tests::support::temp_dir("owner-overlap");
        for file in [
            "src/ReplicatedStorage/Shared/Kit/init.luau",
            "src/ReplicatedStorage/Other/Kit.luau",
            "lib/A.luau",
        ] {
            let file = root.join(file);
            fs::create_dir_all(file.parent().unwrap())?;
            fs::write(file, "")?;
        }
        let refusal = |target: &str| -> Result<Option<String>> {
            let mounts = json!([{ "source": "lib", "target": target }]);
            let project = json!({ "schemaVersion": 1, "sourceRoot": "src", "mounts": mounts });
            fs::write(root.join(PROJECT_FILE_NAME), project.to_string())?;
            let checked = validate_project(&load_project(None, Some(&root))?);
            Ok(checked.err().map(|error| error.to_string()))
        };
        for (target, is_taken) in [
            ("ReplicatedStorage.Shared", true),
            ("ReplicatedStorage.Shared.Kit", true),
            ("ReplicatedStorage.Other.Kit", true),
            ("ReplicatedStorage.Kit", false),
            ("ReplicatedStorage.Shared.Kits", false),
            ("ReplicatedStorage.Other.Kit.Deep", false),
        ] {
            let refusal = refusal(target)?;
            let told = refusal.as_deref().unwrap_or_default();
            assert_eq!(
                told.contains("overlaps content"),
                is_taken,
                "{target}: {told}"
            );
            assert_eq!(refusal.is_some(), is_taken, "{target}: {told}");
        }
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    /// A service nobody wrote into since it was staged is left alone, and with
    /// it what its files hold by now; a write of as many bytes right after the
    /// staging goes back into them.
    #[test]
    fn what_a_data_file_makes_stays_in_the_store_that_has_it() -> Result<()> {
        use crate::tests::support::{settings_document, settings_instance, temp_dir};
        let root = temp_dir("stored-adapters");
        fs::create_dir_all(root.join("instances"))?;
        fs::create_dir_all(root.join("src"))?;
        fs::write(
            root.join(PROJECT_FILE_NAME),
            r#"{"schemaVersion":1,"sourceRoot":"src","adapters":[
                {"source":"one.txt","target":"ReplicatedStorage.One","format":"txt"},
                {"source":"two.txt","target":"ReplicatedStorage.Two","format":"txt","direction":"two-way"}]}"#,
        )?;
        for file in ["one.txt", "two.txt"] {
            fs::write(root.join(file), "file")?;
        }
        let store = root.join("instances/ReplicatedStorage.renium");
        settings_document(vec![settings_instance(
            "rs",
            "ReplicatedStorage",
            "ReplicatedStorage",
            None,
        )])
        .write_file(&store)?;
        let loaded = load_project(None, Some(&root))?;
        let values = |store: &Path| -> Result<Vec<(String, Value)>> {
            let held = SettingsBytecode::read_file(store)?.instances.into_iter();
            let mut values = held
                .filter_map(|mut it| Some((it.name, it.properties.remove("Value")?)))
                .collect::<Vec<_>>();
            values.sort_by(|left, right| left.0.cmp(&right.0));
            Ok(values)
        };
        // Has Studio hold both with another text, and brings that back.
        let changed_in_studio = || -> Result<()> {
            let stage = stage_project(&loaded)?.dated();
            let staged = service_settings_path(&stage.root().join("ReplicatedStorage"));
            let mut document = SettingsBytecode::read_file(&staged)?;
            for instance in &mut document.instances[1..] {
                (instance.properties).insert("Value".to_string(), json!("Studio"));
            }
            assert_eq!(document.instances.len(), 3);
            document.write_file(&staged)?;
            syncback_project_projection(&loaded, &stage, None, &mut Default::default())?;
            syncback_project_adapters_from_root(&loaded, stage.root(), false)?;
            Ok(())
        };

        changed_in_studio()?;
        assert!(values(&store)?.is_empty());

        fs::write(root.join("two.txt"), "file")?;
        fs::remove_file(root.join(".renium/adapter-baseline.json"))?;
        build_adapters(&loaded, false)?;
        let both = |text: &str| ["One", "Two"].map(|name| (name.to_string(), json!(text)));
        assert_eq!(values(&store)?, both("file"));
        changed_in_studio()?;
        assert_eq!(values(&store)?, both("Studio"));
        assert_eq!(fs::read_to_string(root.join("one.txt"))?, "file");
        assert_eq!(fs::read_to_string(root.join("two.txt"))?, "Studio");
        Ok(())
    }

    /// A push stages a project that maps whole services only while files other
    /// than scripts are in them.
    #[test]
    fn a_kept_copy_goes_with_the_last_data_file() -> Result<()> {
        let root = crate::tests::support::temp_dir("last-data-file");
        let folder = root.join("src/ReplicatedStorage");
        fs::create_dir_all(&folder)?;
        fs::write(
            root.join("default.project.json"),
            r#"{ "name": "x", "tree": { "$className": "DataModel", "ReplicatedStorage": { "$path": "src/ReplicatedStorage" } } }"#,
        )?;
        let loaded = load_project(None, Some(&root))?;
        for (file, is_staged) in [("A.luau", false), ("T.txt", true), ("B.luau", true)] {
            fs::write(folder.join(file), "return 1")?;
            assert_eq!(
                stage_pushed(&loaded, &root, || Ok(None))?.is_temporary(),
                is_staged
            );
        }
        fs::remove_file(folder.join("T.txt"))?;
        for file in ["C.luau", "D/E.luau"] {
            let file = folder.join(file);
            fs::create_dir_all(file.parent().unwrap())?;
            fs::write(file, "return 1")?;
            assert!(!stage_pushed(&loaded, &root, || Ok(None))?.is_temporary());
        }
        Ok(())
    }

    /// The folders of a staged copy and its files but for the stores, with the
    /// text of its scripts.
    fn staged_files(stage: &ProjectionStage) -> Result<BTreeMap<PathBuf, Option<String>>> {
        let mut held = BTreeMap::new();
        for entry in walkdir::WalkDir::new(stage.root()).min_depth(1) {
            let path = entry?.into_path();
            if path.extension().is_none_or(|kind| kind != "renium") {
                let text = path.is_file().then(|| fs::read_to_string(&path));
                let place = path.strip_prefix(stage.root())?.to_path_buf();
                held.insert(place, text.transpose()?);
            }
        }
        for (source, place) in lent::below(stage.root()) {
            held.insert(place, Some(fs::read_to_string(source)?));
        }
        Ok(held)
    }

    #[test]
    fn a_kept_copy_follows_its_files_as_a_new_one_has_them() -> Result<()> {
        let root = crate::tests::support::temp_dir("followed-copy");
        let shared = root.join("src/shared");
        fs::create_dir_all(shared.join("Kit"))?;
        let tree = r#"{ "name": "x", "tree": { "$className": "DataModel", "ReplicatedStorage": { "Shared": { "$path": "src/shared" } }, "ServerStorage": { "Own": { "$path": "src/own" } } } }"#;
        fs::write(root.join("default.project.json"), tree)?;
        fs::create_dir_all(root.join("src/own"))?;
        for file in [
            "shared/T.txt",
            "shared/Kit/Old.luau",
            "shared/Kit/Main.luau",
            "own/T.txt",
        ] {
            fs::write(root.join("src").join(file), "return 1")?;
        }
        let loaded = load_project(None, Some(&root))?;
        let kept = || stage_pushed(&loaded, &root, || Ok(None));
        let first = kept()?.root().to_path_buf();
        type Step<'a> = (&'a str, &'a dyn Fn() -> std::io::Result<()>);
        let steps: [Step<'_>; 5] = [
            ("removed", &|| fs::remove_file(shared.join("Kit/Old.luau"))),
            ("new folder", &|| fs::create_dir(shared.join("Empty"))),
            ("edited", &|| {
                fs::write(shared.join("Kit/Main.luau"), "return 23")
            }),
            ("folder in place of a file", &|| {
                fs::remove_file(shared.join("Kit/Main.luau"))?;
                fs::create_dir(shared.join("Kit/Main.luau"))
            }),
            ("removed folder", &|| fs::remove_dir_all(shared.join("Kit"))),
        ];
        for (what, step) in steps {
            step()?;
            crate::system::listing::list_again();
            let stage = kept()?;
            assert_eq!(stage.root(), first, "{what}");
            let anew = stage_project(&loaded)?;
            assert_eq!(staged_files(&stage)?, staged_files(&anew)?, "{what}");
        }

        // A command changed a store there, and another one failed halfway.
        let service = |name: &str| Some(BTreeSet::from([name.to_string()]));
        let stage = kept()?;
        let store = service_settings_path(&stage.root().join("ReplicatedStorage"));
        let stores = BTreeMap::from([("ReplicatedStorage".to_string(), b"changed".to_vec())]);
        rewrite_staged_stores(&stage, stores)?;
        assert_eq!(fs::read(&store)?, b"changed");
        drop(stage);
        let other = root.join("other");
        let stage = stage_pushed(&loaded, &other, || Ok(service("ReplicatedStorage")))?;
        let begun = stage.root().join("ServerStorage/Begun.luau");
        drop(stage);
        fs::create_dir_all(begun.parent().unwrap())?;
        fs::write(&begun, "return 1")?;
        let stage = stage_pushed(&loaded, &other, || Ok(service("ServerStorage")))?;
        assert!(begun.starts_with(stage.root()) && !begun.is_file());
        Ok(())
    }

    #[test]
    fn a_service_without_a_folder_is_staged_by_what_the_project_says() -> Result<()> {
        let model = r#"<roblox version="4"><Item class="Folder" referent="a"><Properties><string name="Name">a</string></Properties><Item class="Model" referent="b"><Properties><string name="Name">Kit</string></Properties></Item></Item></roblox>"#;
        for node in [
            json!({ "Kit": { "$className": "Model" } }),
            json!({ "$path": "all.rbxmx" }),
        ] {
            let root = crate::tests::support::temp_dir("service-by-its-project");
            fs::write(root.join("all.rbxmx"), model)?;
            let tree = json!({ "$className": "DataModel", "ReplicatedStorage": node });
            let project = json!({ "name": "x", "tree": tree });
            fs::write(root.join("default.project.json"), project.to_string())?;
            let stage = stage_project(&load_project(None, Some(&root))?)?;
            let store = service_settings_path(&stage.root().join("ReplicatedStorage"));
            let store = SettingsBytecode::read_file(&store)?;
            let kit = store.instances.iter().find(|row| row.name == "Kit");
            assert_eq!(kit.context("no Kit")?.class_name, "Model", "{node}");
        }
        Ok(())
    }

    #[test]
    fn a_push_of_one_service_leaves_the_kept_copy_of_another() -> Result<()> {
        let root = crate::tests::support::temp_dir("copy-of-each");
        let to_send = |service: &str| {
            let root = root.join("sent").join(service);
            fs::create_dir_all(root.join("src").join(service))?;
            fs::write(root.join("src").join(service).join("T.txt"), "text")?;
            fs::write(
                root.join("renium.project.jsonc"),
                r#"{ "schemaVersion": 1 }"#,
            )?;
            note_some_services(&root, &[service.to_string()])?;
            load_project(None, Some(&root))
        };
        let one = to_send("ReplicatedStorage")?;
        let kept = stage_pushed(&one, &root, || Ok(None))?.root().to_path_buf();
        let other = to_send("ServerStorage")?;
        assert_ne!(stage_pushed(&other, &root, || Ok(None))?.root(), kept);
        assert_eq!(stage_pushed(&one, &root, || Ok(None))?.root(), kept);
        Ok(())
    }

    #[test]
    fn what_projects_take_from_elsewhere_follows_their_files() -> Result<()> {
        let root = crate::tests::support::temp_dir("taken-elsewhere");
        fs::create_dir_all(root.join("src/shared/In"))?;
        fs::write(
            root.join("default.project.json"),
            r#"{ "name": "x", "tree": { "$className": "DataModel", "ReplicatedStorage": { "Shared": { "$path": "src/shared" } } } }"#,
        )?;
        let loaded = load_project(None, Some(&root))?;
        let lib = |path: &str| {
            let text = format!(r#"{{ "name": "Lib", "tree": {{ "$path": "{path}" }} }}"#);
            fs::write(root.join("src/shared/In/Lib.project.json"), text)
        };
        let taken = || sources_elsewhere(&loaded);
        let one = [absolute_path(&root.join("one"))];
        assert!(taken()?.is_empty());
        lib("../../../one")?;
        assert_eq!(taken()?, one);
        {
            let _request = crate::system::listing::ListedOnce::of_request();
            Listing::of(&root.join("src"));
            fs::write(root.join("src/shared/Later.project.json"), "{}")?;
            assert_eq!(taken()?, one);
            lib("../../../two")?;
            assert_eq!(taken()?, one);
            crate::system::listing::list_again();
            assert_eq!(taken()?, [absolute_path(&root.join("two"))]);
            fs::remove_file(root.join("src/shared/In/Lib.project.json"))?;
            assert!(taken()?.is_empty());
        }
        Ok(())
    }

    /// The look at the files for the copy tells what projects there are.
    #[test]
    fn a_push_of_a_file_lists_no_folder_for_the_projects_in_it() -> Result<()> {
        let root = crate::tests::support::temp_dir("seen-projects");
        fs::create_dir_all(root.join("src/shared/In"))?;
        let script = root.join("src/shared/A.luau");
        fs::write(&script, "return 1")?;
        let tree = r#"{"name":"x","tree":{"$className":"DataModel","ReplicatedStorage":{"Shared":{"$path":"src/shared"}}}}"#;
        fs::write(root.join("default.project.json"), tree)?;
        let lib = r#"{ "name": "Lib", "tree": { "$path": "../../../one" } }"#;
        fs::write(root.join("src/shared/In/Lib.project.json"), lib)?;
        fs::create_dir(root.join("one"))?;
        let loaded = load_project(None, Some(&root))?;
        let _request = crate::system::listing::ListedOnce::of_request();
        drop(stage_project_cached(&loaded, &[])?);
        fs::write(&script, "return 2, 3")?;
        crate::system::listing::list_again();
        crate::system::listing::LISTED.take();
        drop(stage_project_cached(
            &loaded,
            std::slice::from_ref(&script),
        )?);
        let places = StagedPlaces::of(&loaded)?.of_source(&script)?;
        assert_eq!(places, [Path::new("ReplicatedStorage/Shared/A.luau")]);
        let one = absolute_path(&root.join("one"));
        assert_eq!(sources_elsewhere(&loaded)?, std::slice::from_ref(&one));
        let listed = crate::system::listing::LISTED.take();
        let again = listed.iter().filter(|at| at.starts_with(root.join("src")));
        assert_eq!(again.count(), 0, "{listed:?}");
        Ok(())
    }

    /// Files that a project in a mapped folder takes from outside of it are
    /// watched, and a copy of them is not used again once they changed.
    #[test]
    fn a_kept_copy_goes_with_a_file_from_elsewhere() -> Result<()> {
        let root = crate::tests::support::temp_dir("file-from-elsewhere");
        let vendor = root.join("vendor/lib");
        fs::create_dir_all(&vendor)?;
        fs::create_dir_all(root.join("src/shared"))?;
        fs::write(
            root.join("default.project.json"),
            r#"{ "name": "x", "tree": { "$className": "DataModel", "ReplicatedStorage": { "Shared": { "$path": "src/shared" } } } }"#,
        )?;
        fs::write(
            root.join("src/shared/Lib.project.json"),
            r#"{ "name": "Lib", "tree": { "$path": "../../vendor/lib" } }"#,
        )?;
        let loaded = load_project(None, Some(&root))?;
        for (age, text) in [(60, "first"), (30, "second")] {
            for file in ["Script.luau", "Text.txt"] {
                fs::write(vendor.join(file), text)?;
                let file = fs::File::options().write(true).open(vendor.join(file))?;
                file.set_modified(SystemTime::now() - Duration::from_secs(age))?;
            }
            let staged = stage_project(&loaded)?;
            let staged = staged.root().join("ReplicatedStorage");
            let store = SettingsBytecode::read_file(&service_settings_path(&staged))?;
            let row = store.instances.iter().find(|row| row.name == "Text");
            assert_eq!(row.context("No Text")?.properties["Value"], json!(text));
            let script = lent::read_script(&staged.join("Shared/Lib/Script.luau"))?;
            assert_eq!(script, text);
        }
        let places = project_source_to_staged_relatives(&loaded, &vendor.join("Script.luau"))?;
        assert_eq!(
            places,
            [Path::new("ReplicatedStorage/Shared/Lib/Script.luau")]
        );
        let watched = project_watch_inputs(&loaded)?.directories;
        assert!(watched.contains(&absolute_path(&vendor)), "{watched:?}");
        Ok(())
    }

    /// The store keeps the id a folder got before it took another name, which
    /// is that of a new folder of the old one.
    #[test]
    fn a_new_folder_leaves_its_id_to_the_one_that_had_its_name() -> Result<()> {
        use crate::bytecode::{add_batch::new_store_document, write_store};
        let root = crate::tests::support::temp_dir("id-of-a-moved-folder");
        let shared = root.join("src/shared");
        fs::create_dir_all(shared.join("T/In"))?;
        fs::write(
            root.join("default.project.json"),
            r#"{ "name": "x", "tree": { "$className": "DataModel", "ReplicatedStorage": { "Shared": { "$path": "src/shared" } } } }"#,
        )?;
        for text in ["T/In.txt", "T/Of.txt"] {
            fs::write(shared.join(text), "a")?;
        }
        let services = ["ReplicatedStorage".to_string()];
        let rows = || -> Result<Vec<(String, String)>> {
            let rows = services_to_send((&root, &root), &services, &[])?;
            let rows = rows["ReplicatedStorage"].instances.iter();
            Ok(rows
                .map(|row| (row.settings_id.clone(), row.name.clone()))
                .collect())
        };
        let id_of = |name: &str| -> Result<String> {
            let row = rows()?.into_iter().find(|row| row.1 == name);
            Ok(row.with_context(|| format!("No {name}"))?.0)
        };
        let id = id_of("T")?;
        let store = crate::project::storage::service_store(&shared);
        let mut document = new_store_document(&store, "")?;
        (document.instances).push(crate::settings::bytecode::SettingsBytecodeInstance::new(
            id.clone(),
            "U".to_string(),
            "Folder".to_string(),
            Some(0),
        ));
        write_store(&store, &document)?;
        fs::create_dir_all(shared.join("U"))?;
        fs::write(shared.join("U/Mod.luau"), "return 1")?;
        assert_eq!(id_of("U")?, id);
        let ids = rows()?.into_iter().map(|row| row.0).collect::<Vec<_>>();
        assert_eq!(ids.iter().collect::<HashSet<_>>().len(), ids.len());
        Ok(())
    }

    /// The store can have instances of one name in another order than their
    /// files, or one whose file has another ending since: each stays the one of
    /// its file, and is what that makes it.
    #[test]
    fn a_store_leaves_each_file_its_instance() -> Result<()> {
        use crate::bytecode::{add_batch::new_store_document, write_store};
        use crate::editor::paths::{editor_run_context_value, run_context_name};
        use crate::settings::bytecode::SettingsBytecodeInstance;
        const NEW: &str = r#""emitLegacyScripts": false,"#;
        let (server, client) = (("Script", "Server"), ("Script", "Client"));
        let (legacy, module) = (("Script", "Legacy"), ("ModuleScript", ""));
        let (local, folder) = (("LocalScript", ""), ("Folder", ""));
        // The files, the instances the store has, and those the files make, each
        // with the place it has in the store.
        type Kind<'a> = (&'a str, &'a str);
        type Case<'a> = (
            &'a str,
            &'a [&'a str],
            &'a [Kind<'a>],
            &'a [(Kind<'a>, Option<usize>)],
        );
        let cases: [Case; 11] = [
            (
                "",
                &["Shop.luau", "Shop.server.luau"],
                &[legacy],
                &[(module, None), (legacy, Some(0))],
            ),
            (
                "",
                &["Shop.luau", "Shop.server.luau"],
                &[client, module],
                &[(module, Some(1)), (client, Some(0))],
            ),
            (
                "",
                &["Shop/In.luau", "Shop.server.luau"],
                &[legacy],
                &[(folder, None), (legacy, Some(0))],
            ),
            (
                "",
                &["Shop.client.luau", "Shop.server.luau"],
                &[legacy, local],
                &[(local, Some(1)), (legacy, Some(0))],
            ),
            (
                NEW,
                &["Shop.client.luau", "Shop.server.luau"],
                &[server],
                &[(client, None), (server, Some(0))],
            ),
            (
                NEW,
                &["Shop.client.luau", "Shop.server.luau"],
                &[server, client],
                &[(client, Some(1)), (server, Some(0))],
            ),
            ("", &["Shop.client.luau"], &[legacy], &[(local, Some(0))]),
            ("", &["Shop.luau"], &[server], &[(module, Some(0))]),
            (NEW, &["Shop.client.luau"], &[server], &[(client, Some(0))]),
            (
                "",
                &["Shop.luau", "Shop.client.luau"],
                &[module, legacy],
                &[(local, Some(1)), (module, Some(0))],
            ),
            (
                "",
                &[
                    "Shop/default.project.json",
                    "Shop/main.luau",
                    "Shop.server.luau",
                ],
                &[folder, legacy],
                &[(module, Some(0)), (legacy, Some(1))],
            ),
        ];
        for (settings, files, held, wanted) in cases {
            let root = crate::tests::support::temp_dir("store-and-files");
            let shared = root.join("src/shared");
            fs::write(
                root.join("default.project.json"),
                format!(
                    r#"{{ "name": "x", {settings} "tree": {{ "$className": "DataModel", "ReplicatedStorage": {{ "Shared": {{ "$path": "src/shared" }} }} }} }}"#
                ),
            )?;
            for file in files {
                let file = shared.join(file);
                fs::create_dir_all(file.parent().context("No folder")?)?;
                let text = match file.extension().is_some_and(|ending| ending == "json") {
                    true => r#"{ "name": "Shop", "tree": { "$path": "main.luau" } }"#,
                    false => "return 1",
                };
                fs::write(file, text)?;
            }
            let store = crate::project::storage::service_store(&shared);
            let mut document = new_store_document(&store, "")?;
            for (at, (class, context)) in held.iter().enumerate() {
                let (name, class) = ("Shop".to_string(), class.to_string());
                let mut row = SettingsBytecodeInstance::new(at.to_string(), name, class, Some(0));
                if !context.is_empty() {
                    let context = editor_run_context_value(context);
                    row.properties.insert("RunContext".into(), context);
                }
                document.instances.push(row);
                if held[at].0 == "Folder" {
                    let (folder, class) = (document.instances.len() - 1, "ModuleScript".into());
                    let id = format!("main{at}");
                    let row = SettingsBytecodeInstance::new(id, "main".into(), class, Some(folder));
                    document.instances.push(row);
                }
            }
            write_store(&store, &document)?;
            let services = ["ReplicatedStorage".to_string()];
            let rows = services_to_send((&root, &root), &services, &[])?;
            let rows = rows["ReplicatedStorage"].instances.iter();
            let rows = rows.filter(|row| row.name == "Shop");
            let rows = rows.map(|row| {
                let context = row.properties.get("RunContext").and_then(run_context_name);
                let kind = (&*row.class_name, context.unwrap_or_default());
                (kind, row.settings_id.parse::<usize>().ok())
            });
            let mut rows = rows.collect::<Vec<_>>();
            rows.sort_unstable();
            assert_eq!(rows, wanted, "{files:?} {held:?}");
        }
        Ok(())
    }

    /// Every file and folder of one name is an instance, whether the project
    /// maps a whole service or a folder below one.
    #[test]
    fn whole_services_have_files_of_one_name_too() -> Result<()> {
        let cases: [(&[&str], &[&str], &[&str]); 5] = [
            (
                &["T.lua", "T.luau", "T/init.luau"],
                &[],
                &["T ModuleScript", "T ModuleScript", "T ModuleScript"],
            ),
            (&["T.client.luau"], &["T"], &["T Folder", "T LocalScript"]),
            (
                &["T.client.luau", "U/In/In.luau", "U.csv"],
                &[],
                &[
                    "In Folder",
                    "In ModuleScript",
                    "T LocalScript",
                    "U Folder",
                    "U LocalizationTable",
                ],
            ),
            (
                &["T/init.luau", "T/init.server.luau"],
                &[],
                &["T ModuleScript"],
            ),
            (&["U.luau"], &["T"], &["T Folder", "U ModuleScript"]),
        ];
        let shapes = [
            (
                "src/ReplicatedStorage",
                r#"{ "$path": "src/ReplicatedStorage" }"#,
            ),
            ("src/shared", r#"{ "Shared": { "$path": "src/shared" } }"#),
        ];
        for (source, tree) in shapes {
            for (files, folders, wanted) in cases {
                let root = crate::tests::support::temp_dir("one-name-in-services");
                let source = root.join(source);
                fs::create_dir_all(&source)?;
                fs::write(
                    root.join("default.project.json"),
                    format!(
                        r#"{{ "name": "x", "tree": {{ "$className": "DataModel", "ReplicatedStorage": {tree} }} }}"#
                    ),
                )?;
                for folder in folders {
                    fs::create_dir_all(source.join(folder))?;
                }
                for file in files {
                    let file = source.join(file);
                    fs::create_dir_all(file.parent().context("No folder")?)?;
                    let is_table = file.extension().is_some_and(|ending| ending == "csv");
                    let text = if is_table {
                        "Key,Source,en\nA,a,a\n"
                    } else {
                        "return 1"
                    };
                    fs::write(file, text)?;
                }
                let services = ["ReplicatedStorage".to_string()];
                let rows = services_to_send((&root, &root), &services, &[])?;
                let rows = rows["ReplicatedStorage"].instances.iter();
                let rows = rows.map(|row| format!("{} {}", row.name, row.class_name));
                let mut rows = rows
                    .filter(|row| !row.starts_with("ReplicatedStorage ") && row != "Shared Folder")
                    .collect::<Vec<_>>();
                rows.sort();
                assert_eq!(rows, wanted, "{tree} {files:?} {folders:?}");
                let own = OwnFiles::of(&load_project(None, Some(&root))?)?;
                assert!(!own.hold("ReplicatedStorage"));
            }
        }
        Ok(())
    }

    /// A folder that is a project of its own and the script of its name beside it
    /// are an instance each, and each gets what is changed of it. Another
    /// project there is one instance as before.
    #[test]
    fn a_project_in_a_folder_stands_beside_the_script_of_its_name() -> Result<()> {
        let shapes = [
            ("ReplicatedStorage", r#"{ "$path": "src" }"#),
            (
                "ReplicatedStorage/Shared",
                r#"{ "Shared": { "$path": "src" } }"#,
            ),
        ];
        for (place, tree) in shapes {
            for (path, own) in [("lib", "lib/init.luau"), ("main.luau", "main.luau")] {
                let root = crate::tests::support::temp_dir("project-beside-script");
                let files = ["src/Lib.luau", &format!("src/Lib/{own}")].map(|file| root.join(file));
                let other = root.join("src/Other").join(own);
                for file in files.iter().chain([&other]) {
                    fs::create_dir_all(file.parent().context("No folder")?)?;
                    fs::write(file, "return 0")?;
                }
                fs::write(
                    root.join("default.project.json"),
                    format!(
                        r#"{{ "name": "x", "tree": {{ "$className": "DataModel", "ReplicatedStorage": {tree} }} }}"#
                    ),
                )?;
                for name in ["Lib", "Other"] {
                    fs::write(
                        root.join("src").join(name).join("default.project.json"),
                        format!(r#"{{ "name": "{name}", "tree": {{ "$path": "{path}" }} }}"#),
                    )?;
                }
                let services = ["ReplicatedStorage".to_string()];
                let rows = services_to_send((&root, &root), &services, &[])?;
                let rows = rows["ReplicatedStorage"].instances.iter();
                let rows = rows.filter(|row| row.name == "Lib" || row.name == "Other");
                let classes = rows.map(|row| row.class_name.as_str()).collect::<Vec<_>>();
                assert_eq!(classes, ["ModuleScript"; 3], "{tree} {path}");

                let loaded = load_project(None, Some(&root))?;
                let stage = stage_project(&loaded)?;
                let staged = ["Lib.luau", "Lib/init.luau"];
                let mut places = StagedPlaces::of(&loaded)?;
                for (source, staged) in files
                    .iter()
                    .zip(staged)
                    .chain([(&other, "Other/init.luau")])
                {
                    let found =
                        project_source_to_staged_paths(&loaded, &mut places, source, stage.root())?;
                    let staged = stage.root().join(place).join(staged);
                    assert_eq!(found[0], staged, "{tree} {path}");
                }
                for file in staged {
                    let file = stage.root().join(place).join(file);
                    assert_eq!(fs::read_to_string(&file)?, "return 0");
                    fs::write(&file, format!("return {:?}", file.file_name()))?;
                }
                syncback_project_projection(&loaded, &stage, None, &mut Default::default())?;
                for (file, staged) in files.iter().zip(staged) {
                    let wanted = format!("return {:?}", Path::new(staged).file_name());
                    assert_eq!(fs::read_to_string(file)?, wanted, "{tree} {path}");
                }
            }
        }
        Ok(())
    }

    /// The copy that a push keeps loses a folder with the files in it.
    #[test]
    fn a_deleted_folder_leaves_its_name_to_the_files_beside_it() -> Result<()> {
        let shapes = [
            (
                "src/ReplicatedStorage",
                r#"{ "$path": "src/ReplicatedStorage" }"#,
            ),
            ("src/shared", r#"{ "Shared": { "$path": "src/shared" } }"#),
        ];
        for (source, tree) in shapes {
            let root = crate::tests::support::temp_dir("deleted-beside-a-script");
            let source = root.join(source);
            fs::create_dir_all(source.join("V"))?;
            fs::write(
                root.join("default.project.json"),
                format!(
                    r#"{{ "name": "x", "tree": {{ "$className": "DataModel", "ReplicatedStorage": {tree} }} }}"#
                ),
            )?;
            for file in ["V/init.lua", "V/In.lua", "V.client.lua"] {
                fs::write(source.join(file), "return 1")?;
            }
            let services = ["ReplicatedStorage".to_string()];
            let classes = || -> Result<Vec<String>> {
                let rows = services_to_send((&root, &root), &services, &[])?;
                let rows = rows["ReplicatedStorage"].instances.iter();
                let named = rows.filter(|row| row.name == "V" || row.name == "In");
                Ok(named.map(|row| row.class_name.clone()).collect())
            };
            assert_eq!(classes()?.len(), 3, "{tree}");
            fs::remove_dir_all(source.join("V"))?;
            assert_eq!(classes()?, ["LocalScript"], "{tree}");
        }
        Ok(())
    }

    /// Two modules of one name keep their rows once a store has them.
    #[test]
    fn a_module_beside_a_folder_of_its_name_stays_the_one_it_was() -> Result<()> {
        let root = crate::tests::support::temp_dir("module-beside-folder");
        let source = root.join("src/ReplicatedStorage");
        fs::create_dir_all(source.join("V.x"))?;
        fs::write(
            root.join("default.project.json"),
            r#"{ "name": "x", "tree": { "$className": "DataModel", "ReplicatedStorage": { "$path": "src/ReplicatedStorage" } } }"#,
        )?;
        for file in ["V.x/init.luau", "V.x.client.luau", "V.x.luau"] {
            fs::write(source.join(file), "return 1")?;
        }
        let meta = r#"{"attributes":{"N":1}}"#;
        fs::write(source.join("V.x.meta.json"), meta)?;
        let services = ["ReplicatedStorage".to_string()];
        let rows = || services_to_send((&root, &root), &services, &[]);
        let own = |document: &SettingsBytecode| {
            let mut rows = document.instances.iter();
            let own =
                rows.find(|row| row.class_name == "ModuleScript" && row.attributes.is_empty());
            own.map(|row| row.settings_id.clone())
        };
        let first = rows()?.remove("ReplicatedStorage").context("No service")?;
        assert!(own(&first).is_some());
        first.write_file(&crate::system::files::service_settings_path(&source))?;
        assert_eq!(own(&rows()?["ReplicatedStorage"]), own(&first));
        Ok(())
    }

    /// A project that maps one file keeps its row where a script of its name comes
    /// beside it or goes.
    #[test]
    fn a_project_of_one_file_is_the_same_with_and_without_a_twin() -> Result<()> {
        let root = crate::tests::support::temp_dir("one-file-project");
        let source = root.join("src/ReplicatedStorage");
        fs::create_dir_all(source.join("L"))?;
        fs::write(
            root.join("default.project.json"),
            r#"{ "name": "x", "tree": { "$className": "DataModel", "ReplicatedStorage": { "$path": "src/ReplicatedStorage" } } }"#,
        )?;
        fs::write(
            source.join("L/default.project.json"),
            r#"{ "name": "L", "tree": { "$path": "main.luau" } }"#,
        )?;
        fs::write(source.join("L/main.luau"), "return 1")?;
        let rows = || -> Result<Vec<String>> {
            let services = ["ReplicatedStorage".to_string()];
            let sent = services_to_send((&root, &root), &services, &[])?;
            let rows = sent["ReplicatedStorage"].instances.iter();
            let rows = rows.filter(|row| row.name == "L" && row.class_name == "ModuleScript");
            Ok(rows.map(|row| row.settings_id.clone()).collect())
        };
        let mut alone = rows()?;
        fs::write(source.join("L.luau"), "return 2")?;
        let mut both = rows()?;
        fs::remove_dir_all(source.join("L"))?;
        fs::create_dir_all(source.join("Other"))?;
        fs::write(source.join("Other/init.server.luau"), "return 3")?;
        alone.extend(rows()?);
        alone.sort();
        both.sort();
        assert_eq!(both, alone);
        Ok(())
    }

    /// A copy of a project that lacks a script does not take its folder for an
    /// empty one.
    #[test]
    fn a_copy_is_read_as_its_project() -> Result<()> {
        use crate::snapshot::export::ExportProjectStage;
        let root = crate::tests::support::temp_dir("read-as-the-project");
        let folder = root.join("src/ReplicatedStorage/T");
        fs::create_dir_all(&folder)?;
        fs::write(folder.join("init.luau"), "return 1")?;
        fs::write(
            root.join("default.project.json"),
            r#"{ "name": "x", "tree": { "$className": "DataModel", "ReplicatedStorage": { "$path": "src/ReplicatedStorage" } } }"#,
        )?;
        let is_staged = || project_requires_temporary_stage(&load_project(None, Some(&root))?);
        assert!(!is_staged()?);
        let copy = || ExportProjectStage::create_for_comparison(&root, Path::new("src"), &[]);
        let full = copy()?;
        let copied = full.loaded.as_ref().context("No copy")?;
        fs::create_dir_all(copied.root.join("src/ReplicatedStorage/T"))?;
        assert!(!project_requires_temporary_stage(copied)?);
        fs::remove_file(folder.join("init.luau"))?;
        assert!(is_staged()?);
        let empty = copy()?;
        let copied = empty.loaded.as_ref().context("No copy")?;
        assert!(project_requires_temporary_stage(copied)?);
        drop((full, empty));
        Ok(())
    }

    /// Studio still has what files deleted since gave: it says those very
    /// files, and nothing of them is only Studio's.
    #[test]
    fn what_deleted_files_gave_is_as_it_was_in_studio() -> Result<()> {
        use crate::snapshot::export::SyncedFiles;
        use crate::system::{files::sha256_hex, path_map::PathMap};
        use crate::tests::support::temp_dir;
        let trees = [
            r#"{ "$path": "src/shared" }"#,
            r#"{ "Shared": { "$path": "src/shared" } }"#,
        ];
        let files = ["A.luau", "T.lua", "T.luau", "T.txt", "U.csv", "V.lua"];
        let gone = [&files[1..], &files[3..5], &files[4..], &files[1..3]];
        for (tree, gone) in trees.iter().flat_map(|tree| gone.map(|gone| (tree, gone))) {
            let root = temp_dir("gone-since");
            let shared = root.join("src/shared");
            fs::create_dir_all(&shared)?;
            fs::write(
                root.join("default.project.json"),
                format!(
                    r#"{{ "name": "x", "tree": {{ "$className": "DataModel", "ReplicatedStorage": {tree} }} }}"#
                ),
            )?;
            let texts = files.map(|file| {
                let is_table = file == "U.csv";
                let text = if is_table {
                    "Key,Source,en\nA,a,a\n"
                } else {
                    "return 1"
                };
                (Path::new("src/shared").join(file), text)
            });
            let mut hashes = PathMap::new();
            for (path, text) in &texts {
                fs::write(root.join(path), text)?;
                hashes.insert(path.clone(), sha256_hex(text.as_bytes()));
            }
            let part = Path::new("default.project.json").join("ReplicatedStorage");
            hashes.insert(part, sha256_hex(b"{}"));
            let loaded = load_project(None, Some(&root))?;
            let studio = stage_project(&loaded)?;
            for file in gone {
                fs::remove_file(shared.join(file))?;
            }
            let stage = stage_project(&loaded)?.dated();
            let [from, to] = [&studio, &stage].map(|stage| stage.root().join("ReplicatedStorage"));
            crate::system::files::retry_denied(|| fs::remove_dir_all(&to))?;
            projection::copy_directory_tree(&from, &to)?;
            let last = SyncedFiles {
                path: root.join(".renium/last"),
                hashes: Arc::new(hashes),
                ..Default::default()
            };
            for (path, text) in texts {
                last.keep(&path, text)?;
            }
            syncback_project_projection(&loaded, &stage, Some(&last), &mut Default::default())?;
            let left = fs::read_dir(&shared)?.map(|entry| Ok(entry?.file_name()));
            let mut left = left.collect::<Result<Vec<_>>>()?;
            left.sort();
            assert_eq!(left, files, "{tree} {gone:?}");
            for store in walkdir::WalkDir::new(root.join("instances")) {
                let store = store?.into_path();
                if path_extension_is(&store, &["renium"]) {
                    let rows = SettingsBytecode::read_file(&store)?.instances;
                    let mut classes = rows.iter().map(|row| row.class_name.as_str());
                    assert!(
                        !classes.any(|class| ["StringValue", "LocalizationTable"].contains(&class)),
                        "{tree} {gone:?}"
                    );
                }
            }
        }
        Ok(())
    }

    /// Where a script comes beside a synced one that Studio cannot tell from it, a
    /// pull takes what Studio has for the synced one, and the new one for unsent.
    #[test]
    fn a_new_script_alike_leaves_the_synced_one_as_it_is() -> Result<()> {
        use crate::settings::bytecode::{SETTINGS_BINARY_VERSION, SettingsBytecodeInstance};
        use crate::snapshot::export::SyncedFiles;
        use crate::system::{files::sha256_hex, path_map::PathMap};
        let shared = Path::new("src/shared");
        let alone: &[(&str, &str)] = &[("T.luau", "return 1")];
        let others: [&[(&str, &str)]; 3] = [
            &[("T/init.luau", "return 2")],
            &[
                (
                    "T/default.project.json",
                    r#"{ "name": "T", "tree": { "$path": "main.luau" } }"#,
                ),
                ("T/main.luau", "return 2"),
            ],
            &[
                (
                    "T/default.project.json",
                    r#"{ "name": "T", "tree": { "$path": "lib" } }"#,
                ),
                ("T/lib/init.luau", "return 2"),
            ],
        ];
        let orders = others.map(|other| [(alone, other), (other, alone)]);
        let orders = orders.as_flattened().iter();
        let trees = [
            r#"{ "$path": "src/shared" }"#,
            r#"{ "Shared": { "$path": "src/shared" } }"#,
        ];
        let cases = orders.flat_map(|order| trees.map(|tree| (order, tree)));
        for (((first, second), tree), is_built) in
            cases.flat_map(|case| [(case, false), (case, true)])
        {
            let root = crate::tests::support::temp_dir("alike-since");
            let write = |files: &[(&str, &str)]| -> Result<()> {
                for (file, text) in files {
                    let path = root.join(shared).join(file);
                    fs::create_dir_all(path.parent().context("No folder")?)?;
                    fs::write(path, text)?;
                }
                Ok(())
            };
            write(first)?;
            fs::write(
                root.join("default.project.json"),
                format!(
                    r#"{{ "name": "x", "tree": {{ "$className": "DataModel", "ReplicatedStorage": {tree} }} }}"#
                ),
            )?;
            let loaded = load_project(None, Some(&root))?;
            let studio = stage_project(&loaded)?;
            let from = studio.root().join("ReplicatedStorage");
            if is_built {
                // Rojo built the place, so Studio has ids of its own.
                let mut instances = Vec::new();
                let names = [
                    ("ReplicatedStorage", "ReplicatedStorage"),
                    ("Shared", "Folder"),
                    ("T", "ModuleScript"),
                ];
                for (name, class) in names {
                    if name == "Shared" && !tree.contains(name) {
                        continue;
                    }
                    let above = instances.len().checked_sub(1);
                    let id = format!("studio-{name}");
                    instances.push(SettingsBytecodeInstance::new(
                        id,
                        name.into(),
                        class.into(),
                        above,
                    ));
                }
                let version = SETTINGS_BINARY_VERSION;
                let store = SettingsBytecode { version, instances };
                store.write_file(&crate::system::files::service_settings_path(&from))?;
            }
            write(second)?;
            let stage = stage_project(&loaded)?.dated();
            let to = stage.root().join("ReplicatedStorage");
            crate::system::files::retry_denied(|| fs::remove_dir_all(&to))?;
            projection::copy_directory_tree(&from, &to)?;
            let mut hashes = PathMap::new();
            for (file, text) in *first {
                hashes.insert(shared.join(file), sha256_hex(text.as_bytes()));
            }
            let last = SyncedFiles {
                path: root.join(".renium/last"),
                hashes: Arc::new(hashes),
                ..Default::default()
            };
            for (file, text) in *first {
                last.keep(&shared.join(file), *text)?;
            }
            let unheld =
                syncback_project_projection(&loaded, &stage, Some(&last), &mut Default::default())?;
            let case = format!("{first:?} {second:?} {tree} {is_built}");
            assert!(unheld.iter().all(|unheld| unheld.note.is_none()), "{case}");
            for (files, is_synced) in [(first, true), (second, false)] {
                for (file, text) in *files {
                    let now = fs::read_to_string(root.join(shared).join(file)).ok();
                    let stays = now.as_deref() == Some(*text) || now.is_none() && !is_synced;
                    assert!(stays, "{file} {now:?} in {case}");
                }
            }
        }
        Ok(())
    }

    /// Studio edited one of two alike scripts and renamed the other, so neither the
    /// last sync nor the text tells which is left.
    #[test]
    fn an_edit_beside_a_renamed_script_alike_reaches_its_own_file() -> Result<()> {
        use crate::settings::bytecode::SettingsBytecode;
        use crate::snapshot::export::SyncedFiles;
        use crate::system::{files::sha256_hex, path_map::PathMap};
        let shared = Path::new("src/shared");
        let project = r#"{ "name": "T", "tree": { "$path": "main.luau" } }"#;
        let files = [
            ("T.luau", "return 'script'"),
            ("T/main.luau", "return 'project'"),
            ("T/default.project.json", project),
        ];
        // The row that Studio renamed, its staged file and that of the other.
        for (row, renamed, left, edited) in [
            (1, "T/init.luau", "T.luau", "T.luau"),
            (2, "T.luau", "T/init.luau", "T/main.luau"),
        ] {
            let root = crate::tests::support::temp_dir("alike-renamed");
            fs::create_dir_all(root.join(shared).join("T"))?;
            let mut hashes = PathMap::new();
            for (file, text) in files {
                fs::write(root.join(shared).join(file), text)?;
                hashes.insert(shared.join(file), sha256_hex(text.as_bytes()));
            }
            fs::write(
                root.join("default.project.json"),
                r#"{ "name": "x", "tree": { "$className": "DataModel", "ReplicatedStorage": { "$path": "src/shared" } } }"#,
            )?;
            let last = SyncedFiles {
                path: root.join(".renium/last"),
                hashes: Arc::new(hashes),
                ..Default::default()
            };
            for (file, text) in files {
                last.keep(&shared.join(file), text)?;
            }
            let loaded = load_project(None, Some(&root))?;
            let stage = stage_project(&loaded)?.dated();
            let service = stage.root().join("ReplicatedStorage");
            let store = crate::system::files::service_settings_path(&service);
            let mut document = SettingsBytecode::read_file(&store)?;
            document.instances[row].name = "Moved".into();
            document.write_file(&store)?;
            fs::rename(service.join(renamed), service.join("Moved.luau"))?;
            fs::write(service.join(left), "return 'edited'")?;
            syncback_project_projection(&loaded, &stage, Some(&last), &mut Default::default())?;
            let now = |file| fs::read_to_string(root.join(shared).join(file));
            assert_eq!(now(edited)?, "return 'edited'");
            if edited == "T.luau" {
                assert_eq!(now("T/main.luau")?, "return 'project'");
            } else {
                assert_eq!(now("Moved.luau")?, "return 'script'");
            }
        }
        Ok(())
    }

    /// A script beside a project of its name whose file went since is still there in
    /// Studio as that file, and no copy of the project.
    #[test]
    fn a_script_beside_a_project_goes_with_its_file() -> Result<()> {
        use crate::snapshot::export::SyncedFiles;
        use crate::system::{files::sha256_hex, path_map::PathMap};
        for (source, script) in [("main.luau", "T/main.luau"), ("lib", "T/lib/init.luau")] {
            // The last one has a copy of the project in Studio, too.
            for (twin, copy) in [
                ("T.luau", None),
                ("T.server.luau", None),
                ("T.server.luau", Some("T.luau")),
            ] {
                let root = crate::tests::support::temp_dir("script-beside-project");
                let shared = root.join("src/shared");
                let project = format!(r#"{{ "name": "T", "tree": {{ "$path": "{source}" }} }}"#);
                let files = [
                    (twin, "return 1"),
                    ("T/default.project.json", &project),
                    (script, "return 2"),
                ];
                fs::create_dir_all(shared.join("T/lib"))?;
                fs::write(
                    root.join("default.project.json"),
                    r#"{ "name": "x", "tree": { "$className": "DataModel", "ReplicatedStorage": { "Shared": { "$path": "src/shared" } } } }"#,
                )?;
                let mut hashes = PathMap::new();
                for (file, text) in files {
                    fs::write(shared.join(file), text)?;
                    let path = Path::new("src/shared").join(file);
                    hashes.insert(path, sha256_hex(text.as_bytes()));
                }
                if let Some(copy) = copy {
                    fs::write(shared.join(copy), "return 2")?;
                }
                let loaded = load_project(None, Some(&root))?;
                let studio = stage_project(&loaded)?;
                for file in copy.iter().chain([&twin]) {
                    fs::remove_file(shared.join(file))?;
                }
                let stage = stage_project(&loaded)?.dated();
                let [from, to] =
                    [&studio, &stage].map(|stage| stage.root().join("ReplicatedStorage"));
                crate::system::files::retry_denied(|| fs::remove_dir_all(&to))?;
                projection::copy_directory_tree(&from, &to)?;
                let last = SyncedFiles {
                    path: root.join(".renium/last"),
                    hashes: Arc::new(hashes),
                    ..Default::default()
                };
                let unheld = syncback_project_projection(
                    &loaded,
                    &stage,
                    Some(&last),
                    &mut Default::default(),
                )?;
                assert_eq!(unheld.len(), copy.iter().len(), "{source} {twin}");
                for (file, text) in files {
                    let held = fs::read_to_string(shared.join(file)).ok();
                    assert_eq!(held.as_deref(), Some(text), "{source} {twin} {file}");
                }
            }
        }
        Ok(())
    }

    /// `rbx bs` counts the instances of one name in the store, and `rbx tr` shows
    /// them as the files and the store make them.
    #[test]
    fn instances_of_one_name_have_the_order_of_their_store() -> Result<()> {
        use crate::tests::support::{settings_document, settings_instance, temp_dir};
        let shapes = [
            (
                r#""Shared":{"$path":"lib"}"#,
                "/Shared.renium",
                ["Shared", "Folder"],
            ),
            (r#""$path":"lib""#, ".renium", ["ReplicatedStorage"; 2]),
        ];
        let own = r#"{"name":"Lib","tree":{"$path":"main.luau"}}"#;
        let kinds: [&[_]; 3] = [
            &[("X.luau", "X")],
            &[("init.luau", "Lib"), ("X.luau", "X")],
            &[("default.project.json", own), ("main.luau", "Lib")],
        ];
        let held: [&[_]; 4] = [
            &[],
            &["Script", "Folder"],
            &["Folder", "Script"],
            &["Folder"],
        ];
        for ((tree, store, [name, class]), kind, held) in shapes.iter().flat_map(|shape| {
            let held = held.iter().map(move |held| (shape, held));
            held.flat_map(|(shape, held)| kinds.iter().map(move |kind| (shape, kind, held)))
        }) {
            let root = temp_dir("order-of-store");
            fs::create_dir_all(root.join("lib/Lib"))?;
            fs::create_dir_all(root.join("lib/Lib-a"))?;
            fs::create_dir_all(root.join("instances/ReplicatedStorage"))?;
            let project = format!(
                r#"{{"name":"x","tree":{{"$className":"DataModel","ReplicatedStorage":{{{tree}}}}}}}"#
            );
            fs::write(root.join("default.project.json"), project)?;
            for file in [
                "Lib.luau",
                "Lib.server.luau",
                "Lib.client.luau",
                "Lib-a/A.luau",
                "Lib b.luau",
            ] {
                fs::write(root.join("lib").join(file), "return 1")?;
            }
            for (file, text) in *kind {
                fs::write(root.join("lib/Lib").join(file), text)?;
            }
            let store = root.join(format!("instances/ReplicatedStorage{store}"));
            let mut rows = vec![settings_instance("s", *name, *class, None)];
            for class in *held {
                rows.push(settings_instance(*class, "Lib", *class, Some(0)));
                if *class == "Folder" {
                    let (file, _) = kind[kind.len() - 1];
                    let (name, above) = (file.trim_end_matches(".luau"), Some(rows.len() - 1));
                    rows.push(settings_instance("below", name, "ModuleScript", above));
                }
            }
            settings_document(rows).write_file(&store)?;
            let loaded = load_project(None, Some(&root))?;
            let of_name = |store: &Path| {
                let rows = SettingsBytecode::read_file(store)?.instances;
                let rows = rows.into_iter().filter(|row| row.name == "Lib");
                let rows = rows.map(|row| (row.settings_id, row.class_name));
                Ok::<_, anyhow::Error>(rows.unzip::<_, _, Vec<_>, Vec<_>>())
            };
            let shown = || {
                let stage = stage_project(&loaded)?;
                of_name(&service_settings_path(
                    &stage.root().join("ReplicatedStorage"),
                ))
            };
            let before = shown()?.1;
            crate::bytecode::take_in_script_files(&store)?;
            let (ids, classes) = shown()?;
            assert_eq!(ids.len(), 4, "{tree} {kind:?} {held:?}");
            assert_eq!(ids, of_name(&store)?.0, "{tree} {kind:?} {held:?}");
            if held.is_empty() {
                // As Rojo builds them.
                let own = ["Folder", "ModuleScript"][usize::from(kind.len() > 1)];
                let wanted = [own, "LocalScript", "ModuleScript", "Script"];
                assert_eq!(classes, wanted, "{tree} {kind:?}");
            }
            // A service without other sources has its files only once it is read.
            if before.len() == classes.len() {
                assert_eq!(classes, before, "{tree} {kind:?} {held:?}");
            }
        }
        Ok(())
    }

    /// Studio has one script for a project in a folder, and the store of the folder
    /// around it a row for the project and one for its file, once an edit wrote it.
    #[test]
    fn a_store_keeps_the_rows_of_a_project_in_its_folder() -> Result<()> {
        use crate::tests::support::{settings_document, settings_instance, temp_dir};
        let root = temp_dir("rows-of-projects");
        let project = r#"{"name":"x","tree":{"$className":"DataModel","ReplicatedStorage":{"Shared":{"$path":"lib"}}}}"#;
        let own = r#"{"name":"N","tree":{"$path":"main.luau","$attributes":{"Given":1}}}"#;
        for folder in ["lib/N", "instances/ReplicatedStorage"] {
            fs::create_dir_all(root.join(folder))?;
        }
        for (file, text) in [
            ("default.project.json", project),
            ("lib/A.luau", "A"),
            ("lib/N/default.project.json", own),
            ("lib/N/main.luau", "N"),
            ("lib/N.luau", "Beside"),
        ] {
            fs::write(root.join(file), text)?;
        }
        let store = root.join("instances/ReplicatedStorage/Shared.renium");
        let mut held = settings_document(vec![
            settings_instance("s", "Shared", "Folder", None),
            settings_instance("a", "A", "ModuleScript", Some(0)),
            settings_instance("n", "N", "Folder", Some(0)),
            settings_instance("m", "main", "ModuleScript", Some(2)),
            settings_instance("b", "N", "ModuleScript", Some(0)),
        ]);
        for name in ["Stays", "Changes", "Goes"] {
            (held.instances[2].attributes).insert(name.to_string(), json!(1));
        }
        held.write_file(&store)?;
        let loaded = load_project(None, Some(&root))?;
        let stage = stage_project(&loaded)?.dated();
        let staged = service_settings_path(&stage.root().join("ReplicatedStorage"));
        let mut document = SettingsBytecode::read_file(&staged)?;
        let row = document.instances.iter_mut().find(|row| row.name == "N");
        let row = row.context("No N")?;
        (row.properties).insert("Tags".to_string(), json!(["New"]));
        let attributes = &mut row.attributes;
        assert_eq!(attributes.len(), 4);
        attributes.remove("Goes");
        for name in ["Changes", "New"] {
            attributes.insert(name.to_string(), json!(2));
        }
        document.write_file(&staged)?;
        syncback_project_projection(&loaded, &stage, None, &mut Default::default())?;
        let held = SettingsBytecode::read_file(&store)?.instances;
        let row = |name: &str| held.iter().find(|row| row.name == name);
        let row = |name: &str| row(name).with_context(|| format!("No row of {name}"));
        let wanted = json!({"Stays": 1, "Changes": 2, "New": 2});
        assert_eq!(json!(row("N")?.attributes), wanted);
        assert_eq!(json!(row("N")?.properties), json!({"Tags": ["New"]}));
        assert_eq!(row("N")?.class_name, "Folder");
        let above = row("main")?.parent_index.context("No parent")?;
        assert_eq!(held[above].name, "N");
        // The script beside it stays the second of the name, as in Studio.
        let beside = held.iter().filter(|row| row.name == "N").nth(1);
        assert_eq!(beside.context("No other N")?.settings_id, "b");
        assert_eq!(held.len(), 5);
        assert_eq!(fs::read_to_string(root.join("lib/N/main.luau"))?, "N");

        // A store that Studio makes anew says which of the two is the first.
        fs::remove_file(&store)?;
        let stage = stage_project(&loaded)?.dated();
        let staged = service_settings_path(&stage.root().join("ReplicatedStorage"));
        let mut document = SettingsBytecode::read_file(&staged)?;
        let row = document.instances.iter_mut().find(|row| row.name == "A");
        (row.context("No A")?.attributes).insert("New".to_string(), json!(1));
        document.write_file(&staged)?;
        syncback_project_projection(&loaded, &stage, None, &mut Default::default())?;
        let held = SettingsBytecode::read_file(&store)?.instances;
        let held = held.iter().filter(|row| row.name == "N");
        let classes = held.map(|row| row.class_name.as_str()).collect::<Vec<_>>();
        assert_eq!(classes, ["Folder", "ModuleScript"]);

        // That row goes with the project.
        fs::remove_dir_all(root.join("lib/N"))?;
        crate::bytecode::take_in_script_files(&store)?;
        let held = SettingsBytecode::read_file(&store)?.instances;
        let held = held.iter().map(|row| (&*row.name, &*row.class_name));
        let wanted = [
            ("Shared", "Folder"),
            ("A", "ModuleScript"),
            ("N", "ModuleScript"),
        ];
        assert_eq!(held.collect::<Vec<_>>(), wanted);
        Ok(())
    }

    /// The first edit after files of one name came gives each a row, and what is in
    /// the folder stands below the folder's.
    #[test]
    fn new_files_of_one_name_have_a_row_each() -> Result<()> {
        use crate::tests::support::{settings_document, settings_instance, temp_dir};
        let project = r#"{"name":"x","tree":{"$className":"DataModel","ReplicatedStorage":{"Shared":{"$path":"lib"}}}}"#;
        for (is_held, below) in [(false, &[][..]), (false, &["zed"]), (true, &["zed"])] {
            let root = temp_dir("rows-of-new-files");
            for folder in ["lib/P", "instances/ReplicatedStorage"] {
                fs::create_dir_all(root.join(folder))?;
            }
            fs::write(root.join("default.project.json"), project)?;
            for file in ["../P", "init"].iter().chain(below) {
                fs::write(root.join(format!("lib/P/{file}.luau")), "return 1")?;
            }
            let store = root.join("instances/ReplicatedStorage/Shared.renium");
            let mut held = vec![settings_instance("s", "Shared", "Folder", None)];
            if is_held {
                held.push(settings_instance("p", "P", "ModuleScript", Some(0)));
            }
            settings_document(held).write_file(&store)?;
            load_project(None, Some(&root))?;
            crate::bytecode::take_in_script_files(&store)?;
            let rows = SettingsBytecode::read_file(&store)?.instances;
            let named = rows
                .iter()
                .filter(|row| row.name == "P")
                .collect::<Vec<_>>();
            let classes = named.iter().map(|row| &*row.class_name).collect::<Vec<_>>();
            assert_eq!(classes, ["ModuleScript"; 2], "{is_held} {below:?}");
            assert_eq!(rows.len(), 3 + below.len(), "{is_held} {below:?}");
            if let Some(zed) = rows.iter().find(|row| row.name == "zed") {
                let above = &rows[zed.parent_index.context("No parent")?];
                let folders = named[usize::from(is_held)];
                assert_eq!(above.settings_id, folders.settings_id, "{is_held}");
            }
        }
        Ok(())
    }

    #[test]
    fn a_staged_service_goes_back_into_the_files_once_it_is_written_into() -> Result<()> {
        use crate::tests::support::{settings_document, settings_instance, temp_dir};
        let root = temp_dir("dated-stage");
        let project = r#"{"schemaVersion":1,"sourceRoot":"src","mounts":[{"source":"lib","target":"ReplicatedStorage.Lib"}]}"#;
        let scripts = ["lib/Kit.luau", "src/ServerStorage/F.luau"].map(|file| root.join(file));
        for folder in ["lib", "src/ServerStorage", "instances"] {
            fs::create_dir_all(root.join(folder))?;
        }
        fs::write(root.join(PROJECT_FILE_NAME), project)?;
        settings_document(vec![
            settings_instance("ss", "ServerStorage", "ServerStorage", None),
            settings_instance("f", "F", "ModuleScript", Some(0)),
        ])
        .write_file(&root.join("instances/ServerStorage.renium"))?;
        let write = |text: &str| scripts.iter().try_for_each(|file| fs::write(file, text));
        let hold = |text: &str| {
            let held = scripts.iter().map(|file| fs::read_to_string(file).unwrap());
            assert_eq!(held.collect::<Vec<_>>(), [text, text]);
        };
        write("return 0")?;
        let loaded = load_project(None, Some(&root))?;
        let back = |stage: &ProjectionStage| {
            syncback_project_projection(&loaded, stage, None, &mut Default::default())
        };
        // No store holds the instances of the mapped files yet.
        let stage = stage_project(&loaded)?.dated();
        assert!(!stage.adopted().is_empty() && stage.stands("ReplicatedStorage")?);
        back(&stage)?;

        let stage = stage_project(&loaded)?.dated();
        assert!(stage.adopted().is_empty());
        write("return 1")?;
        back(&stage)?;
        hold("return 1");

        let stage = stage_project(&loaded)?.dated();
        for script in ["ReplicatedStorage/Lib/Kit.luau", "ServerStorage/F.luau"] {
            let service = script.split_once('/').context("a script has a service")?.0;
            assert!(stage.stands(service)?, "{service}");
            fs::write(stage.root().join(script), "return 2")?;
            assert!(!stage.stands(service)?, "{service}");
        }
        back(&stage)?;
        hold("return 2");
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn a_service_is_made_without_what_is_left_out() -> Result<()> {
        let root = crate::tests::support::temp_dir("left-out");
        for folder in ["one", "two", "three"] {
            fs::create_dir(root.join(folder))?;
        }
        let service = "ReplicatedStorage";
        let tree = json!({ service: { "Two": { "$path": "two" }, "Three": { "$path": "three" } } });
        let mounts = json!([{ "source": "one", "target": "ReplicatedStorage.One" }]);
        let project = json!({ "schemaVersion": 1, "tree": tree, "mounts": mounts });
        fs::write(root.join(PROJECT_FILE_NAME), project.to_string())?;
        for (without, kept) in [
            (&[][..], &["One", "Three", "Two"][..]),
            (&["one"], &["Three", "Two"]),
            (&["two"], &["One", "Three"]),
        ] {
            let without = without.iter().map(PathBuf::from).collect::<Vec<_>>();
            let made = composed_services(&root, &[service.to_string()], &without)?;
            let rows = made[service].instances[1..].iter();
            let names = rows.map(|row| &*row.name).collect::<BTreeSet<_>>();
            assert_eq!(names.into_iter().collect::<Vec<_>>(), kept);
        }
        Ok(())
    }

    /// Each shared thread waits for files that only another one can copy.
    #[test]
    fn a_project_is_composed_on_all_shared_threads_at_once() -> Result<()> {
        let root = crate::tests::support::temp_dir("shared-threads");
        fs::write(
            root.join(PROJECT_FILE_NAME),
            r#"{"schemaVersion":1,"sourceRoot":"src","mounts":[{"source":"lib","target":"ReplicatedStorage.Lib"},{"source":"lib","target":"ServerStorage.Lib","ownership":"read-only"}]}"#,
        )?;
        let scripts = ["src/ServerStorage/Own", "lib/One", "lib/Two", "lib/Three"];
        for script in scripts.map(|script| root.join(script).with_extension("luau")) {
            fs::create_dir_all(script.parent().unwrap())?;
            fs::write(script, "return 1")?;
        }
        let loaded = load_project(None, Some(&root))?;
        let all = [
            "ReplicatedStorage/Lib/Three.luau",
            "ServerStorage/Lib/Three.luau",
            "ServerStorage/Own.luau",
        ];
        let composed = rayon::broadcast(|_| -> Result<_> {
            let stage = stage_project(&loaded)?;
            Ok(all.map(|script| stage.root().join(script).is_file()))
        });
        for held in composed {
            assert_eq!(held?, [true; 3]);
        }
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn a_project_with_several_places_gives_the_chosen_one() {
        let root = crate::tests::support::temp_dir("chosen-place");
        fs::write(root.join("renium.experience.json"), r#"{"gameId":123,"places":{"lobby":{"placeId":456,"root":"places/lobby"},"race":{"placeId":789,"root":"places/race"}}}"#).unwrap();
        for name in ["lobby", "race"] {
            let place = root.join("places").join(name);
            fs::create_dir_all(place.join("src")).unwrap();
            fs::write(
                place.join("renium.project.jsonc"),
                format!(r#"{{"schemaVersion":1,"name":"{name}","sourceRoot":"src"}}"#),
            )
            .unwrap();
        }
        let named = |start: &Path, selector: Option<&str>| {
            let path = try_resolve_project_path_for_place(None, Some(start), selector, None)
                .map_err(|error| format!("{error:#}"))?;
            Ok::<_, String>(path.map(|path| {
                load_project_schema(&path, convert_rojo_game)
                    .unwrap()
                    .name
                    .unwrap()
            }))
        };
        let race = root.join("places/race");
        for (start, selector) in [
            (&root, Some("race")),
            (&root, Some("789")),
            (&root, Some("123:789")),
            (&race, None),
            (&race.join("src"), None),
            (&race, Some("Saved.rbxl")),
        ] {
            assert_eq!(
                named(start, selector),
                Ok(Some("race".into())),
                "{selector:?}"
            );
        }
        for (selector, expected) in [
            (
                None,
                "Choose a place with --place <alias|placeId>: lobby (456), race (789)",
            ),
            (Some("Saved.rbxl"), "Choose a place with --place"),
            (Some("unknown"), "Place 'unknown' is not configured"),
        ] {
            let error = named(&root, selector).unwrap_err();
            assert!(error.contains(expected), "{error}");
            let error = try_resolve_project_path_for_place(Some(&root), None, selector, None);
            assert!(format!("{:#}", error.unwrap_err()).contains(expected));
        }
        let climbed = |named: Option<&Path>| {
            try_resolve_project_path_for_place(None, Some(&race.join("src")), None, named).unwrap()
        };
        assert_eq!(climbed(None), Some(race.join(PROJECT_FILE_NAME)));
        assert_eq!(climbed(Some(&race)), Some(race.join(PROJECT_FILE_NAME)));
        assert_eq!(climbed(Some(&race.join("src"))), None);
        let main = race.join("src/Main.luau");
        fs::write(&main, "").unwrap();
        let (in_race, in_lobby) = ("places/race/src/Main.luau", "places/lobby/src/Main.luau");
        for (start, paths, place) in [
            (&root, &[in_race][..], Some("race")),
            (&root, &["Main", in_race, in_race], Some("race")),
            (&root, &[in_race, in_lobby], None),
            (&root, &["places/race"], None),
            (&race, &[in_lobby], None),
        ] {
            let paths = paths.iter().map(ToString::to_string).collect::<Vec<_>>();
            assert_eq!(
                crate::place_around(start, &paths).as_deref(),
                place,
                "{paths:?}"
            );
        }
        for (given, path) in [
            ("src/Main.luau", "src/Main.luau"),
            (in_race, "src/Main.luau"),
            (main.to_str().unwrap(), "src/Main.luau"),
            ("places/race", ""),
            (in_lobby, in_lobby),
        ] {
            assert_eq!(project_path(&race, given), path);
        }
        use crate::project::experience::rbx_for;
        assert_eq!(rbx_for(&race), "rbx --place race");
        assert_eq!(rbx_for(&root), "rbx");
        let missing = race.join("src/missing");
        assert_eq!(
            try_resolve_project_path_for_place(None, Some(&missing), None, Some(&missing)).unwrap(),
            None
        );
        assert_eq!(
            config_scope_path(ConfigScope::Place, &race).unwrap(),
            canonical_path(&race).unwrap().join(".renium/config.json")
        );
        let shared = config_scope_path(ConfigScope::Place, &root).unwrap_err();
        assert!(
            shared
                .to_string()
                .ends_with("lobby (456), race (789), or use `--scope experience` for all of them")
        );
    }

    #[test]
    fn the_last_member_of_an_object_can_give_way_to_another() {
        for (text, wanted) in [
            (r#"{"a": 1, "b": 2}"#, r#"{"a": 1, "c": 3}"#),
            (
                "{\n  \"a\": 1, // one\n  \"b\": 2\n}\n",
                "{\n  \"a\": 1, // one\n  \"c\": 3\n}\n",
            ),
        ] {
            for (text, wanted) in [
                (text.to_string(), wanted.to_string()),
                (text.replace('\n', "\r\n"), wanted.replace('\n', "\r\n")),
            ] {
                let written = jsonc_holding(&text, &json!({"a": 1, "c": 3})).unwrap();
                assert_eq!(written, wanted);
            }
        }
    }

    #[test]
    fn jsonc_removes_comments_and_trailing_commas() {
        let value = parse_jsonc_value(
            r#"{
                // line
                "url": "https://example.com//x",
                "items": [1, 2,],
                /* block */
            }"#,
        )
        .unwrap();
        assert_eq!(value["url"], "https://example.com//x");
        assert_eq!(value["items"], json!([1, 2]));
    }

    /// A filter may have one condition alone, whichever it is, and none
    /// without any.
    #[test]
    fn each_condition_of_a_filter_holds_alone() {
        let of = |name: &str| BTreeSet::from([name.to_string()]);
        let (tags, attributes, properties) = (of("Door"), of("Price"), of("Color"));
        let candidate = FilterCandidate {
            id: "editor:1",
            path: "Workspace/Hall/Gate",
            name: "Gate",
            class: "Part",
            tags: &tags,
            attributes: &attributes,
            properties: &properties,
        };
        let held = |rule: Value| {
            let rule = serde_json::from_value::<FilterRule>(rule).unwrap();
            filter_matches(&rule, &candidate, FilterScope::Any).unwrap()
        };
        for (condition, its, other) in [
            ("glob", "Workspace/Hall/**", "Workspace/Yard/**"),
            ("name", "Gate", "Hall"),
            ("class", "Part", "BasePart"),
            ("isA", "BasePart", "Model"),
            ("tag", "Door", "Wall"),
            ("attribute", "Price", "Cost"),
            ("property", "Color", "Size"),
            ("id", "editor:1", "editor:2"),
        ] {
            assert!(held(json!({condition: its})), "{condition}");
            assert!(!held(json!({condition: other})), "{condition}");
        }
        assert!(!held(json!({})));
    }

    #[test]
    fn later_filter_rules_override_earlier_rules() {
        let tags = BTreeSet::new();
        let attrs = BTreeSet::new();
        let props = BTreeSet::new();
        let candidate = FilterCandidate {
            id: "editor:1",
            path: "Workspace/Keep/Part",
            name: "Part",
            class: "Part",
            tags: &tags,
            attributes: &attrs,
            properties: &props,
        };
        let rules = vec![
            FilterRule {
                action: FilterAction::Ignore,
                glob: Some("Workspace/**".to_string()),
                ..Default::default()
            },
            FilterRule {
                action: FilterAction::Include,
                glob: Some("Workspace/Keep/**".to_string()),
                ..Default::default()
            },
        ];
        assert!(
            filter_allows_scope(
                &rules,
                FilterDirection::StudioToFiles,
                &candidate,
                FilterScope::Any
            )
            .unwrap()
        );
    }

    /// The editor reads the same files and refuses a key it does not know.
    #[test]
    fn the_editor_extension_knows_every_setting() {
        let extension = crate::tests::support::source_dir().join("../renium-vscode-extension");
        let source = fs::read_to_string(extension.join("src/sharedConfig.ts")).unwrap();
        let keys = CONFIG_SETTING_SPECS.iter().map(|setting| setting.key);
        let unknown = keys.filter(|key| !source.contains(&format!("\"{key}\"")));
        assert_eq!(unknown.collect::<Vec<_>>(), Vec::<&str>::new());
        let of_user = (source.lines()).find(|line| line.starts_with("const USER_CONFIG_KEYS"));
        let missing =
            (USER_SETTINGS.iter()).filter(|key| !of_user.unwrap().contains(&format!("\"{key}\"")));
        assert_eq!(missing.collect::<Vec<_>>(), Vec::<&&str>::new());
    }

    #[test]
    fn a_filter_can_name_a_class_with_all_that_inherit_from_it() {
        let (tags, names) = (BTreeSet::new(), BTreeSet::new());
        let rule: FilterRule =
            serde_json::from_value(json!({"action": "ignore", "isA": "BasePart"})).unwrap();
        for (class, left_out) in [("Part", true), ("MeshPart", true), ("Model", false)] {
            let candidate = FilterCandidate {
                id: "editor:1",
                path: "Workspace/It",
                name: "It",
                class,
                tags: &tags,
                attributes: &names,
                properties: &names,
            };
            let rules = std::slice::from_ref(&rule);
            for direction in [
                FilterDirection::FilesToStudio,
                FilterDirection::StudioToFiles,
            ] {
                let goes = filter_allows_scope(rules, direction, &candidate, FilterScope::Any);
                assert_eq!(goes.unwrap(), !left_out, "{class}");
            }
        }
        let root = crate::tests::support::temp_dir("filter-is-a");
        fs::write(
            root.join("renium.project.jsonc"),
            r#"{"schemaVersion": 1, "filters": [{"action": "ignore", "isA": "BasePart"}]}"#,
        )
        .unwrap();
        let loaded = load_project(Some(&root), None).unwrap();
        validation::validate_project(&loaded).unwrap();
    }

    /// What `syncbackRules` name stays out of a pull, and goes to Studio.
    #[test]
    fn a_rojo_project_says_what_a_pull_leaves_alone() -> Result<()> {
        let root = crate::tests::support::temp_dir("syncback-rules");
        let project = json!({
            "name": "a",
            "tree": {"$className": "DataModel"},
            "syncbackRules": {
                "ignoreTrees": ["Workspace/Made [1]"],
                "ignoreProperties": {"BasePart": ["Color"]},
            },
        });
        fs::write(root.join("default.project.json"), project.to_string())?;
        let rules = load_project(Some(&root), None)?.project.filters;
        let (tags, names) = (BTreeSet::new(), BTreeSet::new());
        let goes = |path: &str, class: &str, property: Option<&str>, direction| {
            let candidate = FilterCandidate {
                id: "editor:1",
                path,
                name: path.rsplit('/').next().unwrap(),
                class,
                tags: &tags,
                attributes: &names,
                properties: &names,
            };
            let scope = property.map_or(FilterScope::Instance, FilterScope::Property);
            filter_allows_scope(&rules, direction, &candidate, scope)
        };
        for (path, class, property, pulled) in [
            ("Workspace/Made [1]", "Folder", None, false),
            ("Workspace/Made [1]/In/Deep", "Part", None, false),
            ("Workspace/Made 1", "Folder", None, true),
            ("Workspace/Wall", "MeshPart", Some("Color"), false),
            ("Workspace/Wall", "MeshPart", Some("Size"), true),
            ("Workspace/Wall", "MeshPart", None, true),
            ("Workspace/Lamp", "PointLight", Some("Color"), true),
        ] {
            let to_files = goes(path, class, property, FilterDirection::StudioToFiles)?;
            assert_eq!(to_files, pulled, "{path} {class} {property:?}");
            assert!(goes(path, class, property, FilterDirection::FilesToStudio)?);
        }
        Ok(())
    }

    /// What a filter keeps in Studio stays out of every file that says values:
    /// model, metadata and project files, and the stores.
    #[test]
    fn a_pull_filter_holds_for_files_beside_the_stores() -> Result<()> {
        use crate::tests::support::temp_dir;
        let root = temp_dir("filters-beside-stores");
        fs::create_dir_all(root.join("kit"))?;
        let project = json!({
            "name": "a",
            "tree": {
                "$className": "DataModel",
                "ReplicatedStorage": {"Kit": {"$path": "kit"}},
                "Workspace": {"Pad": {
                    "$className": "Part",
                    "$properties": {"Transparency": 0.5, "Reflectance": 0.25},
                }},
            },
            "syncbackRules": {
                "ignoreTrees": [
                    "ReplicatedStorage/Kit/Lamp/Scratch",
                    "ReplicatedStorage/Kit/Kept",
                    "ReplicatedStorage/Kit/Own",
                ],
                "ignoreProperties": {
                    "Light": ["Color", "Range"],
                    "BasePart": ["Transparency"],
                    "ModuleScript": ["Tags"],
                },
            },
        });
        for (file, text) in [
            ("default.project.json", project.to_string()),
            (
                "kit/Lamp.model.json",
                r#"{"ClassName":"PointLight","Properties":{"Brightness":3,"Range":5}}"#.into(),
            ),
            ("kit/Tool.luau", "return 1".into()),
            ("kit/Kept.luau", "return 2".into()),
            ("kit/Own.luau", "return 3".into()),
            (
                "kit/Tool.meta.json",
                r#"{"properties":{"Tags":["Sharp"]},"attributes":{"Level":1}}"#.into(),
            ),
        ] {
            fs::write(root.join(file), text)?;
        }
        let loaded = load_project(None, Some(&root))?;
        let stage = stage_project(&loaded)?.dated();
        let change = |service: &str, change: &dyn Fn(&mut SettingsBytecode)| -> Result<()> {
            let staged = service_settings_path(&stage.root().join(service));
            let mut document = SettingsBytecode::read_file(&staged)?;
            change(&mut document);
            document.write_file(&staged)
        };
        change("ReplicatedStorage", &|document| {
            let lamp = (document.instances.iter()).position(|row| row.name == "Lamp");
            let scratch =
                crate::tests::support::settings_instance("new", "Scratch", "Folder", lamp);
            for row in &mut document.instances {
                let (values, attributes) = match row.name.as_str() {
                    "Lamp" => (
                        json!({"Brightness": 7, "Range": 9, "Color": [1, 0, 0]}),
                        json!({}),
                    ),
                    "Tool" => (json!({"Tags": ["Blunt"]}), json!({"Level": 2})),
                    _ => continue,
                };
                (row.properties).extend(values.as_object().unwrap().clone());
                (row.attributes).extend(attributes.as_object().unwrap().clone());
            }
            document.instances.push(scratch);
            let kept = (document.instances.iter()).position(|row| row.name == "Kept");
            assert_eq!(kept.unwrap(), 2);
            document.instances.remove(2);
            for row in &mut document.instances {
                row.parent_index = row
                    .parent_index
                    .map(|parent| parent - usize::from(parent > 2));
            }
        })?;
        let staged = stage.root().join("ReplicatedStorage/Kit");
        // A new instance refers to one that stays in Studio.
        change("ReplicatedStorage", &|document| {
            let at = |name| (document.instances.iter()).position(|row| row.name == name);
            let (kit, scratch) = (at("Kit"), at("Scratch").unwrap());
            let mut points =
                crate::tests::support::settings_instance("new:2", "Points", "ObjectValue", kit);
            let scratch = json!({"_type": "Ref", "instanceIndex": scratch + 1});
            points.properties.insert("Value".into(), scratch);
            document.instances.push(points);
        })?;
        fs::remove_file(staged.join("Kept.luau"))?;
        for script in ["Own", "Tool"] {
            fs::write(
                staged.join(script).with_extension("luau"),
                "return 'of Studio'",
            )?;
        }
        change("Workspace", &|document| {
            let pad = document.instances.iter_mut().find(|row| row.name == "Pad");
            let values = json!({"Transparency": 0.75, "Reflectance": 0.75});
            (pad.unwrap().properties).extend(values.as_object().unwrap().clone());
        })?;
        syncback_project_projection(&loaded, &stage, None, &mut Default::default())?;

        let read = |file: &str| read_jsonc(&root.join(file));
        let lamp = json!({"ClassName": "PointLight", "Properties": {"Brightness": 7, "Range": 5}});
        assert_eq!(read("kit/Lamp.model.json")?, lamp);
        let tool = json!({"properties": {"Tags": ["Sharp"]}, "attributes": {"Level": 2}});
        assert_eq!(read("kit/Tool.meta.json")?, tool);
        for (script, text) in [
            ("Kept", "return 2"),
            ("Own", "return 3"),
            ("Tool", "return 'of Studio'"),
        ] {
            let file = root.join("kit").join(script).with_extension("luau");
            assert_eq!(
                fs::read_to_string(file).ok().as_deref(),
                Some(text),
                "{script}"
            );
        }
        let pad = &read("default.project.json")?["tree"]["Workspace"]["Pad"]["$properties"];
        assert_eq!(*pad, json!({"Transparency": 0.5, "Reflectance": 0.75}));
        for store in crate::project::storage::store_files(&root)? {
            for row in SettingsBytecode::read_file(&store)?.instances {
                assert_ne!(row.name, "Scratch");
                assert!(!row.properties.contains_key("Color"), "{}", store.display());
            }
        }
        let again = stage_project(&load_project(None, Some(&root))?)?;
        let again = service_settings_path(&again.root().join("ReplicatedStorage"));
        let again = SettingsBytecode::read_file(&again)?.instances;
        let points = again.iter().find(|row| row.name == "Points").unwrap();
        let way = json!(["ReplicatedStorage", "Kit", "Lamp", "Scratch"]);
        assert_eq!(points.properties["Value"]["pathSegments"], way);
        Ok(())
    }

    /// A build of adapters that fails leaves every file as it was, and one
    /// that is gone takes its module along unless somebody wrote in it.
    #[test]
    fn a_failed_adapter_build_changes_nothing_and_a_removed_one_goes() -> Result<()> {
        let root = crate::tests::support::temp_dir("adapter-rollback");
        fs::create_dir_all(root.join("src/ReplicatedStorage"))?;
        let build = |names: &[&str], check: bool| {
            let adapters = (names.iter())
                .map(|name| {
                    json!({
                        "source": format!("{name}.json"),
                        "target": format!("ReplicatedStorage.{name}"),
                        "format": "json", "generated": true,
                    })
                })
                .collect::<Vec<_>>();
            let project = json!({"schemaVersion": 1, "adapters": adapters});
            fs::write(root.join("renium.project.jsonc"), project.to_string())?;
            build_adapters(&load_project(None, Some(&root))?, check)
        };
        let files = || {
            ["A", "B", "C"].map(|name| {
                let module = format!("src/ReplicatedStorage/{name}.luau");
                fs::read_to_string(root.join(module)).ok()
            })
        };
        let baseline = || fs::read(root.join(".renium/adapter-baseline.json")).ok();
        for name in ["A", "B", "C"] {
            fs::write(root.join(name).with_extension("json"), r#"{"k": 1}"#)?;
        }
        build(&["A", "B", "C"], false)?;
        let (built, known) = (files(), baseline());
        assert!(built.iter().flatten().count() == 3 && known.is_some());

        fs::write(root.join("A.json"), r#"{"k": 2}"#)?;
        fs::write(root.join("B.json"), "{")?;
        let failed = format!("{:#}", build(&["A", "B"], false).unwrap_err());
        assert!(failed.contains("B.json"), "{failed}");
        assert_eq!((files(), baseline()), (built, known));

        fs::write(root.join("src/ReplicatedStorage/B.luau"), "return 'mine'")?;
        let stale = format!("{:#}", build(&["A"], true).unwrap_err());
        assert!(
            stale.contains("C.luau") && !stale.contains("B.luau"),
            "{stale}"
        );
        build(&["A"], false)?;
        let [a, b, c] = files();
        assert!(a.is_some_and(|text| text.contains('2')));
        assert_eq!((b.as_deref(), c), (Some("return 'mine'"), None));
        build(&[], false)?;
        assert_eq!((&files()[0], baseline()), (&None, None));
        Ok(())
    }

    /// What Studio changed goes back into the file of a two-way adapter in the
    /// form the file has, a lost file comes back, and a change on both sides
    /// stops with the file as it is.
    #[test]
    fn a_two_way_adapter_writes_studio_edits_into_its_file() -> Result<()> {
        let lamps = r#"{"schemaVersion": 1, "instances": [
            {"id": "m:1", "name": "Row", "className": "Folder"},
            {"id": "m:2", "name": "Lamp", "className": "PointLight", "parentId": "m:1",
             "properties": {"Range": 5}, "tags": ["Lit"]}]}"#;
        let tree = r#"{"className": "Folder", "children": [
            {"name": "Lamp", "className": "PointLight", "properties": {"Range": 5}}]}"#;
        for (format, file, text, holds) in [
            (
                "csv",
                "words.csv",
                "Key,Source,es\nhi,Hello,Hola\n",
                "Buenas",
            ),
            ("model-json", "flat.model.json", lamps, "\"parentId\": "),
            ("model-json", "tree.model.json", tree, "\"children\": "),
        ] {
            let root = crate::tests::support::temp_dir("adapter-two-way");
            fs::create_dir_all(root.join("src/ReplicatedStorage"))?;
            let source = root.join(file);
            fs::write(&source, text)?;
            let project = json!({"schemaVersion": 1, "adapters": [{
                "source": file, "target": "ReplicatedStorage.Made",
                "format": format, "direction": "two-way",
            }]});
            fs::write(root.join("renium.project.jsonc"), project.to_string())?;
            let loaded = load_project(None, Some(&root))?;
            build_adapters(&loaded, false)?;
            let stage = stage_project(&loaded)?;
            let store = service_settings_path(&stage.root().join("ReplicatedStorage"));
            let edit = |range: f64, word: &str| -> Result<()> {
                let mut document = SettingsBytecode::read_file(&store)?;
                for instance in &mut document.instances {
                    if let Some(held) = instance.properties.get_mut("Range") {
                        *held = json!(range);
                    }
                    if let Some(Value::String(held)) = instance.properties.get_mut("Contents") {
                        *held = held.replace("Hola", word).replace("Buenas", word);
                    }
                }
                document.write_file(&store)
            };
            let take = || syncback_project_adapters_from_root(&loaded, stage.root(), false);
            let held = || fs::read_to_string(&source).unwrap_or_default();

            edit(7.5, "Buenas")?;
            take().with_context(|| file.to_string())?;
            let taken = held();
            assert!(taken.contains(holds), "{file}: {taken}");
            assert!(format == "csv" || taken.contains("7.5"), "{file}: {taken}");
            assert_eq!(take()?, 0, "{file}");
            let again = stage_project(&loaded)?;
            let again = service_settings_path(&again.root().join("ReplicatedStorage"));
            let values = |store: &Path| -> Result<Vec<_>> {
                let document = SettingsBytecode::read_file(store)?;
                let rows = document.instances.into_iter();
                Ok(rows
                    .map(|row| (row.name, row.class_name, row.properties))
                    .collect())
            };
            assert_eq!(values(&again)?, values(&store)?, "{file}");

            fs::remove_file(&source)?;
            take()?;
            assert_eq!(held(), taken, "{file}");
            let mine = taken.replace("7.5", "8.5").replace("Buenas", "Saludos");
            fs::write(&source, &mine)?;
            edit(9.0, "Hey")?;
            let both = format!("{:#}", take().unwrap_err());
            assert!(both.contains("both") && both.contains(file), "{both}");
            assert_eq!(held(), mine);
        }
        Ok(())
    }

    /// An edit in Studio goes into the mapped file its script came from. What
    /// is new there comes in none below an overlay, and in none where the
    /// project ignores what it does not know.
    #[test]
    fn overlays_and_unknown_instances_keep_to_their_files() -> Result<()> {
        use crate::tests::support::{settings_instance, temp_dir};
        let mount = |ownership: &str| {
            json!({"schemaVersion": 1, "mounts": [
                {"source": "kit", "target": "ReplicatedStorage.Kit", "ownership": ownership},
            ]})
        };
        let ignores = json!({"name": "a", "tree": {
            "$className": "DataModel",
            "ReplicatedStorage": {"Kit": {"$path": "kit", "$ignoreUnknownInstances": true}},
        }});
        for (name, file, project, new) in [
            (
                "exclusive",
                "renium.project.jsonc",
                mount("exclusive"),
                Some("new"),
            ),
            ("overlay", "renium.project.jsonc", mount("overlay"), None),
            ("unknown", "default.project.json", ignores, None),
        ] {
            let root = temp_dir(name);
            fs::create_dir_all(root.join("kit"))?;
            fs::write(root.join(file), project.to_string())?;
            fs::write(root.join("kit/A.luau"), "a")?;
            fs::write(root.join("kit/Same.luau"), "same")?;
            let loaded = load_project(None, Some(&root))?;
            let stage = stage_project(&loaded)?.dated();
            let staged = stage.root().join("ReplicatedStorage");
            let store = service_settings_path(&staged);
            let mut document = SettingsBytecode::read_file(&store)?;
            let kit = (document.instances.iter()).position(|row| row.name == "Kit");
            let added = settings_instance("new", "New", "ModuleScript", kit);
            document.instances.push(added);
            document.write_file(&store)?;
            fs::write(staged.join("Kit/A.luau"), "a of Studio")?;
            fs::write(staged.join("Kit/New.luau"), "new")?;
            syncback_project_projection(&loaded, &stage, None, &mut Default::default())?;
            for (file, text) in [
                ("kit/A.luau", Some("a of Studio")),
                ("kit/Same.luau", Some("same")),
                ("kit/New.luau", new),
            ] {
                let read = fs::read_to_string(root.join(file)).ok();
                assert_eq!(read.as_deref(), text, "{name}: {file}");
            }
        }
        Ok(())
    }

    #[test]
    fn an_overlay_of_a_project_inside_takes_edits_and_nothing_new() -> Result<()> {
        use crate::tests::support::{settings_instance, temp_dir};
        let root = temp_dir("overlay-inside");
        for (file, text) in [
            (
                "renium.project.jsonc",
                r#"{"schemaVersion": 1, "mounts": [{"source": "kit/renium.project.jsonc", "target": "ReplicatedStorage.Kit"}]}"#,
            ),
            (
                "kit/renium.project.jsonc",
                r#"{"schemaVersion": 1, "sourceRoot": "own", "mounts": [{"source": "more", "target": "More", "ownership": "overlay"},
                    {"source": "further", "target": "Further", "ownership": "overlay"}]}"#,
            ),
            ("kit/own/Own.luau", "own"),
            ("kit/more/A.luau", "a"),
            ("kit/further/B.luau", "b"),
        ] {
            let file = root.join(file);
            fs::create_dir_all(file.parent().unwrap())?;
            fs::write(file, text)?;
        }
        let loaded = load_project(None, Some(&root))?;
        let stage = stage_project(&loaded)?.dated();
        let staged = stage.root().join("ReplicatedStorage");
        let store = service_settings_path(&staged);
        let mut document = SettingsBytecode::read_file(&store)?;
        let more = (document.instances.iter()).position(|row| row.name == "More");
        let added = settings_instance("new", "New", "ModuleScript", more);
        document.instances.push(added);
        document.write_file(&store)?;
        fs::write(staged.join("Kit/More/A.luau"), "a of Studio")?;
        fs::write(staged.join("Kit/More/New.luau"), "new")?;
        fs::write(staged.join("Kit/Further/B.luau"), "b of Studio")?;
        syncback_project_projection(&loaded, &stage, None, &mut Default::default())?;
        assert_eq!(
            fs::read_to_string(root.join("kit/more/A.luau"))?,
            "a of Studio"
        );
        assert_eq!(
            fs::read_to_string(root.join("kit/further/B.luau"))?,
            "b of Studio"
        );
        assert_eq!(fs::read_to_string(root.join("kit/own/Own.luau"))?, "own");
        assert!(!root.join("kit/more/New.luau").exists());
        Ok(())
    }

    /// Each kind of project file can say which published places it is for, and
    /// what the one of Renium says goes before the Rojo project it goes by.
    #[test]
    fn a_project_goes_only_into_the_places_it_names() -> Result<()> {
        let root = crate::tests::support::temp_dir("places-named");
        let tree = json!({"$className": "DataModel"});
        let rojo =
            json!({"name": "a", "tree": tree, "servePlaceIds": [1, 2], "blockedPlaceIds": [2]});
        fs::write(root.join("default.project.json"), rojo.to_string())?;
        let refused = |own: Value| {
            fs::write(root.join("renium.project.jsonc"), own.to_string())?;
            let project = load_project(Some(&root), None)?.project;
            Ok::<_, anyhow::Error>([0, 1, 2, 3].map(|id| project.refuses_place(id).is_some()))
        };
        let goes_by = |more: Value| {
            let mut own = json!({"schemaVersion": 1, "rojoProject": "default.project.json"});
            own.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            own
        };
        assert_eq!(refused(goes_by(json!({})))?, [false, false, true, true]);
        let own = json!({"servePlaceIds": [3], "blockedPlaceIds": [1]});
        assert_eq!(refused(goes_by(own))?, [false, true, true, false]);
        let alone = json!({"schemaVersion": 1, "blockedPlaceIds": [3]});
        assert_eq!(refused(alone)?, [false, false, false, true]);
        Ok(())
    }

    #[test]
    fn settings_for_every_studio_are_validated_and_user_only() {
        for value in [
            json!({"studioAudioMode": "off"}),
            json!({"studioAudioMode": "auto"}),
            json!({"studioAudioMode": "mute"}),
            json!({"studioProgram": "renium"}),
            json!({"studioHeadlessTurns": true}),
            json!({"trustedProjects": ["/home/me/shared"]}),
            json!({"studioHeadlessProgram": "/opt/renium-engine/renium-headless"}),
        ] {
            validate_merged_config(&value).unwrap();
            validate_scope(ConfigScope::User, &value).unwrap();
            let key = value.as_object().unwrap().keys().next().unwrap();
            assert!(scope_of(None, key) == ConfigScope::User);
            for scope in [
                ConfigScope::Place,
                ConfigScope::Workspace,
                ConfigScope::Experience,
            ] {
                assert!(validate_scope(scope, &value).is_err());
            }
        }
        assert!(scope_of(None, "studioHeadless") == ConfigScope::Place);
        let home = crate::tests::support::temp_dir("profile-config");
        let own = home.join(".renium").join("config.json");
        assert!(is_user_file(&own, &place_config_path(&home, None)));
        assert!(!is_user_file(
            &own,
            &place_config_path(&home.join("game"), None)
        ));
        let own = home.join("renium").join("config.json");
        assert!(!is_user_file(&own, &place_config_path(&home, None)));
        assert!(validate_merged_config(&json!({"studioAudioMode": true})).is_err());
        assert!(validate_merged_config(&json!({"studioAudioMode": "status"})).is_err());
    }

    #[test]
    fn a_setting_is_read_in_the_form_it_is_printed_in() {
        let services = json!(["Workspace", "Lighting"]);
        for (key, text, value) in [
            ("yes", "true", Ok(json!(true))),
            ("yes", "maybe", Err("yes takes true or false")),
            ("outputMode", "json", Ok(json!("json"))),
            ("outputMode", "\"json\"", Ok(json!("json"))),
            ("outputMode", "xml", Err("one of text, json, pretty")),
            ("liveSync.changesThreshold", "1.5", Err("a whole number")),
            ("place", "123", Ok(json!("123"))),
            ("services", "Workspace,Lighting", Ok(services.clone())),
            ("services", "[Workspace, Lighting]", Ok(services.clone())),
            ("services", r#"["Workspace","Lighting"]"#, Ok(services)),
            (
                "services",
                "Workspace,Lightning",
                Err("the closest is Lighting"),
            ),
            (
                "changesThreshold",
                "5",
                Err("mean liveSync.changesThreshold?"),
            ),
            ("outputmod", "json", Err("or outputMode?")),
            ("zzzz", "1", Err("`rbx cfg list` prints")),
        ] {
            let read = config_setting(key).and_then(|setting| setting.parse(text));
            match (read, value) {
                (Ok(read), Ok(value)) => assert_eq!(read, value, "{key}={text}"),
                (Err(error), Err(says)) => {
                    assert!(error.to_string().contains(says), "{key}={text}: {error}");
                }
                (read, _) => panic!("{key}={text}: {read:?}"),
            }
        }
    }

    #[test]
    fn portable_relative_paths_allow_current_directory_but_not_escape_or_bad_names() {
        for path in [".", "./src", "src/server", "src/./client"] {
            assert!(
                validate_relative_portable_path(Path::new(path), "srcDir").is_ok(),
                "{path}"
            );
        }
        for path in [
            "",
            "..",
            "src/../outside",
            "src/trailing.",
            "src/CON",
            "src/file?",
        ] {
            assert!(
                validate_relative_portable_path(Path::new(path), "srcDir").is_err(),
                "{path}"
            );
        }
    }

    /// Of a project whose stores hold all, also what went goes from the copy without the
    /// service being composed again.
    #[test]
    fn a_kept_copy_of_a_mapped_folder_follows_what_came_and_went() -> Result<()> {
        let root = crate::tests::support::temp_dir("followed-mapped-copy");
        fs::create_dir_all(root.join("lib/Kit"))?;
        fs::create_dir_all(root.join("src"))?;
        let project = r#"{"schemaVersion":1,"sourceRoot":"src","mounts":[{"source":"lib","target":"ReplicatedStorage.Lib"}]}"#;
        fs::write(root.join("renium.project.jsonc"), project)?;
        for file in ["Old.luau", "Kit/Main.luau"] {
            fs::write(root.join("lib").join(file), "return 1")?;
        }
        let (service, mapped) = ("ReplicatedStorage.renium", "ReplicatedStorage/Lib.renium");
        for store in [service, mapped].map(|store| root.join("instances").join(store)) {
            fs::create_dir_all(store.parent().unwrap())?;
            let rows = crate::bytecode::add_batch::new_store_document(&store, "")?;
            crate::bytecode::write_store(&store, &rows)?;
        }
        crate::bytecode::take_in_script_files(&root.join("instances").join(mapped))?;
        let loaded = load_project(None, Some(&root))?;
        let kept = || stage_pushed(&loaded, &root, || Ok(None));
        let first = kept()?.root().to_path_buf();
        let lib = root.join("lib");
        type Step<'a> = (&'a str, &'a dyn Fn() -> std::io::Result<()>);
        let steps: [Step<'_>; 3] = [
            ("new folder", &|| fs::create_dir(lib.join("Empty"))),
            ("removed", &|| fs::remove_file(lib.join("Old.luau"))),
            ("removed folder", &|| fs::remove_dir_all(lib.join("Kit"))),
        ];
        for (what, step) in steps {
            step()?;
            crate::system::listing::list_again();
            let stage = kept()?;
            assert_eq!(stage.root(), first, "{what}");
            assert_eq!(
                staged_files(&stage)?,
                staged_files(&stage_project(&loaded)?)?,
                "{what}"
            );
        }
        Ok(())
    }
}
