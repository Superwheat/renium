use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use rayon::prelude::*;
use rbx_dom_weak::types::VariantType as RbxVariantType;
use rbx_reflection::DataType as RbxDataType;
use serde::Deserialize;
use serde_json::{Map, Value, json};

pub(crate) mod add_batch;
pub(crate) mod answer;
pub(crate) mod assign;
mod described;
pub(crate) mod edit;
pub(crate) mod explorer;
mod ground;
pub(crate) mod missing;
pub(crate) mod query;
pub(crate) mod references;
pub(crate) mod search;
pub(crate) mod store_index;
pub(crate) mod target;
pub(crate) mod tree_text;
pub(crate) mod value_text;

use crate::app::mcp::checks::quoted;
use crate::app::output::{OutputMode, ReportedFailure, print_json_output};
use crate::automation::reconcile::history::{
    KeptFiles, begin_writes, end_writes, keep_files, record_published_files,
};
use crate::automation::reconcile::{InLine, locked_in_line};
use crate::automation::requires::{note_requires, placed_path};
use crate::automation::tools::{has_script_extension, script_named};
use crate::bytecode::answer::{EXAMPLES, Refusals, listed, listed_paths, unshared};
use crate::bytecode::assign::{Assigned, Edits};
use crate::bytecode::edit::{
    bytecode_service_name, collect_settings_subtree_preorder, reject_package_link_instance_mutation,
};
use crate::bytecode::explorer::{
    BytecodeNodeProjection, TextForm, insert_top_field, parse_requested_fields, path_of_names,
    text_form_prints_fields,
};
use crate::bytecode::query::parse_property_scope;
use crate::bytecode::search::{Counts, Field, FieldScope, Search, Searched, StoreInstance, Test};
use crate::bytecode::target::{
    Route, Shared, Start, Target, check_service, last_on_the_way, leading_service,
    place_read_target, place_store_target, place_store_words, place_text, place_words,
    split_number,
};
use crate::bytecode::tree_text::MatchLine;
use crate::cli::{
    BytecodeApplyPropertyBatchArgs, BytecodeFileArgs, BytecodeGetPropertyArgs,
    BytecodeInstanceSelectorArgs, BytecodeSetPropertyArgs, BytecodeSetSourceArgs,
    EditorMutationArgs, FIND_DEFAULT_FIELDS, FindArgs, HighLevelTargetArgs, INSPECT_DEFAULT_FIELDS,
    InspectArgs, ProjectSourceArgs, TREE_DEFAULT_FIELDS, TreeArgs, UiArgs,
};
use crate::cloud::assets::named::{Assets, note_settled};
use crate::editor::document::is_protected_engine_container;
use crate::editor::paths::{
    FileMove, ServiceScripts, StorePaths, StoreScripts, build_editor_instance_paths,
    build_editor_source_paths_by_index, in_other_form, is_folder_form, name_without_file_ending,
    script_file_names,
};
use crate::editor::sync::is_lua_source_class;
use crate::editor::types::EditorInstancePath;
use crate::project::commands::load_structural_project;
use crate::project::config;
use crate::project::layout::configured_project_layout;
use crate::project::package_links::{LinkEnforcement, build_loaded_package_enforcement};
use crate::rbx::decode::rbx_variant_to_settings_json;
use crate::rbx::encode::{
    rbx_logical_property_name, rbx_model_property_descriptor, rbx_property_descriptor,
};
use crate::rbx::given::{Reads, given, with_line_breaks};
use crate::rbx::model::{
    BytecodeModelImportRefs, canonicalize_settings_references_for_moves,
    source_structure_settings_document,
};
use crate::roblox::classes::newer_list;
use crate::roblox::services::{DEFAULT_SYNC_SERVICES, without_game};
use crate::settings::bytecode::blocks::RowReader;
use crate::settings::bytecode::property_edit::{
    RetainedPropertyColumns, decode_for_property_edit, read_for_property_edit,
    read_for_structural_edit,
};
use crate::settings::bytecode::{
    SettingsBytecode, SettingsBytecodeInstance, encode_settings_bytecode,
    stabilize_reference_objects,
};
use crate::settings::equivalence::legacy_property_migration;
use crate::settings::instance::{self as instance_api, PropertyScope};
use crate::settings::tree::{editor_service_root_index, settings_children_by_parent};
use crate::snapshot::export::{ExportProjectStage, is_store_path};
use crate::system::files::{
    PreparedFile, Recent, absolutize_under, canonical_path, case_folded_path_key, exact_path_key,
    is_gone, local_state_of, make_folder, path_key, reach, read_file_if_present, retry_denied,
    service_settings_path, set_path_readonly, validate_filesystem_instance_name,
    write_bytes_if_changed,
};
use crate::system::listing::{ListedOnce, Listing, is_folder, list_again, read_again};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BytecodePropertyBatchEntry {
    service: String,
    settings_id: Option<String>,
    #[serde(default)]
    class_name: String,
    path_segments: Vec<String>,
    #[serde(default)]
    path_ordinals: Vec<usize>,
    #[serde(default = "default_property_scope_name")]
    scope: String,
    property: String,
    value: Value,
}

/// One batch entry with its instance found and its property and value in
/// the form the store keeps them.
struct ResolvedBytecodePropertyBatchEntry {
    entry_index: usize,
    service: String,
    instance_index: usize,
    scope: PropertyScope,
    form: StoredPropertyForm,
    value: Value,
}

impl ResolvedBytecodePropertyBatchEntry {
    fn apply(&self, document: &mut SettingsBytecode) -> Result<()> {
        if let Some(instance) = document.instances.get_mut(self.instance_index) {
            self.form.settle(instance);
        }
        instance_api::set_instance_property(
            document,
            self.instance_index,
            &self.form.name,
            self.value.clone(),
            self.scope,
        )
    }
}

struct BytecodePropertyBatchDocument {
    settings_file: PathBuf,
    document: SettingsBytecode,
    settings_id_indices: HashMap<String, usize>,
    source_paths_before: Option<Vec<Option<PathBuf>>>,
    settings_changed: bool,
}

struct BytecodePropertyBatchResult {
    applied: usize,
    filtered: usize,
    changed_paths: Vec<PathBuf>,
    source_paths: Vec<(usize, PathBuf)>,
}

fn default_property_scope_name() -> String {
    "property".to_string()
}

fn property_affects_source_path(scope: PropertyScope, property: &str) -> bool {
    match scope {
        PropertyScope::Auto => ["name", "parent", "runcontext"]
            .iter()
            .any(|candidate| property.eq_ignore_ascii_case(candidate)),
        PropertyScope::Metadata => ["name", "parent"]
            .iter()
            .any(|candidate| property.eq_ignore_ascii_case(candidate)),
        PropertyScope::Property => property.eq_ignore_ascii_case("runcontext"),
        PropertyScope::Attribute => false,
    }
}

const NO_TARGET: &str = "Say which instance: SERVICE PATH or SERVICE.PATH";

fn parse_cli_value(
    name: &str,
    value_json: Option<&str>,
    value_str: Option<&str>,
    value_num: Option<f64>,
    value_bool: Option<bool>,
    value_null: bool,
) -> Result<Value> {
    let specified = value_json.is_some() as usize
        + value_str.is_some() as usize
        + value_num.is_some() as usize
        + value_bool.is_some() as usize
        + value_null as usize;
    if specified != 1 {
        bail!("Give {name} one value: `-p '{name}=VALUE'`, or --null to remove it");
    }
    if let Some(value_json) = value_json {
        if value_json == "-" {
            let piped = crate::app::context::read_stdin_to_string()?;
            return Ok(given(piped.trim()));
        }
        return Ok(given(value_json));
    }
    if let Some(value_str) = value_str {
        let text = match name.eq_ignore_ascii_case("Source") {
            true => value_str.to_string(),
            false => with_line_breaks(value_str),
        };
        return Ok(given(&json!(text).to_string()));
    }
    if let Some(value_num) = value_num {
        if !value_num.is_finite() {
            bail!("--num must be finite");
        }
        return Ok(json!(value_num));
    }
    if let Some(value_bool) = value_bool {
        return Ok(Value::Bool(value_bool));
    }
    Ok(Value::Null)
}

fn parse_cli_source_text(value_json: Option<&str>, value_str: Option<&str>) -> Result<String> {
    let specified = value_json.is_some() as usize + value_str.is_some() as usize;
    if specified != 1 {
        bail!("Provide exactly one source value: --value-json/--json or --str");
    }
    if let Some(value_json) = value_json {
        return serde_json::from_str(value_json)
            .with_context(|| format!("Invalid --value-json: {value_json}"));
    }
    Ok(value_str.unwrap_or_default().to_string())
}

/// Roblox takes an attribute name of 1 to 100 letters, digits, `_`, `.`, `-`
/// and `/` that does not start with `RBX`, which it keeps for its own
/// attributes. No push can set a value under another name, so an edit does
/// not store one. The attributes a store already holds are not checked.
pub(crate) fn ensure_settable_attribute_name(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("An attribute name cannot be empty");
    }
    if let Some(character) = name
        .chars()
        .find(|character| !character.is_ascii_alphanumeric() && !"_.-/".contains(*character))
    {
        bail!(
            "Attribute name {name:?} holds {character:?}; Roblox takes letters, digits, `_`, `.`, `-` and `/`"
        );
    }
    if name.starts_with("RBX") {
        bail!(
            "Attribute name {name:?} starts with RBX, which Roblox reserves for its own attributes"
        );
    }
    if name.len() > 100 {
        bail!(
            "An attribute name holds at most 100 characters, got {}",
            name.len()
        );
    }
    Ok(())
}

fn validate_auto_property_name(
    document: &SettingsBytecode,
    index: usize,
    property: &str,
    scope: PropertyScope,
) -> Result<()> {
    let instance = &document.instances[index];
    let stored =
        |names: &Map<String, Value>| names.keys().any(|name| name.eq_ignore_ascii_case(property));
    if scope != PropertyScope::Auto
        || matches!(property, "Name" | "Parent")
        || stored(&instance.properties)
        || stored(&instance.attributes)
    {
        return Ok(());
    }
    let database = rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
    let class_name = instance.class_name.as_str();
    let has = |database| {
        rbx_model_property_descriptor(database, class_name, property).is_some()
            || rbx_logical_property_name(database, class_name, property).is_some()
    };
    if has(database) || newer_list().is_some_and(has) {
        return Ok(());
    }
    Err(assign::unknown_property(class_name, property))
}

fn canonical_stored_property_name(
    document: &SettingsBytecode,
    index: usize,
    property: &str,
    scope: PropertyScope,
) -> Result<Option<String>> {
    if !matches!(scope, PropertyScope::Auto | PropertyScope::Property)
        || property.eq_ignore_ascii_case("source")
    {
        return Ok(None);
    }
    let instance = &document.instances[index];
    if instance.properties.contains_key(property)
        || (scope == PropertyScope::Auto && instance.attributes.contains_key(property))
    {
        return Ok(None);
    }
    if let Some(existing) = instance
        .properties
        .keys()
        .find(|name| name.eq_ignore_ascii_case(property))
        .or_else(|| {
            (scope == PropertyScope::Auto)
                .then(|| {
                    instance
                        .attributes
                        .keys()
                        .find(|name| name.eq_ignore_ascii_case(property))
                })
                .flatten()
        })
    {
        return Ok(Some(existing.clone()));
    }
    let database = rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
    let logical = rbx_logical_property_name(database, &instance.class_name, property);
    // Studio stores a migrated property under its successor's name (an
    // ImageButton's Image as ImageContent); a request by the old name reads it.
    if let Some((_, migration)) =
        legacy_property_migration(database, &instance.class_name, logical.unwrap_or(property))
        && let Some(saved) = migration
            .new_property_names()
            .iter()
            .find(|name| instance.properties.contains_key(**name))
    {
        return Ok(Some((*saved).to_string()));
    }
    Ok(logical.map(str::to_string).filter(|name| name != property))
}

/// A store as `f`, `tr`, `in`, `bg` and `bb` read it
/// (`SettingsBytecode::read_by_rows`): a store read by its rows gives each
/// Script its RunContext, which names its source file. It holds the scripts
/// that have files now, whatever tool made, renamed or removed those.
pub(crate) fn read_store(path: &Path) -> Result<(SettingsBytecode, Option<RowReader>)> {
    let (document, rows, _) = read_placed_store(path)?;
    Ok((document, rows))
}

/// A store as `read_store` reads it, with what its script files say.
type PlacedStore = (SettingsBytecode, Option<RowReader>, StoreScripts);

fn read_placed_store(path: &Path) -> Result<PlacedStore> {
    with_scripts_of_files(path, SettingsBytecode::read_by_rows(path)?)
}

/// `read_store` of a store that a structural edit may follow on, with what
/// that edit takes over (`keep_for_edit`) where the store holds the scripts
/// that have files now.
pub(crate) fn read_store_ahead(
    path: &Path,
) -> Result<(SettingsBytecode, Option<RetainedPropertyColumns>)> {
    let (document, stored) = with_script_contexts(read_for_structural_edit(path)?)?;
    Ok(match ServiceScripts::merged(path, &document)?.merged {
        Some(document) => (document, None),
        None => (document, Some(stored)),
    })
}

/// A store as it was read, with each script file that does not stand where
/// the store places it, and that place.
pub(crate) type StoreWithFiles = (SettingsBytecode, Option<RowReader>, Vec<FileMove>);

/// `read_store` for a command that answers for the whole store
/// (`SettingsBytecode::read_whole_by_rows`).
pub(crate) fn read_whole_store(path: &Path) -> Result<(SettingsBytecode, Option<RowReader>)> {
    let read = SettingsBytecode::read_whole_by_rows(path)?;
    let (document, rows, _) = with_scripts_of_files(path, read)?;
    Ok((document, rows))
}

fn with_scripts_of_files(
    path: &Path,
    read: (SettingsBytecode, Option<RowReader>),
) -> Result<PlacedStore> {
    let (document, rows) = with_run_contexts(read)?;
    let mut scripts = ServiceScripts::merged(path, &document)?;
    Ok(match scripts.merged.take() {
        Some(document) => (document, None, scripts),
        None => (document, rows, scripts),
    })
}

pub(crate) fn with_run_contexts(
    (mut document, rows): (SettingsBytecode, Option<RowReader>),
) -> Result<(SettingsBytecode, Option<RowReader>)> {
    if let Some(rows) = &rows {
        let scripts = (0..document.instances.len())
            .filter(|index| document.instances[*index].class_name == "Script")
            .collect::<Vec<_>>();
        rows.give(
            &mut document,
            &scripts,
            crate::editor::paths::SOURCE_PATH_CONTEXT_PROPERTY,
        )?;
    }
    Ok((document, rows))
}

/// `read_store`, or the whole decode of a store that decode refuses
/// (`blocks::damaged`), with the script files that stand elsewhere.
pub(crate) fn read_store_with_files(path: &Path) -> Result<StoreWithFiles> {
    pull_missing_service_store(path)?;
    if !path.exists() {
        return Err(missing_service_store_error(path));
    }
    let read = match crate::settings::bytecode::blocks::damaged(path) {
        true => (SettingsBytecode::read_file(path)?, None),
        false => SettingsBytecode::read_by_rows(path)?,
    };
    let (document, rows, scripts) = with_scripts_of_files(path, read)?;
    Ok((document, rows, scripts.moves))
}

/// The scripts and values of a store, decoded whole, as `read_store` gives
/// them.
fn read_decoded_store(path: &Path) -> Result<SettingsBytecode> {
    let document = SettingsBytecode::read_file(path)?;
    let merged = ServiceScripts::merged(path, &document)?.merged;
    Ok(merged.unwrap_or(document))
}

/// What the script files are to an edit of the store of their instances.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScriptFiles<'a> {
    /// The edit takes in what other tools did to them, then moves them along.
    TakenIn,
    /// They stand where the edit puts their instances, those listed here before
    /// it at the latest. An instance it removes may be in the store given for
    /// its id already, where the references to it lead then.
    Moved(&'a [PathBuf], &'a HashMap<String, PathBuf>),
}

/// A file `ScriptFiles::Moved` does not list that stands where the edit would
/// take its instance away. The edit wrote nothing.
#[derive(Debug)]
pub(crate) struct FileIsBack(pub(crate) PathBuf);

impl std::error::Error for FileIsBack {}

impl std::fmt::Display for FileIsBack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let path = self.0.display();
        write!(
            f,
            "{path} changed while the files were compared; retry the sync"
        )
    }
}

/// A store as a command that adds, removes or moves instances reads it
/// (`read_for_structural_edit`): a store read by its instances gives each
/// Script its RunContext, which names its source file.
pub(crate) fn read_store_for_structure(
    path: &Path,
    files: ScriptFiles,
) -> Result<(SettingsBytecode, RetainedPropertyColumns)> {
    let _span = crate::app::profile::span("store read by instances");
    let read = read_for_structural_edit(path)?;
    match files {
        ScriptFiles::TakenIn => read_store_for_edit(path, read),
        ScriptFiles::Moved(..) => with_script_contexts(read),
    }
}

/// `read`, a store read for an edit that holds its lock, with the scripts
/// that have files now (`read_store`), each file where the store places it.
/// The edit writes both.
fn read_store_for_edit(
    path: &Path,
    read: (SettingsBytecode, RetainedPropertyColumns),
) -> Result<(SettingsBytecode, RetainedPropertyColumns)> {
    let read = with_script_contexts(read)?;
    match placed_scripts(path, &read.0)? {
        Some(merged) => with_script_contexts(decode_for_property_edit(&encode_settings_bytecode(
            &merged,
        )?)?),
        None => Ok(read),
    }
}

/// `read` with the RunContext of each Script, which names its source file.
fn with_script_contexts(
    (mut document, mut stored): (SettingsBytecode, RetainedPropertyColumns),
) -> Result<(SettingsBytecode, RetainedPropertyColumns)> {
    let _span = crate::app::profile::span("script run contexts");
    let scripts = (0..document.instances.len())
        .filter(|index| document.instances[*index].class_name == "Script")
        .collect::<Vec<_>>();
    let context = crate::editor::paths::SOURCE_PATH_CONTEXT_PROPERTY;
    stored.give(&mut document, &scripts, context)?;
    Ok((document, stored))
}

/// The document of `ServiceScripts::merged`, with its script files moved to
/// where it places them.
fn placed_scripts(path: &Path, document: &SettingsBytecode) -> Result<Option<SettingsBytecode>> {
    let StoreScripts { merged, moves, .. } = ServiceScripts::merged(path, document)?;
    let Some(merged) = merged else {
        return Ok(None);
    };
    if !moves.is_empty() {
        let mut writes = BTreeMap::new();
        for (from, to) in &moves {
            let text =
                fs::read(from).with_context(|| format!("Failed to read {}", from.display()))?;
            writes.insert(to.clone(), text);
        }
        let from = moves.into_iter().map(|(from, _)| from);
        let removals = from.filter(|from| !writes.contains_key(from));
        apply_file_mutations(&writes, &removals.collect::<Vec<_>>())?;
    }
    let rows = |store: &SettingsBytecode| {
        let rows = store.instances.iter();
        rows.map(|row| (row.settings_id.clone(), row.class_name.clone()))
            .collect::<BTreeSet<_>>()
    };
    let (before, after) = (rows(document), rows(&merged));
    let taken_in = before.symmetric_difference(&after);
    crate::app::context::note_taken_in(taken_in.map(|(id, _)| id.clone()));
    Ok(Some(merged))
}

/// Writes the scripts that have files now into the store at `path`; whether
/// it lacked some or held others.
pub(crate) fn take_in_script_files(path: &Path) -> Result<bool> {
    let _lock = acquire_settings_file_lock(path)?;
    let (document, _) = with_run_contexts(SettingsBytecode::read_by_rows(path)?)?;
    let merged = placed_scripts(path, &document)?;
    if let Some(merged) = &merged {
        write_store(path, merged)?;
    }
    Ok(merged.is_some())
}

/// Gives the instances at `indices` their stored values where the store is
/// read by its rows; a store read whole holds them already.
pub(crate) fn fill_rows(
    document: &mut SettingsBytecode,
    rows: Option<&mut RowReader>,
    indices: &[usize],
) -> Result<()> {
    rows.map_or(Ok(()), |rows| rows.fill(document, indices))
}

/// Calls `visit` on the instances at `indices`, in rising order, until it
/// gives false. Where `reads` names the properties it reads and the store is
/// read by its rows, each instance holds its stored values of them while it
/// is visited, a block of them at a time.
pub(crate) fn visit_rows(
    document: &mut SettingsBytecode,
    rows: Option<&RowReader>,
    indices: &[usize],
    reads: Option<impl Fn(&str) -> bool + Sync>,
    mut visit: impl FnMut(&SettingsBytecode, usize) -> bool,
) -> Result<()> {
    match rows.zip(reads) {
        Some((rows, reads)) => rows.walk(document, indices, reads, visit),
        None => {
            for index in indices {
                if !visit(document, *index) {
                    break;
                }
            }
            Ok(())
        }
    }
}

struct HighLevelBytecodeContext {
    service: String,
    settings_file: PathBuf,
    document: SettingsBytecode,
    rows: Option<RowReader>,
    paths: StorePaths,
    /// The settings IDs of the source files of a project that is staged.
    canonical_settings_ids_by_index: Vec<Option<String>>,
    source_paths_by_index: Vec<Option<PathBuf>>,
    _projection: Option<config::ProjectionStage>,
}

/// Frees a store of a large place beside what follows the command.
impl Drop for HighLevelBytecodeContext {
    fn drop(&mut self) {
        let store = (
            std::mem::take(&mut self.document),
            self.rows.take(),
            std::mem::take(&mut self.paths),
            std::mem::take(&mut self.canonical_settings_ids_by_index),
            std::mem::take(&mut self.source_paths_by_index),
        );
        rayon::spawn(move || drop(store));
    }
}

impl HighLevelBytecodeContext {
    /// A store file as `resolve_bytecode_read_input` reads it.
    fn of_file(
        (settings_file, document, rows, service): (
            PathBuf,
            SettingsBytecode,
            Option<RowReader>,
            String,
        ),
    ) -> Self {
        let folder = crate::project::storage::source_directory(&settings_file);
        Self {
            source_paths_by_index: build_editor_source_paths_by_index(&document, &service, &folder),
            service,
            settings_file,
            document,
            rows,
            paths: StorePaths::default(),
            canonical_settings_ids_by_index: Vec::new(),
            _projection: None,
        }
    }

    fn instance(&self, index: usize) -> StoreInstance<'_> {
        StoreInstance::new(&self.document, index, &self.paths, None)
    }

    fn fill(&mut self, indices: &[usize]) -> Result<()> {
        fill_rows(&mut self.document, self.rows.as_mut(), indices)
    }

    /// The path of an instance as every command takes it.
    fn path(&self, index: usize) -> String {
        path_of_names(&self.paths.names(&self.document, index))
    }

    fn show_places(&mut self, indices: &[usize]) -> Result<()> {
        let children = self.paths.children(&self.document);
        let (document, rows) = (&mut self.document, self.rows.as_ref());
        edit::show_container_places(document, rows, children, indices)
    }

    /// Whether the instance at `index` has the property or attribute `name`,
    /// or the one that `name` is a part of.
    fn has_value(&mut self, index: usize, name: &str) -> Result<bool> {
        self.fill(&[index])?;
        let instance = &self.document.instances[index];
        let base = name.split('.').next().unwrap_or(name);
        let attribute = base.strip_prefix('@').unwrap_or(base);
        Ok(is_property(instance, base) || search::entry(&instance.attributes, attribute).is_some())
    }

    /// The last instance on the way down `path`, which leads to none, and the
    /// rest of the path where it names a property or an attribute of that
    /// instance. With `is_name` the rest came as a word of its own, which
    /// below a service is a property whether or not the class has it.
    fn value_at(&mut self, path: &str, is_name: bool) -> Result<Option<(usize, String)>> {
        let (owner, rest) = last_on_the_way(&self.document, path, false)?;
        let names = rest.names();
        let below_service = self.document.instances[owner].parent_index.is_some();
        let is_value = is_name && below_service && names.len() == 1
            || !names.is_empty() && self.has_value(owner, &names[0])?;
        Ok(is_value.then(|| (owner, names.join("."))))
    }

    /// Gives the instances at `indices` the values that `fields` show, and
    /// notes in each field whether one of them has it.
    fn fill_shown(&mut self, indices: &[usize], fields: &[Field]) -> Result<()> {
        self.fill(indices)?;
        if fields
            .iter()
            .any(|field| edit::place_name(field.base()).is_some())
        {
            self.show_places(indices)?;
        }
        for field in fields {
            let mut shown = indices.iter();
            shown.any(|index| field.value(&self.instance(*index)).is_some());
        }
        Ok(())
    }

    fn projection<'a>(
        &'a self,
        mode: OutputMode,
        fields: Option<&'a HashSet<String>>,
    ) -> BytecodeNodeProjection<'a> {
        BytecodeNodeProjection {
            document: &self.document,
            children_by_parent: self.paths.children(&self.document),
            paths: Some(&self.paths),
            canonical_settings_ids_by_index: &self.canonical_settings_ids_by_index,
            source_paths_by_index: &self.source_paths_by_index,
            mode,
            fields,
        }
    }
}

fn high_level_context(
    project_root: &Path,
    src_root: &Path,
    service: &str,
    pulls: bool,
) -> Result<HighLevelBytecodeContext> {
    validate_filesystem_instance_name(service, "service")?;
    let _listed = ListedOnce::begin();
    let (project_root, src_root) = configured_project_layout(project_root, src_root)?;
    let src_root = absolutize_under(&project_root, &src_root);
    let canonical_service_dir = src_root.join(service);
    let settings_file = service_settings_path(&canonical_service_dir);
    if pulls {
        pull_missing_service_store(&settings_file)?;
    }
    let project = config::try_load_project(None, Some(&project_root))?;
    let own_source =
        (project.as_ref()).map(|own| absolutize_under(&own.root, &own.project.source_root));
    let loaded = project.filter(|_| own_source.as_ref() == Some(&src_root));
    let staged = |loaded| config::stage_one_service(loaded, service);
    let projection = loaded.as_ref().map(staged).transpose()?;
    let service_dir = projection
        .as_ref()
        .map_or(canonical_service_dir, |stage| stage.root().join(service));
    let projected_settings = service_settings_path(&service_dir);
    let (document, rows, scripts) = if projected_settings.exists() {
        read_placed_store(&projected_settings)
            .with_context(|| format!("Failed to read {}", projected_settings.display()))?
    } else if let Some(loaded) = loaded.as_ref()
        && service_dir.is_dir()
    {
        let document = source_structure_settings_document(
            &service_dir,
            service,
            &config::project_script_naming(&loaded.project),
            &[],
        )?;
        (document, None, StoreScripts::default())
    } else if loaded.is_none() {
        let Some(own) = own_source else {
            return Err(config::no_project(Some(&project_root)));
        };
        bail!(
            "This project has its sources in {}, not in {}",
            own.display(),
            src_root.display()
        );
    } else {
        return Err(missing_service_store_error(&settings_file));
    };
    let paths = StorePaths::default();
    let canonical_settings_ids_by_index = projection.as_ref().map_or_else(Vec::new, |stage| {
        let ids = document.instances.iter().map(|instance| {
            let (_, settings_id) = stage.canonical_identity(service, &instance.settings_id)?;
            Some(settings_id.to_string())
        });
        ids.collect()
    });
    let places = scripts.places;
    let mut source_paths_by_index = places
        .and_then(|places| places.of(service, &service_dir))
        .unwrap_or_else(|| build_editor_source_paths_by_index(&document, service, &service_dir));
    if let (Some(loaded), Some(projection)) = (loaded.as_ref(), projection.as_ref()) {
        let listing = Listing::of(&src_root);
        let real_root = canonical_path(&src_root).unwrap_or_else(|_| src_root.clone());
        let mut sources = config::StagedSources::of(loaded)?;
        for source in &mut source_paths_by_index {
            let staged = source.take();
            let staged = staged
                .as_ref()
                .map(|path| path.strip_prefix(projection.root()));
            if let Some(Ok(relative)) = staged {
                let path = sources.source_of(relative)?;
                *source = Some(match path.strip_prefix(&src_root) {
                    Ok(below) if listing.has(&path) => real_root.join(below),
                    _ => canonical_path(&path).unwrap_or(path),
                });
            }
        }
    }

    Ok(HighLevelBytecodeContext {
        service: service.to_string(),
        settings_file,
        document,
        rows,
        paths,
        canonical_settings_ids_by_index,
        source_paths_by_index,
        _projection: projection,
    })
}

pub(crate) fn stabilize_reference_output(
    document: &SettingsBytecode,
    path_of: impl Fn(usize) -> Option<EditorInstancePath>,
    canonical_settings_ids_by_index: &[Option<String>],
    record: &mut Map<String, Value>,
) {
    stabilize_reference_objects(record, |object, index| {
        let Some(instance) = document.instances.get(index) else {
            return;
        };
        let settings_id = canonical_settings_ids_by_index
            .get(index)
            .and_then(Option::as_deref)
            .unwrap_or(&instance.settings_id);
        object.insert(
            "settingsId".to_string(),
            Value::String(settings_id.to_string()),
        );
        if let Some(path) = path_of(index) {
            object.insert("pathSegments".to_string(), json!(path.path_segments));
            object.insert("pathOrdinals".to_string(), json!(path.path_ordinals));
        }
    });
}

/// The service a word of a command leads into and the instances it names
/// there.
type Place = (String, Vec<usize>);

/// A word of a command and where it leads.
type Sought = (String, Result<Place>);

/// A word that no service or instance goes by, with the paths nearest to it.
#[derive(Debug)]
pub(crate) struct UnknownName {
    typed: String,
    nearest: Vec<String>,
    /// The path of the property or attribute that it names instead.
    value: Option<String>,
}

impl std::fmt::Display for UnknownName {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(value) = &self.value {
            let (typed, value) = (&self.typed, quoted(value));
            return write!(
                formatter,
                "{typed} is no instance but a property: `rbx bg {value}` reads it"
            );
        }
        write!(
            formatter,
            "No service or instance is named {}; ",
            self.typed
        )?;
        match self.nearest.is_empty() {
            true => formatter.write_str("`rbx pl` brings what only Studio has"),
            false => write!(formatter, "nearest: {}", self.nearest.join(", ")),
        }
    }
}

impl std::error::Error for UnknownName {}

impl UnknownName {
    fn value_in(error: &anyhow::Error) -> Option<String> {
        error.downcast_ref::<Self>()?.value.clone()
    }
}

/// Whether an instance has the property `name`, stored or not.
pub(crate) fn is_property(instance: &SettingsBytecodeInstance, name: &str) -> bool {
    search::ClassProperty::of(&instance.class_name, name)
        .name
        .is_some()
        || assign::places(instance, name, PropertyScope::Property)
}

/// The saved stores a command looks in for what its words name, each opened
/// once.
struct Stores<'a> {
    project: &'a ProjectSourceArgs,
    opened: BTreeMap<String, HighLevelBytecodeContext>,
    _listed: ListedOnce,
}

impl<'a> Stores<'a> {
    fn new(project: &'a ProjectSourceArgs) -> Self {
        Self {
            project,
            opened: BTreeMap::new(),
            _listed: ListedOnce::begin(),
        }
    }

    /// Where each word of a read leads: in the service that is given or stands
    /// first, or wherever the project has it.
    fn read(&mut self, args: &mut HighLevelTargetArgs, more: Vec<String>) -> Result<Vec<Sought>> {
        let project = self.project;
        let known =
            |name: &str| project_knows_service(&project.project_root, &project.src_root, name);
        let words = [args.service_or_target.take(), args.selector.target.take()];
        let words = words.into_iter().flatten().chain(more);
        let words = words.map(|word| self.placed(word));
        let mut words = words.collect::<Vec<_>>();
        let service = args.service.take();
        let by_name = service.is_none()
            && (words.first()).is_some_and(|word| leading_service(word, known).is_none());
        if by_name {
            let mut sought = vec![words.join(".")];
            sought.extend(words.iter().filter(|_| words.len() > 1).cloned());
            let mut places = self.anywhere(&sought, Shared::Nearest)?;
            // Several words are one path, or else a target each, which lie in
            // a service that the first one is in another letter case.
            let whole = places.remove(0);
            if words.len() == 1 || whole.is_ok() {
                let place = self.told(&sought[0], whole);
                return Ok(vec![(sought.remove(0), place)]);
            }
            match places.first() {
                Some(Ok(((service, rows), _)))
                    if self.opened[service]
                        .path(rows[0])
                        .eq_ignore_ascii_case(&words[0]) =>
                {
                    target::spell_service(&mut words[0]);
                }
                _ => {
                    let places = words.into_iter().zip(places);
                    let places = places.map(|(word, place)| {
                        let place = self.told(&word, place);
                        (word, place)
                    });
                    return Ok(places.collect());
                }
            }
        }
        let (service, mut targets) = match service {
            Some(service) => (Some(service), words),
            None => {
                let first = words.first().cloned().unwrap_or_default();
                if let Some(service) = leading_service(&first, known) {
                    for word in &mut words[1..] {
                        self.spell_behind(service, word);
                    }
                }
                let (service, mut targets) = place_words(words, known);
                let other = |word: &String| {
                    let named = leading_service(word, known);
                    named.is_some_and(|named| Some(named) != service.as_deref())
                };
                // A service beside a path in another one is a target too.
                if service.as_ref() == Some(&first) && targets.iter().any(other) {
                    targets.insert(0, first);
                }
                (service, targets)
            }
        };
        let service = service.context(NO_TARGET)?;
        if !targets.is_empty() {
            args.selector.target = Some(targets.remove(0));
        }
        let first = Target::of(&args.selector)?;
        let targets = std::iter::once(first).chain(targets.iter().map(|path| Target::path(path)));
        let mut places = Vec::new();
        for target in targets {
            let typed = target.path.unwrap_or(&service).to_string();
            places.push((typed, self.within(&service, &target)));
        }
        Ok(places)
    }

    /// Reads a store; with `pulls`, one the project has not comes from Studio.
    fn load(&self, service: &str, pulls: bool) -> Result<HighLevelBytecodeContext> {
        let project = self.project;
        high_level_context(&project.project_root, &project.src_root, service, pulls)
    }

    fn open(&mut self, service: &str) -> Result<&mut HighLevelBytecodeContext> {
        if !self.opened.contains_key(service) {
            let ctx = self.load(service, true)?;
            self.opened.insert(service.to_string(), ctx);
        }
        let opened = self.opened.get_mut(service);
        opened.context("The store was not opened")
    }

    /// The store of a service that no other word needs.
    fn take(&mut self, service: &str, pulls: bool) -> Result<HighLevelBytecodeContext> {
        let opened = self.opened.remove(service);
        opened.map_or_else(|| self.load(service, pulls), Ok)
    }

    /// The path of the instance that a word names by its place in the files: a
    /// script by its file, with or without the source folder, or what a folder
    /// under the source folder holds.
    fn by_file(&mut self, word: &str) -> Result<Option<String>> {
        let project = self.project;
        if !has_script_extension(Path::new(word)) {
            return Ok(target::path_of_file(&project.project_root, word));
        }
        let Ok((root, source)) =
            configured_project_layout(&project.project_root, &project.src_root)
        else {
            return Ok(None);
        };
        match script_named(&root, &absolutize_under(&root, &source), word) {
            Ok(file) => self.path_of_script(&file).map(Some),
            Err(error) => {
                let (root, src) = (&project.project_root, &project.src_root);
                let known = |name: &str| project_knows_service(root, src, name);
                match leading_service(word, known) {
                    Some(_) => Ok(None),
                    None => Err(error),
                }
            }
        }
    }

    /// The path of the instance whose script file `file` is.
    fn path_of_script(&mut self, file: &Path) -> Result<String> {
        let loaded = load_structural_project(None, &self.project.project_root)?;
        for staged in config::project_source_to_staged_relatives(&loaded, file)? {
            let Some(service) = staged.iter().next().and_then(|service| service.to_str()) else {
                continue;
            };
            let ctx = self.open(service)?;
            let is_file = |path: &Option<PathBuf>| {
                path.as_ref().is_some_and(|path| {
                    path.file_name() == file.file_name()
                        && canonical_path(path).is_ok_and(|path| path == file)
                })
            };
            if let Some(index) = ctx.source_paths_by_index.iter().position(is_file) {
                return Ok(ctx.path(index));
            }
        }
        bail!("{} is the script file of no instance", file.display())
    }

    /// A word of a read as a path, where it is a file. One that is not there,
    /// or that several folders have, stands for what goes by its name.
    fn placed(&mut self, word: String) -> String {
        let by_name = |_| target::path_of_file(&self.project.project_root, &word);
        self.by_file(&word).unwrap_or_else(by_name).unwrap_or(word)
    }

    /// Gives a word behind `service` that starts with a service in another
    /// letter case the right one, unless something there has that name.
    fn spell_behind(&mut self, service: &str, word: &mut String) {
        let mut spelled = word.clone();
        target::spell_service(&mut spelled);
        if spelled == *word {
            return;
        }
        let is_there = self.open(service).is_ok_and(|ctx| {
            let from = (Start::BelowService, false);
            !target::at_path(&ctx.document, &Route::of(word), &[], from).is_empty()
        });
        if !is_there {
            *word = spelled;
        }
    }

    /// What `in` shows of each word: the instance it leads to, whole or with
    /// the properties and attributes asked for by name, at the end of its path
    /// or as words behind it. `service` is the one that was given.
    fn with_values(
        &mut self,
        service: Option<&str>,
        sought: Vec<Sought>,
    ) -> Result<Vec<(Sought, Vec<String>)>> {
        let (root, src) = (&self.project.project_root, &self.project.src_root);
        let known = |name: &str| project_knows_service(root, src, name);
        let mut shown = Vec::<(Sought, Vec<String>)>::new();
        for (typed, place) in sought {
            let value = place.as_ref().err().and_then(UnknownName::value_in);
            let typed = value.unwrap_or(typed);
            if place.is_err()
                && let Some(((_, Ok((service, rows))), names)) = shown.last_mut()
                && self.open(service)?.has_value(rows[0], &typed)?
            {
                names.push(typed);
                continue;
            }
            let service = leading_service(&typed, known).or(service);
            let value = match (&place, service) {
                (Err(_), Some(service)) => {
                    let ctx = self.open(service);
                    let value = ctx.and_then(|ctx| ctx.value_at(&typed, false));
                    let value = value.ok().flatten();
                    value.map(|(row, name)| ((service.to_string(), vec![row]), name))
                }
                _ => None,
            };
            match (value, shown.last_mut()) {
                (Some((place, name)), Some(((_, Ok(last)), names)))
                    if *last == place && !names.is_empty() =>
                {
                    names.push(name);
                }
                (Some((place, name)), _) => shown.push(((typed, Ok(place)), vec![name])),
                (None, _) => shown.push(((typed, place), Vec::new())),
            }
        }
        Ok(shown)
    }

    /// Where `target` leads in a service, or in another one that it names.
    fn within(&mut self, service: &str, target: &Target<'_>) -> Result<Place> {
        let found = read_matches(self.open(service)?, target);
        let other = (target.path.filter(|_| found.is_err()))
            .and_then(|path| leading_service(path, |name| DEFAULT_SYNC_SERVICES.contains(&name)))
            .filter(|other| *other != service);
        match other {
            Some(other) => Ok((other.to_string(), read_matches(self.open(other)?, target)?)),
            None => Ok((service.to_string(), found?)),
        }
    }

    /// Where each of `words` leads when no service is given, and how many
    /// instances further from their service go by it as well.
    fn anywhere(
        &mut self,
        words: &[String],
        shared: Shared,
    ) -> Result<Vec<Result<(Place, usize)>>> {
        let mut sought = Vec::new();
        for word in words {
            let services = target::nearest_service(word).into_iter();
            let nearest = services.map(|(nearness, service)| (nearness, service.to_string()));
            sought.push((word, Vec::new(), nearest.collect::<Vec<_>>(), None));
        }
        for service in project_services(self.project)? {
            let mut leads = self.opened.contains_key(&service);
            let mut ctx = self.take(&service, false)?;
            for (word, found, nearest, value) in &mut sought {
                let route = Route::of(word);
                let (other_case, rows) = target::anywhere(&ctx.document, &route, &[], shared);
                if rows.is_empty() && found.is_empty() {
                    nearest.extend(target::nearest(&ctx.document, word));
                    if let Ok(Some((owner, name))) = ctx.value_at(word, false)
                        && ctx.document.instances[owner].parent_index.is_some()
                    {
                        let path = format!("{}.{name}", ctx.path(owner));
                        let found = (target::depth(&ctx.document, owner), path);
                        *value = value.take().into_iter().chain([found]).min();
                    }
                }
                leads |= !rows.is_empty();
                found.extend(rows.into_iter().map(|row| {
                    let depth = target::depth(&ctx.document, row);
                    (other_case, depth, service.clone(), row)
                }));
            }
            if leads {
                self.opened.insert(service, ctx);
            }
        }
        let sought = sought.into_iter();
        let places = sought.map(|(word, mut found, mut nearest, value)| {
            found.sort_unstable();
            let Some((other_case, least, service, row)) = found.first().cloned() else {
                nearest.sort_unstable();
                bail!(UnknownName {
                    typed: word.clone(),
                    nearest: nearest.into_iter().map(|(_, path)| path).take(5).collect(),
                    value: value.map(|(_, path)| path),
                });
            };
            found.retain(|(case, ..)| *case == other_case);
            let is_alone =
                |(_, depth, ..): &(_, usize, _, _)| shared == Shared::Nearest && *depth > least;
            if found.get(1).is_none_or(is_alone) {
                return Ok(((service, vec![row]), found.len() - 1));
            }
            if found.iter().all(|(_, _, other, _)| *other == service) {
                let rows = found.into_iter().map(|(.., row)| row).collect::<Vec<_>>();
                return match shared {
                    Shared::Nearest => Ok(((service, rows), 0)),
                    Shared::Refused => {
                        let document = &self.opened[&service].document;
                        Err(Target::path(word).ambiguous(document, Path::new(""), &rows))
                    }
                };
            }
            let shown = found.iter().take(target::LISTED);
            let shown = shown.map(|(_, _, service, row)| self.opened[service].path(*row));
            let mut listed = shown.collect::<Vec<_>>().join(", ");
            if found.len() > target::LISTED {
                listed += &format!(" and {} more", found.len() - target::LISTED);
            }
            Err(target::shared_name(word, found.len(), &listed))
        });
        Ok(places.collect())
    }

    /// Where a word of a read leads, which is said where it is one instance.
    fn told(&self, word: &str, found: Result<(Place, usize)>) -> Result<Place> {
        let ((service, rows), others) = found?;
        if let [row] = rows[..] {
            let others = match others {
                0 => String::new(),
                others => format!("; `rbx f {word}` finds {others} more"),
            };
            let path = self.opened[&service].path(row);
            if path != word {
                eprintln!("{word} is {path}{others}");
            }
        }
        Ok((service, rows))
    }
}

/// Puts the path of its instance for each word of an edit that names one
/// without its service: by its file or as the only one that goes by it. Behind
/// a service a word lies in it, and only a file is looked up; else the first
/// word names an instance of any service, and with `each` so does every other.
pub(crate) fn place_names(
    project: &ProjectSourceArgs,
    words: &mut [String],
    each: bool,
) -> Result<()> {
    let mut stores = Stores::new(project);
    let known = |name: &str| project_knows_service(&project.project_root, &project.src_root, name);
    let first = words.first().and_then(|word| leading_service(word, known));
    let mut behind = first.map(str::to_string);
    for (at, word) in words.iter_mut().enumerate() {
        if let Some(path) = stores.by_file(word)? {
            *word = path;
        }
        if leading_service(word, known).is_some() {
            continue;
        }
        if let Some(service) = &behind {
            stores.spell_behind(service, word);
            continue;
        }
        if at > 0 && !each {
            continue;
        }
        let sought = std::slice::from_ref(word);
        match stores.anywhere(sought, Shared::Refused)?.remove(0) {
            Ok(((service, rows), _)) => {
                let path = stores.opened[&service].path(rows[0]);
                if at == 0 && path.eq_ignore_ascii_case(word) {
                    behind = Some(service);
                }
                *word = path;
            }
            // A real service that the project has no store of may get one.
            Err(error) => {
                if let Some(path) = UnknownName::value_in(&error) {
                    *word = path;
                    continue;
                }
                target::spell_service(word);
                if leading_service(word, |name| check_service(name).is_ok()).is_none() {
                    return Err(error);
                }
            }
        }
    }
    Ok(())
}

/// A sync service class, or any service whose store the project holds.
fn project_knows_service(project_root: &Path, src_root: &Path, name: &str) -> bool {
    if crate::roblox::services::DEFAULT_SYNC_SERVICES.contains(&name) {
        return true;
    }
    if validate_filesystem_instance_name(name, "service").is_err() {
        return false;
    }
    let Ok((project_root, src_root)) = configured_project_layout(project_root, src_root) else {
        return false;
    };
    let store = service_settings_path(&absolutize_under(&project_root, &src_root).join(name));
    // Some systems find a file by its name in another letter case too.
    canonical_path(&store).is_ok_and(|found| found.file_name() == store.file_name())
}

pub(super) fn high_level_split_path(raw: &str) -> Vec<String> {
    without_game(raw)
        .split(['/', '\\', '.'])
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .map(ToString::to_string)
        .collect()
}

pub(crate) fn parse_path_segments(raw: &str) -> Result<Vec<String>> {
    let raw = raw.trim();
    if raw.is_empty() {
        bail!("Path target cannot be empty");
    }

    let segments = if raw.starts_with('[') {
        parse_bracket_path_segments(raw).with_context(|| format!("Invalid path JSON: {raw}"))?
    } else {
        high_level_split_path(raw)
    };
    if segments.is_empty() {
        bail!("Path target cannot be empty");
    }
    Ok(segments)
}

pub(super) fn parse_bracket_path_segments(raw: &str) -> Result<Vec<String>> {
    if let Ok(segments) = serde_json::from_str::<Vec<String>>(raw) {
        return Ok(segments);
    }
    let inner = raw
        .trim()
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .context("Path must start with '[' and end with ']'")?;
    let segments = inner
        .split(',')
        .map(|segment| segment.trim().trim_matches(['"', '\'']))
        .filter(|segment| !segment.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    if segments.is_empty() {
        bail!("Path cannot be empty");
    }
    Ok(segments)
}

/// A dotted path may carry `[n]` after a segment, as compact output prints
/// duplicates. Returns the bare segments and, when any ordinal was given,
/// one ordinal per segment.
pub(crate) fn split_inline_ordinals(segments: Vec<String>) -> (Vec<String>, Vec<usize>) {
    let mut bare = Vec::with_capacity(segments.len());
    let mut ordinals = Vec::with_capacity(segments.len());
    let mut any = false;
    for segment in segments {
        match split_number(&segment) {
            Some((name, n)) => {
                any = true;
                bare.push(name.to_string());
                ordinals.push(n);
            }
            None => {
                bare.push(segment);
                ordinals.push(1);
            }
        }
    }
    if !any {
        ordinals.clear();
    }
    (bare, ordinals)
}

/// The names and numbers of an instance path given beside its service: dotted
/// with `Name[2]`, or a JSON array with the numbers in their own list. Empty
/// arrays are what an option that was left out holds.
pub(crate) fn parse_path_and_ordinals(
    path: &str,
    ordinals: &str,
) -> Result<(Vec<String>, Vec<usize>)> {
    let numbers = high_level_path_ordinals(Some(ordinals))?;
    if path.trim() == "[]" {
        return Ok((Vec::new(), numbers));
    }
    let names = parse_path_segments(path)?;
    if numbers.is_empty() && !path.trim_start().starts_with('[') {
        return Ok(split_inline_ordinals(names));
    }
    Ok((names, numbers))
}

pub(super) fn high_level_path_ordinals(raw: Option<&str>) -> Result<Vec<usize>> {
    match raw.map(str::trim).filter(|value| !value.is_empty()) {
        Some(raw) if raw.starts_with('[') => serde_json::from_str::<Vec<usize>>(raw)
            .with_context(|| format!("Invalid ordinals JSON: {raw}")),
        Some(raw) => {
            let ordinals = raw
                .split([',', '.', '/', '\\', ' ', '\t', '\n', '\r'])
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(|part| {
                    part.parse::<usize>()
                        .with_context(|| format!("Invalid ordinal: {part}"))
                })
                .collect::<Result<Vec<_>>>()?;
            if ordinals.is_empty() {
                bail!("Path ordinals cannot be empty: {raw}");
            }
            Ok(ordinals)
        }
        None => Ok(Vec::new()),
    }
}

pub(super) fn bytecode_input_looks_like_settings_file(raw: &str) -> bool {
    let raw = raw.trim();
    raw.get(raw.len().saturating_sub(7)..)
        .is_some_and(|suffix| suffix.eq_ignore_ascii_case(".renium"))
}

pub(super) fn resolve_bytecode_settings_file(
    settings_file: Option<&Path>,
    service_or_file: Option<&str>,
    explicit_service: Option<&str>,
    project_root: &Path,
    src_root: &Path,
) -> Result<(PathBuf, String)> {
    let service_or_file = service_or_file
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let explicit_service = explicit_service
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or_default()
        .to_string();
    if !explicit_service.is_empty() {
        validate_filesystem_instance_name(&explicit_service, "service")?;
    }

    if let Some(settings_file) = settings_file {
        if service_or_file.is_some() {
            bail!("Provide either SERVICE_OR_FILE or --file, not both");
        }
        return Ok((
            crate::project::storage::resolve_explicit_file(settings_file)?,
            explicit_service,
        ));
    }

    if let Some(service_or_file) = service_or_file {
        if bytecode_input_looks_like_settings_file(service_or_file) {
            return Ok((
                crate::project::storage::resolve_explicit_file(&absolutize_under(
                    project_root,
                    Path::new(service_or_file),
                ))?,
                explicit_service,
            ));
        }
        let (project_root, src_root) = configured_project_layout(project_root, src_root)?;
        let src_root = absolutize_under(&project_root, &src_root);
        let service = if explicit_service.is_empty() {
            service_or_file.to_string()
        } else {
            explicit_service
        };
        if validate_filesystem_instance_name(&service, "service").is_err() {
            check_service(&service)?;
        }
        return Ok((service_settings_path(&src_root.join(&service)), service));
    }

    if !explicit_service.is_empty() {
        let (project_root, src_root) = configured_project_layout(project_root, src_root)?;
        let src_root = absolutize_under(&project_root, &src_root);
        validate_filesystem_instance_name(&explicit_service, "service")?;
        return Ok((
            service_settings_path(&src_root.join(&explicit_service)),
            explicit_service,
        ));
    }

    bail!(NO_TARGET)
}

pub(super) fn resolve_bytecode_cli_settings_file(
    settings_file: Option<&Path>,
    service_or_file: Option<&str>,
    explicit_service: Option<&str>,
) -> Result<(PathBuf, String)> {
    resolve_bytecode_settings_file(
        settings_file,
        service_or_file,
        explicit_service,
        Path::new("."),
        Path::new("src"),
    )
}

/// The store a read command names, as `read_store` reads it, with its
/// service.
pub(super) fn resolve_bytecode_read_input(
    settings_file: Option<&Path>,
    service_or_file: Option<&str>,
    explicit_service: Option<&str>,
) -> Result<(PathBuf, SettingsBytecode, Option<RowReader>, String)> {
    let (settings_file, service_hint) =
        resolve_bytecode_cli_settings_file(settings_file, service_or_file, explicit_service)?;
    pull_missing_service_store(&settings_file)?;
    if !settings_file.exists() {
        return Err(missing_service_store_error(&settings_file));
    }
    let (document, rows) = read_store(&settings_file)
        .with_context(|| format!("Failed to read {}", settings_file.display()))?;
    let service = bytecode_service_name(&document, &settings_file, &service_hint);
    Ok((settings_file, document, rows, service))
}

/// For a Luau error "X is not a valid member of Class "Service.Path"": that X
/// is there in the saved place, as a line to print under the error.
pub(crate) fn saved_children_line(error: &str) -> Option<String> {
    saved_children_line_in(Path::new("."), Path::new("src"), error)
}

pub(crate) fn saved_children_line_in(root: &Path, src: &Path, error: &str) -> Option<String> {
    static MEMBER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(\S+) is not a valid member of \w+ "([^"]+)""#)
            .expect("valid member pattern")
    });
    let captures = MEMBER.captures(error)?;
    let (missing, path) = (&captures[1], &captures[2]);
    let service = path.split('.').next()?;
    let (project_root, src_root) = configured_project_layout(root, src).ok()?;
    if validate_filesystem_instance_name(service, "service").is_err()
        || !service_settings_path(&absolutize_under(&project_root, &src_root).join(service))
            .is_file()
    {
        return None;
    }
    let ctx = high_level_context(root, src, service, false).ok()?;
    let found = Target::path(path).matches(&ctx.document, Shared::Nearest);
    let [index] = found.ok()?[..] else {
        return None;
    };
    ctx.paths.children(&ctx.document)
        .get(index)?
        .iter()
        .any(|child| ctx.document.instances[*child].name == missing)
        .then(|| format!(
            "the project has {missing} in {path}; it is not there in this session (not pushed, not replicated or streamed in yet, or removed by a script)"
        ))
}

fn high_level_visible_tree(
    children_by_parent: &[Vec<usize>],
    root_index: usize,
    depth: usize,
    limit: usize,
    opens: impl Fn(usize) -> bool,
) -> HashSet<usize> {
    let mut visible = HashSet::new();
    let mut queue = VecDeque::from([(root_index, 0usize)]);
    while visible.len() < limit
        && let Some((index, current_depth)) = queue.pop_front()
    {
        if !visible.insert(index) || current_depth >= depth || (current_depth > 0 && !opens(index))
        {
            continue;
        }
        if let Some(children) = children_by_parent.get(index) {
            for child_index in children {
                queue.push_back((*child_index, current_depth + 1));
            }
        }
    }
    visible
}

fn high_level_response(ctx: &HighLevelBytecodeContext, mode: OutputMode) -> Map<String, Value> {
    let mut response = Map::new();
    insert_top_field(
        &mut response,
        mode,
        "settingsFile",
        json!(ctx.settings_file),
    );
    insert_top_field(&mut response, mode, "service", json!(ctx.service));
    response
}

/// What `rbx f` was asked and what it found.
struct Find {
    /// The search with every condition.
    search: Search,
    /// The subtree searched, as a path.
    scope: Option<String>,
    /// Beside other conditions a word that is a path is where to search: the
    /// word, and the search without it.
    word: Option<(String, Search)>,
    /// A word beside other conditions, in however many services.
    beside: Option<String>,
    /// Whether that word can be nothing but a path, and whether it led to
    /// where was searched.
    is_place: bool,
    placed: bool,
    counts: Option<Counts>,
    /// The properties and attributes named by `--fields`.
    shown: Vec<Field>,
    mode: OutputMode,
    lines: bool,
    limit: usize,
    /// The instances that match, those shown among them, and whether the
    /// search ended before it had read everything.
    matched: usize,
    printed: usize,
    stopped: bool,
    texts: Vec<String>,
    records: Vec<Value>,
    /// What `-o full` says beside the records.
    response: Option<Map<String, Value>>,
    /// The paths nearest to a scope that leads nowhere.
    nearest: Vec<(target::Nearness, String)>,
    /// Where the word that is a path led.
    roots: Vec<String>,
}

/// The services `rbx f` was given, the subtree to search and the words left to
/// look for.
fn find_places(
    args: &mut FindArgs,
    stores: &mut Stores<'_>,
    filtered: bool,
) -> Result<(Vec<String>, Option<String>, Option<String>)> {
    let root = args.project.project_root.clone();
    let known = |name: &str| project_knows_service(&root, &args.project.src_root, name);
    let place = |word: &str| {
        let service = leading_service(word, known)?.to_string();
        let below = word.strip_prefix("game.").unwrap_or(word) != service;
        Some((service, below.then(|| word.to_string())))
    };
    let mut services = std::mem::take(&mut args.service);
    let mut scope = args.path.take().filter(|path| !path.trim().is_empty());
    scope = scope.map(|path| stores.placed(path));
    let parent = args.parent_settings_id.take();
    args.parent_settings_id = parent.map(|path| stores.placed(path));
    let mut words = Vec::new();
    let given = [args.query_or_service.take(), args.query.take()].into_iter();
    let given = given.flatten().map(|word| stores.placed(word));
    let mut given = given.collect::<Vec<_>>();
    if (filtered || given.len() > 1)
        && let Some(first) = given.first_mut()
    {
        target::spell_service(first);
    }
    let mut given = given.into_iter();
    if services.is_empty()
        && let Some(first) = given.next()
    {
        if first == "*" {
            services.push(first);
        } else if let Some((service, below)) = place(&first) {
            services.push(service);
            scope = match (below, scope) {
                (Some(above), Some(path)) if place(&path).is_none() => {
                    Some(format!("{above}.{path}"))
                }
                (below, scope) => scope.or(below),
            };
        } else {
            let mut listed = first.split(',').map(str::to_string).collect::<Vec<_>>();
            listed.iter_mut().for_each(target::spell_service);
            match listed.len() > 1 && listed.iter().all(|name| known(name)) {
                true => services = listed,
                false => words.push(first),
            }
        }
    }
    words.extend(given);
    words.retain(|word| !word.trim().is_empty());
    if services.is_empty()
        && let Some((service, below)) = scope.as_deref().and_then(place)
    {
        services.push(service);
        scope = below;
    }
    if args.search.matching.is_some()
        && scope.is_none()
        && Test::query(&words.join(" "))?.is_some_and(|words| words.is_words())
    {
        scope = Some(std::mem::take(&mut words).join(" "));
    }
    let text = (!words.is_empty()).then(|| words.join(" and "));
    if args.all_services || services == ["*"] || services.is_empty() {
        services = project_services(&args.project)?;
        args.all_services = true;
    }
    Ok((services, scope, text))
}

pub(super) fn find_command(args: FindArgs) -> Result<()> {
    let lines = prints_match_lines(&args, OutputMode::parse(&args.output)?);
    let (find, args, note) = find(args, lines)?;
    let Some(counts) = &find.counts else {
        return find.print(&args, note);
    };
    counts.print(&args.search, args.pretty, find.matched > 0)?;
    note.into_iter().for_each(|note| eprintln!("{note}"));
    Ok(())
}

/// The records of every saved instance that `query` matches at `place`, or in
/// the whole project, with the values of `fields`.
pub(crate) fn find_records(place: Option<&str>, query: &str, fields: &str) -> Result<Vec<Value>> {
    let words = ["f", "--where", query, "--all", "-F", fields];
    let args = FindArgs::try_parse_from(words.into_iter().chain(place))?;
    Ok(find(args, false)?.0.records)
}

/// Searches as `args` ask, for `lines` of text or for records, and gives what
/// was found with a note on what was left out or on why there is nothing.
fn find(mut args: FindArgs, lines: bool) -> Result<(Find, FindArgs, Option<String>)> {
    let filters = Test::asked(&args.search)?;
    let filtered = !filters.is_empty() || !args.search.count_by.is_empty();
    let project = args.project.clone();
    let mut stores = Stores::new(&project);
    let (services, scope, text) = find_places(&mut args, &mut stores, filtered)?;
    let several = args.all_services || services.len() > 1;
    if text.is_none() && !filtered && scope.is_none() && args.parent_settings_id.is_none() {
        let service = services.first().map_or("SERVICE", String::as_str);
        bail!(
            "Say what to find: rbx f {service} NAME or rbx f {service} -c CLASS; rbx tr {service} shows its tree"
        );
    }
    let counts = Counts::asked(&args.search)?;
    let query = text.as_deref().map(Test::query).transpose()?.flatten();
    let named = !args.search.name.is_empty();
    let is_place = (query.as_ref()).is_some_and(|query| query.is_place(named));
    let is_word = query.as_ref().is_some_and(Test::is_words);
    let beside = text.filter(|_| filtered && is_word && scope.is_none());
    let word = match &beside {
        Some(word) if is_place || !several => {
            Some((word.clone(), Search::new(Test::asked(&args.search)?)))
        }
        _ => None,
    };
    let mut tests = filters;
    tests.extend(query);
    let mut find = Find {
        search: Search::new(tests),
        scope,
        word,
        beside,
        is_place,
        placed: false,
        counts,
        shown: shown_fields(&args.fields)?,
        mode: OutputMode::parse(&args.output)?,
        lines,
        limit: match args.search.all {
            true => 0,
            false => args.search.limit,
        },
        matched: 0,
        printed: 0,
        stopped: false,
        texts: Vec::new(),
        records: Vec::new(),
        response: None,
        nearest: Vec::new(),
        roots: Vec::new(),
    };
    loop {
        let mut searched = false;
        let mut unread = services.iter();
        while !find.is_over()
            && let Some(service) = unread.next()
        {
            let service = (service.trim(), several);
            searched |= find_service(&args, &mut find, &mut stores, service)?;
        }
        find.stopped |= unread.len() > 0;
        find.check_place(&args, searched)?;
        if !find.asked().widens(find.matched > 0) {
            break;
        }
        find.roots.clear();
    }
    for roots in &find.roots {
        eprintln!("searched in {roots}");
    }
    let search = find.asked();
    search.check(find.matched > 0)?;
    let below = find.nearest.iter().min().map(|(_, path)| {
        let path = quoted(path);
        format!("`--parent {path}` searches below the nearest to that name")
    });
    let below = below.or_else(|| args.search.service_hint());
    let hints = Vec::from_iter(search.hint().into_iter().chain(below));
    let left_out = match (find.matched, find.printed) {
        (0, _) => Some(hints.join("; ")).filter(|hints| !hints.is_empty()),
        _ if find.counts.is_some() => None,
        (_, printed) if find.stopped => Some(format!(
            "{printed} shown, more match; --all or -l N shows them"
        )),
        (matched, printed) => (matched > printed)
            .then(|| format!("{printed} of {matched} shown; --all or -l N shows more")),
    };
    let notes = search.case_note().map(str::to_string).into_iter();
    let notes = Vec::from_iter(notes.chain(left_out));
    let note = (!notes.is_empty()).then(|| notes.join("\n"));
    Ok((find, args, note))
}

impl Find {
    /// The search that was run.
    fn asked(&self) -> &Search {
        match &self.word {
            Some((_, without_it)) if self.placed => without_it,
            _ => &self.search,
        }
    }

    /// Whether more match than the limit shows.
    fn is_over(&self) -> bool {
        self.counts.is_none() && self.matched > self.printed
    }

    /// An error where the place to search was found in no service.
    fn check_place(&mut self, args: &FindArgs, searched: bool) -> Result<()> {
        let nowhere = match &self.word {
            Some(_) => self.is_place && !self.placed && self.matched == 0,
            None => !searched,
        };
        let word = self.word.as_ref().map(|(word, _)| word);
        let place = word.or(self.scope.as_ref());
        let Some(path) = place
            .or(args.parent_settings_id.as_ref())
            .filter(|_| nowhere)
        else {
            return Ok(());
        };
        self.nearest.sort_unstable();
        let nearest = self.nearest.iter().take(5).map(|(_, path)| path.as_str());
        match nearest.collect::<Vec<_>>().join(", ").as_str() {
            "" => bail!("Nothing is at {path}"),
            nearest => bail!("Nothing is at {path}; nearest: {nearest}"),
        }
    }

    /// Prints the matches, and `note` on those left out or on why there are
    /// none.
    fn print(self, args: &FindArgs, note: Option<String>) -> Result<()> {
        if self.records.is_empty() && self.lines {
            let mut texts = self.texts;
            match (texts.is_empty(), note) {
                (true, Some(hint)) => texts.push(format!("no matches; {hint}")),
                (true, None) => texts.push("no matches".to_string()),
                (false, note) => texts.extend(note),
            }
            println!("{}", texts.join("\n"));
        } else {
            let records = Value::Array(self.records);
            match self.response {
                Some(mut response) => {
                    insert_top_field(&mut response, self.mode, "matches", records);
                    print_json_output(&Value::Object(response), args.pretty)?;
                }
                None => print_json_output(&records, args.pretty)?,
            }
            if let Some(note) = note {
                eprintln!("{note}");
            }
        }
        note_missing_fields(&self.shown);
        Ok(())
    }
}

/// Whether `rbx f` prints its matches as lines and not as JSON records.
fn prints_match_lines(args: &FindArgs, mode: OutputMode) -> bool {
    tree_text::prints_rows(
        mode,
        &args.fields.join(","),
        FIND_DEFAULT_FIELDS,
        TextForm::Paths,
    )
}

/// The services the project holds: in a store, as a folder, or in what its
/// project file maps.
/// The names of all services, for a command that reads each of them next.
fn project_services(project: &ProjectSourceArgs) -> Result<Vec<String>> {
    let (root, src) = configured_project_layout(&project.project_root, &project.src_root)?;
    let mut services =
        crate::project::storage::service_directories(&absolutize_under(&root, &src))?
            .iter()
            .map(|dir| {
                let name = dir.file_name().and_then(|name| name.to_str());
                name.map(str::to_owned).context("Invalid service name")
            })
            .collect::<Result<BTreeSet<_>>>()?;
    match config::try_load_project(None, Some(&root))? {
        Some(loaded) => {
            let mounts = loaded.project.mounts.iter();
            services.extend(mounts.filter_map(|mount| mount.target.segments().into_iter().next()));
            services.extend(loaded.project.tree.keys().cloned());
            // Those that the project composes are composed at once here, and
            // stay for the reads, which tell what is wrong with one.
            let _ = config::stage_to_read(&loaded, None);
        }
        None if services.is_empty() => return Err(config::no_project(Some(&root))),
        None => {}
    }
    Ok(services.into_iter().collect())
}

/// The properties and attributes `--fields` names, each to find out whether
/// an instance shown has it.
fn shown_fields(fields: &[String]) -> Result<Vec<Field>> {
    explorer::value_fields(&fields.join(","))
        .into_iter()
        .map(|(name, attribute)| {
            let scope = match attribute {
                Some(true) => FieldScope::Attribute,
                Some(false) => FieldScope::Property,
                None => FieldScope::Any,
            };
            Field::new(&name, scope)
        })
        .collect()
}

fn note_missing_fields(fields: &[Field]) {
    for missing in fields.iter().filter_map(Field::missing) {
        eprintln!("{missing}");
    }
}

/// The instances at `indices` that `search` matches, in rising order but for
/// the Models whose place it reads, which come last, each given to `found`
/// while it holds the values the search and `counted` read; `found` ends the
/// search with false.
fn search_rows(
    document: &mut SettingsBytecode,
    rows: Option<&RowReader>,
    paths: &StorePaths,
    indices: &[usize],
    (search, counted): (&Search, &[Field]),
    mut found: impl FnMut(&StoreInstance<'_>) -> bool,
) -> Result<()> {
    let names = search.reads(document, counted);
    let reads = || {
        let names = names.as_ref()?;
        Some(|name: &str| names.contains(&name.to_ascii_lowercase()))
    };
    let counts_place = (counted.iter()).any(|field| edit::place_name(field.base()).is_some());
    let mut held = Vec::new();
    for field in search.beyond(counted) {
        let Some(rows) = rows else { break };
        field.give_referred(document, rows, paths, indices, &mut held)?;
    }
    // A Model is matched once the rows below it said where it is.
    let mut unplaced = Vec::new();
    let mut goes_on = true;
    visit_rows(document, rows, indices, reads(), |document, index| {
        let instance = StoreInstance::new(document, index, paths, None);
        let matches = search.matches(&instance);
        let counts = matches && counts_place && search::is_model(instance.class_name());
        if instance.lacks_pivot.get() || counts {
            unplaced.push(index);
            return true;
        }
        goes_on = !matches || found(&instance);
        goes_on
    })?;
    let children = paths.children(document);
    // A few of them can reach the limit; placing them all reads more at once.
    let (few, others) = unplaced.split_at(unplaced.len().min(1024));
    for models in [few, others] {
        if !goes_on || models.is_empty() {
            break;
        }
        let pivots = edit::container_pivots(document, rows, children, models)?;
        visit_rows(document, rows, models, reads(), |document, index| {
            let instance = StoreInstance::new(document, index, paths, pivots.get(&index));
            goes_on = !search.matches(&instance) || found(&instance);
            goes_on
        })?;
    }
    for (row, properties, attributes) in held.into_iter().rev() {
        document.instances[row].properties = properties;
        document.instances[row].attributes = attributes;
    }
    Ok(())
}

/// Searches one service; false where it has nothing at the scope asked for
/// and others may.
fn find_service(
    args: &FindArgs,
    find: &mut Find,
    stores: &mut Stores<'_>,
    (service, several): (&str, bool),
) -> Result<bool> {
    let mut ctx = stores.take(service, !several)?;
    let requested = args.fields.join(",");
    // A record of values alone does not say whose they are.
    let fields = match text_form_prints_fields(&requested, TextForm::Paths) {
        true => parse_requested_fields(Some(&format!("lookup,{requested}"))),
        false => parse_requested_fields(Some(&requested)),
    };
    let scope = Target {
        path: find.scope.as_deref(),
        id: (args.parent_settings_id.as_deref()).filter(|parent| !parent.trim().is_empty()),
        ordinals: high_level_path_ordinals(args.ords.as_deref())?,
        ..Target::default()
    };
    let mut search = &find.search;
    let mut roots = None;
    if scope.is_given() {
        let found = readable(&ctx, &scope)?;
        if found.is_empty() {
            if !several {
                return Err(scope.missing(&ctx.document, &ctx.settings_file));
            }
            let path = scope.path.or(scope.id).unwrap_or_default();
            find.nearest.extend(target::nearest(&ctx.document, path));
            return Ok(false);
        }
        roots = Some(found);
    } else if let Some((word, without_it)) = &find.word {
        let route = Route::of(word);
        let found = match find.is_place {
            true => target::anywhere(&ctx.document, &route, &[], Shared::Nearest).1,
            false => target::at_path(&ctx.document, &route, &[], (Start::BelowService, false)),
        };
        if !found.is_empty() {
            let paths = found.iter().take(target::LISTED).map(|row| ctx.path(*row));
            let more = found.len().saturating_sub(target::LISTED);
            let more = (more > 0).then(|| format!("{more} more"));
            let paths = paths.chain(more).collect::<Vec<_>>();
            find.roots.push(paths.join(", "));
            find.placed = true;
            search = without_it;
            roots = Some(found);
        }
    }
    let scoped = match roots {
        Some(roots) => below(ctx.paths.children(&ctx.document), roots),
        None => (0..ctx.document.instances.len()).collect(),
    };
    let mut matches = Vec::new();
    // Names and classes are read with the store, so counting them all is free.
    let reads_values = search.reads(&ctx.document, &[]).is_some();
    search_rows(
        &mut ctx.document,
        ctx.rows.as_ref(),
        &ctx.paths,
        &scoped,
        (
            search,
            find.counts.as_ref().map_or(&[], |counts| &counts.fields),
        ),
        |instance| {
            find.matched += 1;
            if let Some(counts) = &find.counts {
                counts.add(instance);
            } else if find.limit == 0 || find.printed < find.limit {
                find.printed += 1;
                matches.push(instance.index);
            } else if reads_values {
                find.stopped = true;
                return false;
            }
            true
        },
    )?;
    if let Some(word) = &find.beside
        && !find.placed
        && find.matched == 0
    {
        find.nearest.extend(target::nearest(&ctx.document, word));
    }
    if !several && !find.mode.uses_short_keys() {
        find.response = Some(high_level_response(&ctx, find.mode));
    }
    if matches.is_empty() {
        return Ok(true);
    }
    // The text lines show a match's path and class alone.
    let lines = find.lines;
    if !lines || requested != FIND_DEFAULT_FIELDS {
        ctx.fill_shown(&matches, &find.shown)?;
    }
    let projection = ctx.projection(find.mode, fields.as_ref());
    if lines {
        let row_fields =
            tree_text::row_fields(&projection, &requested, FIND_DEFAULT_FIELDS, &matches);
        let lines = matches.iter().map(|index| {
            let class_name = &ctx.document.instances[*index].class_name;
            let (names, fields) = (projection.names(*index), row_fields.get(index));
            MatchLine::new(names, class_name, fields, !row_fields.is_empty())
        });
        let lines = lines.collect::<Vec<_>>();
        find.texts.push(tree_text::match_lines(&lines));
    } else {
        let records = matches.iter().map(|index| projection.node(*index, false));
        find.records.extend(records);
    }
    Ok(true)
}

/// The instances at `roots` and all below them, in rising order.
fn below(children_by_parent: &[Vec<usize>], roots: Vec<usize>) -> Vec<usize> {
    let mut found = roots;
    let mut at = 0;
    while let Some(index) = found.get(at) {
        found.extend(&children_by_parent[*index]);
        at += 1;
    }
    found.sort_unstable();
    found.dedup();
    found
}

/// Prints what `print` gives of each target of a read, from its word, its
/// service and its instances; a wrong target costs none of the others.
fn print_targets(
    places: Vec<Sought>,
    pretty: bool,
    mut print: impl FnMut(&str, Place) -> Result<Printed>,
) -> Result<()> {
    let several = places.len() > 1;
    let mut failed = false;
    let mut texts = Vec::new();
    let mut records = Vec::new();
    for (typed, place) in places {
        match place.and_then(|place| print(&typed, place)) {
            Ok(Printed::Text(text)) => texts.push(text),
            Ok(Printed::Record(record)) => records.push(record),
            Err(error) if !several => return Err(error),
            Err(error) => {
                failed = true;
                match crate::app::output::prints_text() {
                    true => texts.push(format!("{error:#}")),
                    false => records.push(json!({ "path": typed, "error": format!("{error:#}") })),
                }
            }
        }
    }
    match records.len() {
        0 => {}
        1 if !several => print_json_output(&records.remove(0), pretty)?,
        _ => print_json_output(&Value::Array(records), pretty)?,
    }
    if !texts.is_empty() {
        println!("{}", texts.join("\n\n"));
    }
    match failed {
        true => Err(ReportedFailure.into()),
        false => Ok(()),
    }
}

enum Printed {
    Text(String),
    Record(Value),
}

pub(super) fn tree_command(mut args: TreeArgs) -> Result<()> {
    let mut more = std::mem::take(&mut args.more_targets);
    let project = args.project.clone();
    if args.target.names_nothing() {
        more = project_services(&project)?;
        if more.is_empty() {
            let loaded = config::load_project(Some(&project.project_root), None)?;
            let how = crate::project::workflows::files_to_import(&loaded)?;
            bail!(how.unwrap_or_else(|| "Nothing in it yet".to_string()));
        }
    }
    let mut stores = Stores::new(&project);
    let places = stores.read(&mut args.target, more)?;
    let several = places.len() > 1;
    let shown = shown_fields(&args.fields)?;
    let mut below = Vec::new();
    let printed = print_targets(places, args.pretty, |typed, (service, found)| {
        let ctx = stores.open(&service)?;
        let [root] = found[..] else {
            return Err(Target::path(typed).ambiguous(&ctx.document, &ctx.settings_file, &found));
        };
        let (printed, visible) = tree_of(&args, ctx, root, &shown, several)?;
        for field in shown.iter().filter(|field| field.missing().is_some()) {
            if let Some(level) = first_level_with(ctx, root, &visible, field)? {
                below.push(match level > args.depth {
                    true => format!("{}; the first with it is at --depth {level}", field.name()),
                    false => format!("{}; --limit left out the first with it", field.name()),
                });
            }
        }
        Ok(printed)
    });
    for line in below {
        eprintln!("No instance shown has {line}");
    }
    note_missing_fields(&shown);
    printed
}

/// How many levels below `root` the first instance that is not `shown` and
/// has `field` lies.
fn first_level_with(
    ctx: &mut HighLevelBytecodeContext,
    root: usize,
    shown: &HashSet<usize>,
    field: &Field,
) -> Result<Option<usize>> {
    let mut rows = below(ctx.paths.children(&ctx.document), vec![root]);
    rows.retain(|row| !shown.contains(row));
    let top = target::depth(&ctx.document, root);
    let mut level = None;
    search_rows(
        &mut ctx.document,
        ctx.rows.as_ref(),
        &ctx.paths,
        &rows,
        (&Search::new(Vec::new()), std::slice::from_ref(field)),
        |instance| {
            if field.value(instance).is_some() {
                let depth = target::depth(instance.document, instance.index) - top;
                level = Some(level.map_or(depth, |level: usize| level.min(depth)));
            }
            true
        },
    )?;
    Ok(level)
}

/// The tree of `root` as it prints, and the instances it shows.
fn tree_of(
    args: &TreeArgs,
    ctx: &mut HighLevelBytecodeContext,
    root: usize,
    shown: &[Field],
    several: bool,
) -> Result<(Printed, HashSet<usize>)> {
    let mode = OutputMode::parse(&args.output)?;
    let requested = args.fields.join(",");
    let fields = parse_requested_fields(Some(&requested));
    let of_ui = fields.as_ref().is_some_and(|fields| fields.contains("ui"));
    let tree = |limit| {
        high_level_visible_tree(
            ctx.paths.children(&ctx.document),
            root,
            args.depth,
            limit,
            |index| !of_ui || ctx.document.instances[index].class_name != "ViewportFrame",
        )
    };
    let visible = tree(args.limit.unwrap_or(usize::MAX));
    let all = match args.limit == Some(visible.len()) {
        true => tree(usize::MAX).len(),
        false => visible.len(),
    };
    let mut rows = visible.iter().copied().collect::<Vec<_>>();
    rows.sort_unstable();
    // The text tree shows names, classes and children alone.
    let lines = tree_text::prints_rows(mode, &requested, TREE_DEFAULT_FIELDS, TextForm::Tree);
    if !lines || requested != TREE_DEFAULT_FIELDS {
        ctx.fill_shown(&rows, shown)?;
    }
    let projection = ctx.projection(mode, fields.as_ref());
    if lines {
        let row_fields = tree_text::row_fields(&projection, &requested, TREE_DEFAULT_FIELDS, &rows);
        let mut text = tree_text::text_tree(
            &ctx.document,
            projection.children_by_parent,
            root,
            &visible,
            &row_fields,
        );
        if several {
            text = format!("== {}\n{text}", ctx.path(root));
        }
        if all > rows.len() {
            text += &format!("\n{} of {all} shown; --limit N shows more", rows.len());
        }
        return Ok((Printed::Text(text), visible));
    }
    let nodes = rows
        .iter()
        .map(|index| projection.search_node(*index, &visible));
    let nodes = Value::Array(nodes.collect());
    let record = if !mode.uses_short_keys() {
        let mut response = high_level_response(ctx, mode);
        let root_id = &ctx.document.instances[root].settings_id;
        insert_top_field(&mut response, mode, "rootIds", json!([root_id]));
        insert_top_field(&mut response, mode, "nodes", nodes);
        Value::Object(response)
    } else if several {
        json!({ "path": ctx.path(root), "nodes": nodes })
    } else {
        nodes
    };
    Ok((Printed::Record(record), visible))
}

pub(crate) fn stored_ui_command(args: UiArgs) -> Result<()> {
    let path = args.path();
    let known = |name: &str| {
        project_knows_service(&args.project.project_root, &args.project.src_root, name)
    };
    let in_starter_gui = path
        .as_ref()
        .is_some_and(|path| leading_service(path, known).is_none());
    tree_command(TreeArgs {
        target: HighLevelTargetArgs {
            service: in_starter_gui.then(|| "StarterGui".to_string()),
            service_or_target: path,
            ..HighLevelTargetArgs::default()
        },
        more_targets: Vec::new(),
        project: args.project,
        depth: args.depth,
        limit: Some(args.limit),
        output: "compact".to_string(),
        fields: vec!["tree,ui".to_string()],
        pretty: false,
    })
    .map_err(|error| {
        if error.is::<ReportedFailure>() {
            return error;
        }
        anyhow::anyhow!("{error:#}; with -p 1 it is read from the running client")
    })
}

pub(crate) fn inspect_command(args: InspectArgs) -> Result<()> {
    let project = args.project.clone();
    inspect_in(&mut Stores::new(&project), args)
}

fn inspect_in(stores: &mut Stores<'_>, mut args: InspectArgs) -> Result<()> {
    if let Some(depth) = args.depth {
        // The levels below an instance are what `tr` shows, so that is run.
        eprintln!("rbx in takes no --depth; this is rbx tr with --depth {depth} instead");
        return tree_command(TreeArgs {
            target: args.target,
            more_targets: args.more_targets,
            project: args.project,
            depth,
            limit: None,
            output: args.output,
            fields: vec![match args.fields.join(",") {
                fields if fields == INSPECT_DEFAULT_FIELDS => TREE_DEFAULT_FIELDS.to_string(),
                fields => format!("tree,{fields}"),
            }],
            pretty: args.pretty,
        });
    }
    let more = std::mem::take(&mut args.more_targets);
    let (root, src) = (&stores.project.project_root, &stores.project.src_root);
    let known = |name: &str| project_knows_service(root, src, name);
    let first = args.target.service_or_target.as_ref();
    let first = first.filter(|word| leading_service(word, known) == Some(word.as_str()));
    let service = args.target.service.as_ref().or(first).cloned();
    let places = stores.read(&mut args.target, more)?;
    let places = stores.with_values(service.as_deref(), places)?;
    let mode = OutputMode::parse(&args.output)?;
    let found = (places.iter()).filter_map(|((_, place), _)| place.as_ref().ok());
    for (service, ctx) in &mut stores.opened {
        let of_service = found.clone().filter(|(of, _)| of == service);
        ctx.fill(&of_service.map(|(_, found)| found[0]).collect::<Vec<_>>())?;
    }
    let shown = shown_fields(&args.fields)?;
    let mut noted = Vec::new();
    let (places, names): (Vec<_>, Vec<_>) = places.into_iter().unzip();
    let asked = (places.iter().zip(names)).filter(|((_, place), _)| place.is_ok());
    let mut asked = asked
        .map(|(_, names)| names)
        .collect::<Vec<_>>()
        .into_iter();
    let printed = print_targets(places, args.pretty, |typed, (service, found)| {
        let ctx = stores.open(&service)?;
        let first = found[0];
        let requested = match asked.next().unwrap_or_default() {
            names if names.is_empty() => args.fields.clone(),
            names => std::iter::once("path".to_string()).chain(names).collect(),
        };
        if requested == args.fields {
            ctx.fill_shown(&[first], &shown)?;
        } else {
            let named = shown_fields(&requested)?;
            ctx.fill_shown(&[first], &named)?;
            noted.extend(named);
        }
        let requested = requested.join(",");
        let fields = parse_requested_fields(Some(&requested));
        let lines = tree_text::prints_inspected(mode, &requested);
        // Siblings that share a name are shown by their first, with a line
        // saying how to pick another: asking for one of them is no failure.
        let shared = |index: &usize| {
            let (instance, first) = (
                &ctx.document.instances[*index],
                &ctx.document.instances[first],
            );
            instance.parent_index == first.parent_index && instance.name == first.name
        };
        if found.len() > 1 && !(lines && found.iter().all(shared)) {
            return Err(Target::path(typed).ambiguous(&ctx.document, &ctx.settings_file, &found));
        }
        let projection = ctx.projection(mode, fields.as_ref());
        if !lines {
            return Ok(Printed::Record(projection.node(first, true)));
        }
        let mut text = tree_text::inspect_text(&projection, first);
        let last = || ctx.path(found[found.len() - 1]);
        match found.len() {
            1 => {}
            2 => {
                text += &format!(
                    "\n2 share this name; the first is shown, the other is {}",
                    last()
                );
            }
            count => {
                text += &format!(
                    "\n{count} share this name; the first is shown, the others are {} to {}",
                    ctx.path(found[1]),
                    last()
                );
            }
        }
        Ok(Printed::Text(text))
    });
    noted.extend(shown);
    note_missing_fields(&noted);
    printed
}

/// Finds the target of `prop` and `del` in the project files, unless its path
/// was given as Studio has it.
pub(crate) fn place_editor_target(args: &mut EditorMutationArgs) -> Result<()> {
    if args.path_segments_json != "[]" {
        return Ok(());
    }
    let mut words = std::mem::take(&mut args.words).into_iter();
    let mut named = HighLevelTargetArgs {
        service: Some(std::mem::take(&mut args.service)).filter(|service| !service.is_empty()),
        service_or_target: words.next(),
        selector: BytecodeInstanceSelectorArgs {
            target: words.next(),
            settings_id: args.settings_id.take(),
            path_ordinals_json: std::mem::take(&mut args.path_ordinals_json),
            ..BytecodeInstanceSelectorArgs::default()
        },
    };
    let mut stores = Stores::new(&args.project);
    let mut places = stores.read(&mut named, Vec::new())?;
    let (typed, place) = places.remove(0);
    if !places.is_empty() {
        bail!("Give one target: SERVICE PATH or SERVICE.PATH");
    }
    let (service, found) = place?;
    let ctx = stores.open(&service)?;
    let [index] = found[..] else {
        return Err(Target::path(&typed).ambiguous(&ctx.document, &ctx.settings_file, &found));
    };
    let instance = &ctx.document.instances[index];
    if instance.parent_index.is_none() {
        bail!("Say which instance: its path after the service, as in {service}.Folder.Name");
    }
    let source_id = ctx.canonical_settings_ids_by_index.get(index);
    let source_id = source_id.cloned().flatten();
    args.settings_id = Some(source_id.unwrap_or_else(|| instance.settings_id.clone()));
    args.class_name = instance.class_name.clone();
    let path = ctx.paths.of(&ctx.document, index);
    args.path_segments_json = serde_json::to_string(&path.path_segments)?;
    args.path_ordinals_json = serde_json::to_string(&path.path_ordinals)?;
    args.service = service;
    Ok(())
}

/// What a read finds for `target`: one instance, more, or none. `Spawn3`
/// where siblings are named `Spawn` is read as the third of them.
fn readable(ctx: &HighLevelBytecodeContext, target: &Target<'_>) -> Result<Vec<usize>> {
    let found = target.matches(&ctx.document, Shared::Nearest)?;
    if let ([index], Some(path)) = (&found[..], target.path.or(target.id))
        && !target.is_as_typed(&ctx.document, *index)
    {
        eprintln!("{path} is {}", ctx.path(*index));
    }
    Ok(found)
}

/// `readable` for a target that has to be there; the service where none is
/// named.
fn read_matches(ctx: &HighLevelBytecodeContext, target: &Target<'_>) -> Result<Vec<usize>> {
    let (document, store) = (&ctx.document, ctx.settings_file.as_path());
    if !target.is_given() {
        return Ok(vec![target.find_or_service(document, store)?]);
    }
    let found = readable(ctx, target)?;
    match found[..] {
        [] => Err(target.missing(document, store)),
        [index] if target.stands_for_declared(document, store, index) => {
            Err(target.missing(document, store))
        }
        _ => Ok(found),
    }
}

/// Reads properties of the instance the words name. The end of a path that no
/// instance goes by is a property of the last one on the way: `bg Lighting
/// Ambient`, `bg Workspace.Door Size`, `bg Workspace.Door.Size`.
pub(super) fn bytecode_get_property(mut args: BytecodeGetPropertyArgs) -> Result<()> {
    let project = ProjectSourceArgs::current();
    let mut stores = Stores::new(&project);
    let word = args.selector.target.take();
    let by_option = selects_by_option(&args.selector);
    if args.input.settings_file.is_some() || by_option {
        let first = match args.input.settings_file {
            Some(_) => args.input.service_or_file.take(),
            None => None,
        };
        let mut words = first.into_iter().chain(word);
        place_read_target(&mut args.input, None, &mut args.selector.target)?;
        if !by_option {
            args.selector.target = words.next();
        }
        args.property_after_target.splice(0..0, words);
        return read_properties(args, &mut stores);
    }
    let is_name = (word.as_deref()).is_some_and(|word| !word.contains(['.', '/', '\\']));
    if word.is_some() {
        place_read_target(&mut args.input, None, &mut args.selector.target)?;
        let above = args.selector.target.take();
        args.input.service_or_file = above.or(args.input.service_or_file);
        args.selector.target = word;
    }
    place_read_target(&mut args.input, None, &mut args.selector.target)?;
    let mut of_file = None;
    if let Some(path) = &args.selector.target
        && let Ok(ctx) = opened(&mut stores, &args.input, &mut of_file)
        && (Target::path(path).matches(&ctx.document, Shared::Nearest))
            .is_ok_and(|found| found.is_empty())
        && let Ok(Some((owner, property))) = ctx.value_at(path, is_name)
    {
        args.selector.target = Some(ctx.path(owner));
        args.property_after_target.insert(0, property);
    }
    read_properties(args, &mut stores)
}

/// The store that `input` names, a file of its own in `of_file`.
fn opened<'a>(
    stores: &'a mut Stores<'_>,
    input: &BytecodeFileArgs,
    of_file: &'a mut Option<HighLevelBytecodeContext>,
) -> Result<&'a mut HighLevelBytecodeContext> {
    let (file, service) = (
        input.settings_file.as_deref(),
        input.service_or_file.as_deref(),
    );
    match project_service_input(file, service, None) {
        Some(service) => stores.open(service),
        None => {
            let read = resolve_bytecode_read_input(file, service, None)?;
            Ok(of_file.insert(HighLevelBytecodeContext::of_file(read)))
        }
    }
}

fn read_properties(args: BytecodeGetPropertyArgs, stores: &mut Stores<'_>) -> Result<()> {
    if let Some(inspect) = stored_properties_request(&args) {
        return inspect_in(stores, inspect);
    }
    let properties = get_property_names(&args)?;
    let scope = parse_property_scope(&args.scope)?;
    let target = Target::of(&args.selector)?;
    let mut of_file = None;
    let ctx = opened(stores, &args.input, &mut of_file)?;
    let index = target.find_one_or_service(&ctx.document, &ctx.settings_file, Shared::Nearest)?;
    ctx.fill(&[index])?;
    let instance = &ctx.document.instances[index];
    if (properties.iter()).any(|name| assign::places(instance, name, scope)) {
        ctx.show_places(&[index])?;
    }
    let mut values = Map::new();
    let mut missing = Vec::new();
    for property in &properties {
        let value = stored_property_value(ctx, index, property, scope);
        match value {
            Ok(value) => {
                let value = value_text::shown_payload(&value).unwrap_or(value);
                values.insert(property.clone(), value);
            }
            Err(error) if args.partial && error.to_string().contains("not found:") => {
                missing.push(property)
            }
            Err(error) => return Err(error),
        }
    }
    if args.partial {
        return print_json_output(&json!({"values":values,"missing":missing}), args.pretty);
    }
    // One property prints its value alone, as before; several print one object
    // keyed by the names as given, so one call reads a whole set.
    if let [property] = properties.as_slice() {
        let value = values
            .remove(property)
            .context("Property output is missing")?;
        return print_json_output(&value, args.pretty);
    }
    print_json_output(&Value::Object(values), args.pretty)
}

fn stored_property_value(
    ctx: &HighLevelBytecodeContext,
    index: usize,
    property: &str,
    scope: PropertyScope,
) -> Result<Value> {
    let (document, paths) = (&ctx.document, &ctx.paths);
    let (property, scope) = match property.strip_prefix('@') {
        Some(attribute) => (attribute, PropertyScope::Attribute),
        None => (property, scope),
    };
    if property.eq_ignore_ascii_case("source")
        && is_lua_source_class(&document.instances[index].class_name)
        && let Some(Some(path)) = ctx.source_paths_by_index.get(index)
        && path.exists()
    {
        let source = fs::read_to_string(path)
            .with_context(|| format!("Failed to read source mirror {}", path.display()))?;
        return Ok(json!(source));
    }
    let instance = &document.instances[index];
    let metadata = || instance_api::metadata_value(document, instance, property);
    let attribute = || search::entry(&instance.attributes, property).cloned();
    let of_class = search::ClassProperty::of(&instance.class_name, property);
    let held = |name: &str| search::entry(&instance.properties, name).map(Cow::Borrowed);
    let value = match scope {
        PropertyScope::Metadata => metadata(),
        PropertyScope::Attribute => attribute(),
        PropertyScope::Property => of_class.read(held).map(Cow::into_owned),
        PropertyScope::Auto => metadata()
            .or_else(|| of_class.held(held).map(Cow::into_owned))
            .or_else(attribute)
            .or_else(|| of_class.read(held).map(Cow::into_owned)),
    };
    if let Some(value) = value {
        let mut record = Map::from_iter([("value".to_string(), value)]);
        let path_of = |index| Some(paths.of(document, index));
        let ids = &ctx.canonical_settings_ids_by_index;
        stabilize_reference_output(document, path_of, ids, &mut record);
        return record.remove("value").context("Property output is missing");
    }
    if let Some((base, part)) = property.rsplit_once('.') {
        let whole = stored_property_value(ctx, index, base, scope)?;
        return search::part_of(&whole, part)
            .with_context(|| search::without_part(base, &whole, part));
    }
    bail!(
        "{}",
        property_not_found_message(
            &document.instances[index],
            property,
            scope,
            &path_of_names(&paths.names(document, index))
        )
    )
}

const PROPERTY_CANDIDATE_LIMIT: usize = 5;

fn property_not_found_message(
    instance: &SettingsBytecodeInstance,
    property: &str,
    scope: PropertyScope,
    path: &str,
) -> String {
    let (label, stored): (&str, Vec<&str>) = match scope {
        PropertyScope::Attribute => (
            "stored attributes include",
            instance.attributes.keys().map(String::as_str).collect(),
        ),
        PropertyScope::Auto => (
            "stored properties include",
            instance
                .properties
                .keys()
                .chain(instance.attributes.keys())
                .map(String::as_str)
                .collect(),
        ),
        _ => (
            "stored properties include",
            instance.properties.keys().map(String::as_str).collect(),
        ),
    };
    let stored = closest_property_names(property, stored);
    let mut known = if matches!(scope, PropertyScope::Auto | PropertyScope::Property) {
        closest_property_names(property, reflected_property_names(&instance.class_name))
            .into_iter()
            .filter(|name| !stored.iter().any(|seen| seen.eq_ignore_ascii_case(name)))
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let (kind, fields) = if matches!(scope, PropertyScope::Attribute) {
        ("Attribute", "attrs")
    } else {
        ("Property", "props")
    };
    let mut message = match known
        .iter()
        .position(|name| name.eq_ignore_ascii_case(property))
    {
        Some(index) => format!(
            "{} is a {} property the saved files do not hold by itself (it derives from another one, as Position does from CFrame); read it live with `rbx l --edit`",
            known.remove(index),
            instance.class_name
        ),
        None => format!("{kind} not found: {property}"),
    };
    if !stored.is_empty() {
        message.push_str(&format!("; {label} {}", stored.join(", ")));
    }
    if !known.is_empty() {
        message.push_str(&format!(
            "; {} properties include {}",
            instance.class_name,
            known.join(", ")
        ));
    }
    message.push_str(&format!(" (rbx in '{path}' -F {fields} lists all)"));
    message
}

/// Whether `class` is `ancestor` or inherits from it.
pub(crate) fn inherits(class: &str, ancestor: &str) -> bool {
    class == ancestor
        || rbx_reflection_database::get().is_ok_and(|database| {
            let class = database.classes.get(class);
            let classes = class.map(|class| database.superclasses_iter(class));
            classes
                .into_iter()
                .flatten()
                .any(|above| above.name == ancestor)
        })
}

pub(crate) fn reflected_property_names(class_name: &str) -> Vec<&'static str> {
    let Ok(database) = rbx_reflection_database::get() else {
        return Vec::new();
    };
    let Some(class) = database.classes.get(class_name) else {
        return Vec::new();
    };
    database
        .superclasses_iter(class)
        .flat_map(|class| class.properties.values())
        .filter(|property| {
            matches!(
                property.kind,
                rbx_reflection::PropertyKind::Canonical { .. }
            )
        })
        .map(|property| property.name)
        .collect()
}

/// Up to five names close to `wanted`: case-insensitive substring matches
/// first, then the smallest edit distance, ties by name. A name that shares
/// a long prefix (AssetType for AssetId) counts as well.
pub(crate) fn closest_property_names<'a>(
    wanted: &str,
    names: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    let wanted_lower = wanted.to_ascii_lowercase();
    let distance_limit = (wanted_lower.len() / 2).max(2);
    let prefix_limit = (wanted_lower.len() / 2).max(3);
    let mut spelled = HashMap::<String, &str>::new();
    for name in names {
        let kept = spelled.entry(name.to_ascii_lowercase()).or_insert(name);
        *kept = name.min(kept);
    }
    let mut ranked = Vec::new();
    for (lower, name) in spelled {
        let substring = lower.contains(&wanted_lower)
            || lower.len() >= prefix_limit && wanted_lower.contains(&lower);
        let distance = edit_distance(&wanted_lower, &lower);
        let shared_prefix = wanted_lower
            .bytes()
            .zip(lower.bytes())
            .take_while(|(left, right)| left == right)
            .count();
        if substring || distance <= distance_limit || shared_prefix >= prefix_limit {
            ranked.push((!substring, distance, name));
        }
    }
    ranked.sort_unstable();
    ranked
        .into_iter()
        .take(PROPERTY_CANDIDATE_LIMIT)
        .map(|(_, _, name)| name.to_string())
        .collect()
}

/// How many letters added, dropped, changed or swapped with the next one make
/// `right` of `left`.
pub(crate) fn edit_distance(left: &str, right: &str) -> usize {
    let left = left.chars().collect::<Vec<_>>();
    let right = right.chars().collect::<Vec<_>>();
    let mut before = vec![0; right.len() + 1];
    let mut previous = (0..=right.len()).collect::<Vec<_>>();
    let mut current = vec![0; right.len() + 1];
    for row in 0..left.len() {
        current[0] = row + 1;
        for column in 0..right.len() {
            let substitution = previous[column] + usize::from(left[row] != right[column]);
            let mut least = substitution
                .min(previous[column + 1] + 1)
                .min(current[column] + 1);
            if row > 0 && column > 0 && left[row - 1..=row] == [right[column], right[column - 1]] {
                least = least.min(before[column - 1] + 1);
            }
            current[column + 1] = least;
        }
        std::mem::swap(&mut before, &mut previous);
        std::mem::swap(&mut previous, &mut current);
    }
    previous[right.len()]
}

fn selects_by_option(selector: &BytecodeInstanceSelectorArgs) -> bool {
    selector.settings_id.is_some()
        || selector.index.is_some()
        || selector.name.is_some()
        || selector.class_name.is_some()
        || selector.path_segments_json.is_some()
}

/// A `bg SERVICE [TARGET]` call that names no property, as the `in SERVICE
/// TARGET -F props` (or `attrs`) call that lists the stored ones. A store file
/// (`-f`) still needs a property.
pub(crate) fn stored_properties_request(args: &BytecodeGetPropertyArgs) -> Option<InspectArgs> {
    let names_property = !args.property.is_empty() || !args.property_after_target.is_empty();
    let service = args.input.service_or_file.as_deref()?;
    if names_property
        || args.input.settings_file.is_some()
        || bytecode_input_looks_like_settings_file(service)
    {
        return None;
    }
    let attributes = matches!(
        parse_property_scope(&args.scope),
        Ok(PropertyScope::Attribute)
    );
    Some(InspectArgs {
        target: HighLevelTargetArgs {
            service_or_target: Some(service.to_string()),
            service: None,
            selector: args.selector.clone(),
        },
        more_targets: Vec::new(),
        project: ProjectSourceArgs::current(),
        output: "compact".to_string(),
        fields: vec![if attributes { "attrs" } else { "props" }.to_string()],
        depth: None,
        pretty: args.pretty,
    })
}

/// The property names a `bg` call asks for, from `-p` flags and the words
/// after the target, in the order given and without repeats.
pub(crate) fn get_property_names(args: &BytecodeGetPropertyArgs) -> Result<Vec<String>> {
    let mut properties = Vec::new();
    let given = (args.property.iter()).chain(&args.property_after_target);
    for property in given.flat_map(|names| names.split(',')) {
        if !properties.iter().any(|name| name == property) {
            properties.push(property.to_string());
        }
    }
    if !properties.is_empty() {
        return Ok(properties);
    }
    bail!("Name the property to read from the store file: -p PROPERTY")
}

/// The value a class gives a property an instance does not store, under the
/// name Studio saves it.
pub(crate) fn reflected_property_default(class_name: &str, name: &str) -> Option<(String, Value)> {
    if ["Source", "Name", "ClassName", "Parent"]
        .iter()
        .any(|key| name.eq_ignore_ascii_case(key))
    {
        return None;
    }
    let database = rbx_reflection_database::get().ok()?;
    let class = database.classes.get(class_name)?;
    let logical_name = rbx_logical_property_name(database, class_name, name)?;
    if let Some((_, migration)) = legacy_property_migration(database, class_name, logical_name) {
        let saved = migration.new_property_names();
        let (saved_name, value) = reflected_property_default(class_name, saved.first()?)?;
        let name = if saved.len() == 1 {
            saved_name
        } else {
            logical_name.to_string()
        };
        return Some((name, value));
    }
    let property = rbx_property_descriptor(database, class_name, logical_name)?;
    let descriptor =
        rbx_model_property_descriptor(database, class_name, property.name).unwrap_or(property);
    let value = database
        .find_default_property(class, descriptor.name)
        .or_else(|| database.find_default_property(class, property.name))
        .and_then(|default| {
            rbx_variant_to_settings_json(
                default,
                Some(descriptor),
                database,
                &BytecodeModelImportRefs::default(),
            )
        })
        .or_else(|| {
            matches!(
                descriptor.data_type,
                RbxDataType::Value(RbxVariantType::Ref)
            )
            .then_some(Value::Null)
        })?;
    Some((logical_name.to_string(), value))
}

/// The Workspace's viewport camera belongs to Studio: every comparison and
/// pull leaves it alone, so an edit stored on it would never reach Studio.
fn reject_viewport_camera_edit(document: &SettingsBytecode, index: usize) -> Result<()> {
    let instance = &document.instances[index];
    if instance.class_name != "Camera" {
        return Ok(());
    }
    let marked =
        crate::settings::equivalence::is_reconciliation_protected_workspace_camera(document, index);
    let unmarked_root_camera = instance.parent_index.is_some_and(|parent| {
        let root = &document.instances[parent];
        root.parent_index.is_none()
            && root.class_name == "Workspace"
            && !root.properties.contains_key("CurrentCamera")
    });
    if marked || unmarked_root_camera {
        bail!(
            "{} is the Workspace viewport camera, which Studio owns; Renium does not sync it, so its properties cannot be set in the store",
            instance.name
        );
    }
    Ok(())
}

/// The read-only link targets of the project a store belongs to. Nothing is
/// enforced without a project, without links or when packages are overridden.
pub(crate) fn store_link_enforcement(
    settings_file: &Path,
    override_packages: bool,
) -> Result<LinkEnforcement> {
    let _span = crate::app::profile::span("package links read");
    let Some(loaded) = config::try_load_project(None, settings_file.parent())? else {
        return Ok(LinkEnforcement::default());
    };
    let mut links = match override_packages {
        true => LinkEnforcement::default(),
        false => build_loaded_package_enforcement(&loaded, false)?,
    };
    links.file_values = config::FileValues::of(&loaded, settings_file);
    Ok(links)
}

/// Refuses a store edit at or inside a read-only link target, as the
/// projected commands and pushes do. An edit that puts an instance under a
/// parent (an add, a copy, a move) passes that parent.
pub(crate) fn reject_read_only_link_edit(
    links: &LinkEnforcement,
    document: &SettingsBytecode,
    settings_file: &Path,
    index: usize,
) -> Result<()> {
    if !links.is_active() {
        return Ok(());
    }
    let path = &instance_paths(document, settings_file, &[index])[0];
    check_link_path(links, path, false)
}

/// Refuses an edit of the instance at `path` when it is at or inside a
/// read-only link target; with `subtree`, for an edit that removes, renames
/// or moves it, also when it holds one: each of them changes what the link's
/// path leads to.
pub(crate) fn check_link_path(
    links: &LinkEnforcement,
    path: &EditorInstancePath,
    subtree: bool,
) -> Result<()> {
    let (names, ordinals) = (&path.path_segments, &path.path_ordinals);
    let service = names.first().map_or("", String::as_str);
    match subtree {
        true => links.reject_read_only_package_subtree(service, names, ordinals),
        false => links.reject_read_only_package_path(service, names, ordinals),
    }
}

/// Where the instances at `rows` of a store stand in the place, in the order
/// of `rows`.
pub(crate) fn instance_paths(
    document: &SettingsBytecode,
    settings_file: &Path,
    rows: &[usize],
) -> Vec<EditorInstancePath> {
    let paths = edit::studio_paths(document, settings_file, rows);
    let named = |row: &usize| EditorInstancePath {
        path_segments: vec![document.instances[*row].name.clone()],
        path_ordinals: vec![1],
        ..Default::default()
    };
    (rows.iter())
        .map(|row| paths.get(row).cloned().unwrap_or_else(|| named(row)))
        .collect()
}

/// Refuses a store edit of an instance that Roblox or a package owns: a
/// PackageLink and the Workspace viewport camera.
pub(crate) fn reject_owned_instance(document: &SettingsBytecode, index: usize) -> Result<()> {
    reject_package_link_instance_mutation(document, index, "edited")?;
    reject_viewport_camera_edit(document, index)
}

/// How a store edit keeps one property of an instance.
struct StoredPropertyForm {
    /// The name the value is stored under.
    name: String,
    /// The name is the logical name of a Roblox property, which replaces
    /// every other spelling of it in the store.
    logical: bool,
    /// The store already held the property under another name than the
    /// requested one.
    requested_differs: bool,
    /// The name Studio saved the property under before its successor, which
    /// the store no longer holds beside it.
    replaces: Option<String>,
    /// What Studio saves of the same value under other names; a null is
    /// removed.
    also: Vec<(String, Value)>,
}

impl StoredPropertyForm {
    /// Drops what `instance` holds of the property under other names, which
    /// would outlive the edit, and gives it the values saved beside this one.
    /// Returns the names of all of these.
    fn settle(&self, instance: &mut SettingsBytecodeInstance) -> Vec<String> {
        let spelled = |name: &String, other: &String| name.eq_ignore_ascii_case(other);
        let mut others = Vec::new();
        instance.properties.retain(|name, _| {
            let other = self.logical && *name != self.name && spelled(name, &self.name)
                || self.replaces.iter().any(|old| spelled(name, old))
                || self.also.iter().any(|(also, _)| spelled(name, also));
            if other {
                others.push(name.clone());
            }
            !other
        });
        let kept = self.also.iter().filter(|(_, value)| !value.is_null());
        instance.properties.extend(kept.cloned());
        others.extend(self.also.iter().map(|(name, _)| name.clone()));
        others
    }
}

/// The successor Studio saves a content id under (an Animation's AnimationId
/// as AnimationContent): the name a capture gives the store, with the same
/// text as its value.
pub(crate) fn content_successor(class_name: &str, logical: &str) -> Option<String> {
    let database = rbx_reflection_database::get().ok()?;
    let (_, migration) = legacy_property_migration(database, class_name, logical)?;
    let [successor] = migration.new_property_names() else {
        return None;
    };
    let probe = rbx_dom_weak::types::Variant::ContentId(String::new().into());
    matches!(
        migration.perform(&probe),
        Ok(rbx_dom_weak::types::Variant::Content(_))
    )
    .then(|| (*successor).to_string())
}

/// The other name of a Decal's texture: Studio holds one value under
/// TextureContent and ColorMapContent, and a capture stores both.
pub(crate) fn decal_texture_mirror(class_name: &str, stored: &str) -> Option<&'static str> {
    let mirror = match stored {
        "TextureContent" => "ColorMapContent",
        "ColorMapContent" => "TextureContent",
        _ => return None,
    };
    let database = rbx_reflection_database::get().ok()?;
    crate::rbx::decode::rbx_reflection_class_is_a(database, class_name, "Decal").then_some(mirror)
}

/// The name one property of the instance at `index` is stored under, with
/// `value` turned into its stored form: a Roblox property takes its logical
/// name and typed value, and a property or an attribute name a push cannot
/// set is refused. The flag says the stored name differs from the requested
/// one, and the names are those of the other properties it changed.
fn stored_property_edit(
    document: &mut SettingsBytecode,
    index: usize,
    property: &str,
    value: &mut Value,
    scope: PropertyScope,
) -> Result<(String, bool, Vec<String>)> {
    let form = stored_property_form(document, index, property, value, scope)?;
    let others = form.settle(&mut document.instances[index]);
    Ok((form.name, form.requested_differs, others))
}

/// The form `stored_property_edit` gives a property and its value, for an
/// edit that is checked before the store changes.
fn stored_property_form(
    document: &SettingsBytecode,
    index: usize,
    property: &str,
    value: &mut Value,
    scope: PropertyScope,
) -> Result<StoredPropertyForm> {
    let instance = &document.instances[index];
    if matches!(scope, PropertyScope::Auto | PropertyScope::Property)
        && instance.parent_index.is_none()
        && crate::editor::review::is_externally_managed_editor_property(
            &instance.name,
            &instance.class_name,
            std::slice::from_ref(&instance.name),
            property,
        )
    {
        bail!(
            "{}",
            crate::editor::review::externally_managed_property_error(&instance.name, property)
        );
    }
    if instance.class_name == "Lighting"
        && names_property(instance, property, scope)
        && property.eq_ignore_ascii_case("Technology")
        && instance.properties.contains_key("LightingStyle")
        && !value.is_null()
    {
        bail!(
            "Studio does not take Lighting.Technology in this place, which has LightingStyle in its stead; set that: `rbx bs Lighting LightingStyle=Realistic` (or Soft)"
        );
    }
    validate_auto_property_name(document, index, property, scope)?;
    let canonical_property = canonical_stored_property_name(document, index, property, scope)?;
    let logical_property =
        if names_property(instance, property, scope) && !property.eq_ignore_ascii_case("source") {
            let database =
                rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
            rbx_logical_property_name(database, &instance.class_name, property).map(str::to_string)
        } else {
            None
        };
    let mut successor = None;
    let mut also = Vec::new();
    if let Some(logical) = logical_property.as_deref() {
        also = crate::rbx::encode::stored_property_values(
            &instance.class_name,
            logical,
            std::mem::take(value),
        )?;
        let (saved, stored) = also.remove(0);
        *value = stored;
        successor = (saved != logical).then_some(saved);
    }
    let requested_differs = canonical_property.is_some() || successor.is_some();
    let logical = logical_property.is_some();
    let replaces = successor.as_ref().and(logical_property.clone());
    let name = successor
        .or(logical_property)
        .or(canonical_property)
        .unwrap_or_else(|| property.to_string());
    // A null removes the attribute, which no name rules out.
    let sets_attribute = match scope {
        PropertyScope::Attribute => true,
        PropertyScope::Auto => !names_property(instance, property, scope),
        PropertyScope::Metadata | PropertyScope::Property => false,
    };
    if sets_attribute {
        let current = instance.attributes.get(&name);
        let given = std::mem::take(value);
        *value = crate::rbx::encode::typed_store_attribute_value(&name, current, given)?;
        if !value.is_null() {
            ensure_settable_attribute_name(&name)?;
        }
    }
    Ok(StoredPropertyForm {
        name,
        logical,
        requested_differs,
        replaces,
        also,
    })
}

pub(super) fn bytecode_set_property(mut args: BytecodeSetPropertyArgs) -> Result<()> {
    let words = args.selector.target.take().into_iter();
    let words = words.chain(std::mem::take(&mut args.more_targets));
    let (assigned, words): (Vec<_>, Vec<_>) = words.partition(|word| assign::is_assignment(word));
    args.property.extend(assigned);
    let mut targets = place_store_words(&mut args.input, None, words, true)?;
    if args.input.service_or_file.is_none() && args.input.settings_file.is_none() {
        let assigned = args.property.iter().find_map(|text| {
            leading_service(text, target::known_here)?;
            let dot = text.split('=').next()?.rfind('.')?;
            Some((&text[..dot], &text[dot + 1..]))
        });
        if let Some((path, given)) = assigned {
            bail!("{NO_TARGET}, then the property: `rbx bs {path} {given}`");
        }
    }
    let query = args.where_query.take();
    if targets.len() > 1
        && query.is_none()
        && !args.ground
        && parse_property_scope(&args.scope)? == PropertyScope::Auto
    {
        let (assignments, _) = parse_set_assignments(&args)?;
        let props = assignments.into_iter().collect::<Map<_, _>>();
        let across = add_batch::run_across_services(
            args.input.service_or_file.as_deref(),
            &targets,
            |path| json!({ "op": "set", "path": path, "props": props }),
            (args.push, args.override_packages),
        )?;
        if let Some(result) = across {
            return print_json_output(&result, args.pretty);
        }
    }
    if targets.len() > 1 || query.is_some() || args.ground {
        return set_property_of_several(args, &targets, query.as_deref());
    }
    args.selector.target = targets.pop();
    let (result, studio, edits) = set_property_outcome(args.clone())?;
    finish_set_property(args, result, studio, edits)
}

/// The assignments of a `bs` call, each a property name and its value: one
/// `-p NAME` with a value flag, or `-p NAME=VALUE` for each property. The flag
/// says the values came inline.
fn parse_set_assignments(args: &BytecodeSetPropertyArgs) -> Result<(Vec<(String, Value)>, bool)> {
    if !args.property.iter().any(|name| name.contains('=')) {
        let [name] = args.property.as_slice() else {
            bail!("Give one -p NAME with a value flag, or -p NAME=VALUE for each property");
        };
        let value = parse_cli_value(
            name,
            args.value_json.as_deref(),
            args.value_str.as_deref(),
            args.value_num,
            args.value_bool,
            args.value_null,
        )?;
        return Ok((vec![(name.clone(), value)], false));
    }
    if args.value_json.is_some()
        || args.value_str.is_some()
        || args.value_num.is_some()
        || args.value_bool.is_some()
        || args.value_null
    {
        bail!("Give values as -p NAME=VALUE or with one -p NAME and a value flag, not both");
    }
    let mut assignments = args
        .property
        .iter()
        .map(|assignment| {
            let (name, value) = assignment
                .split_once('=')
                .with_context(|| format!("-p {assignment} needs NAME=VALUE"))?;
            Ok((name.to_string(), given(value)))
        })
        .collect::<Result<Vec<_>>>()?;
    assignments.sort_by_key(|(name, _)| !assign::is_class(name));
    Ok((assignments, true))
}

/// `Assets::settle_all` of the assignments of a `bs` call.
fn settle_assets(
    args: &BytecodeSetPropertyArgs,
    assignments: &mut [(String, Value)],
) -> Result<Vec<String>> {
    let mark = match parse_property_scope(&args.scope)? {
        PropertyScope::Attribute => "@",
        _ => "",
    };
    let given = assignments.iter_mut();
    Assets::settle_all(given.map(|(name, value)| (format!("{mark}{name}"), value)))
}

/// What the assignments to one instance print as: the one outcome of
/// `-p NAME` with a value flag, or for `-p NAME=VALUE` the names set, the
/// changed paths and where the instance is.
fn assignments_result(
    mut outcomes: Vec<Value>,
    assignments: &[String],
    inline_values: bool,
) -> Value {
    if !inline_values {
        return outcomes.swap_remove(0);
    }
    let names = assignments
        .iter()
        .map(|assignment| {
            let named = assignment.split_once('=');
            assign::split_sign(named.map_or(assignment, |(name, _)| name)).0
        })
        .collect::<Vec<_>>();
    let mut combined = json!({ "ok": true, "set": names });
    for outcome in &outcomes {
        for key in [
            "changedPaths",
            "settingsFile",
            "settingsId",
            "pathSegments",
            "pathOrdinals",
            "moved",
        ] {
            if let Some(value) = outcome.get(key) {
                combined[key] = value.clone();
            }
        }
    }
    add_attribute_types(&mut combined, &outcomes);
    combined
}

/// Adds the types the new attributes of `outcomes` got.
fn add_attribute_types<'a>(result: &mut Value, outcomes: impl IntoIterator<Item = &'a Value>) {
    let types = outcomes.into_iter();
    let types = types.filter_map(|outcome| outcome.get("attributeTypes")?.as_object());
    for (name, kind) in types.flatten() {
        result["attributeTypes"][name] = kind.clone();
    }
}

/// Pushes the edited instance when asked, with its read-back, and prints.
fn finish_set_property(
    args: BytecodeSetPropertyArgs,
    mut result: Value,
    studio: add_batch::StudioPrep,
    mut edits: Edits,
) -> Result<()> {
    if args.push {
        let document = std::mem::take(&mut edits.document);
        if result.get("settingsId").is_none() {
            let (settings_file, _) = resolve_bytecode_cli_settings_file(
                args.input.settings_file.as_deref(),
                args.input.service_or_file.as_deref(),
                None,
            )?;
            let index = Target::of(&args.selector)?.find_or_service(&document, &settings_file)?;
            result["settingsId"] = json!(document.instances[index].settings_id);
        }
        let (edited, read) = edits.split();
        let edit = edit::EditPush {
            studio,
            edited,
            slow_import: args.slow_import,
        };
        edit::push_stored_instance_reading(&mut result, &document, &read, edit)?;
        rayon::spawn(move || drop(document));
    }
    let placed = placed_path(&mut result, false);
    note_requires(&mut result, &placed, args.push)?;
    print_json_output(&result, args.pretty)
}

/// How many matches of a `--where` edit are read back; the push itself checks
/// every value it writes.
const WHERE_READ_BACK_LIMIT: usize = 64;

/// The instances of one store an edit changed, as its push sends them.
pub(crate) struct PushedMatches<'a> {
    pub(crate) settings_file: &'a Path,
    pub(crate) ids: &'a [String],
}

impl PushedMatches<'_> {
    /// Pushes them together, after what `studio` renames and moves first, and
    /// reads them back; the answer shows the ones that differ.
    pub(crate) fn push(
        self,
        result: &mut Value,
        studio: add_batch::StudioPrep,
        mut edits: Edits,
        slow_import: bool,
    ) -> Result<()> {
        let stored = std::mem::take(&mut edits.document);
        let (edited, read) = edits.split();
        let edit = edit::EditPush {
            studio,
            edited,
            slow_import,
        };
        let places = edit.places();
        let edited = self.ids.iter().collect::<HashSet<_>>();
        let indices = (0..stored.instances.len())
            .filter(|index| edited.contains(&stored.instances[*index].settings_id))
            .take(WHERE_READ_BACK_LIMIT)
            .collect::<Vec<_>>();
        let paths = instance_paths(&stored, self.settings_file, &indices);
        let sent = (self.settings_file, &stored);
        let Some(studio) = edit.send(result, sent, Vec::new(), (&paths, &read))? else {
            return Ok(());
        };
        let rows = studio.as_array().map_or(&[][..], Vec::as_slice);
        let verdicts = (rows.iter().zip(&paths).zip(&indices))
            .map(|((row, path), index)| {
                let stored = &stored.instances[*index];
                edit::read_back_verifies(row, (&path.path_segments, places), stored, &read)
            })
            .collect::<Vec<_>>();
        let differs = (rows.iter().zip(&verdicts))
            .filter(|(_, verdict)| **verdict == Some(false))
            .map(|(row, _)| row)
            .take(EXAMPLES)
            .collect::<Vec<_>>();
        let push = &mut result["push"];
        let refuted = !differs.is_empty() || rows.len() < paths.len() || push["verified"] == false;
        if refuted || !verdicts.contains(&None) {
            if let Some(push) = push.as_object_mut() {
                push.remove("verified");
            }
            result["verified"] = json!(!refuted);
        }
        if !differs.is_empty() {
            result["studio"] = json!(differs);
        }
        edit::note_elsewhere(result, rows, &paths);
        if let Some(row) = indices.first() {
            let class = &stored.instances[*row].class_name;
            edit::note_unread(result, class, &read.properties);
        }
        rayon::spawn(move || drop(stored));
        Ok(())
    }
}

/// `bs` with several targets, or with `--where` for every instance under the
/// target (the whole service without one) that matches the query; `--push`
/// sends them together, and `studio` holds those that differ there.
fn set_property_of_several(
    mut args: BytecodeSetPropertyArgs,
    targets: &[String],
    query: Option<&str>,
) -> Result<()> {
    let (mut assignments, inline_values) = match args.ground {
        true => (Vec::new(), true),
        false => parse_set_assignments(&args)?,
    };
    let told = settle_assets(&args, &mut assignments)?;
    let named = targets.iter().map(String::as_str).collect::<Vec<_>>();
    let named = query.is_none().then_some(named.as_slice());
    let stores = EditedStores::lock(&args, named, &assignments)?;
    let settings_file = stores.edited.clone();
    let (mut document, rows) = read_whole_store(&settings_file)?;
    let service = bytecode_service_name(&document, &settings_file, &stores.service_hint);
    let mut result = json!({ "ok": true });
    let mut edited = if let Some(query) = query {
        let ([_] | []) = targets else {
            bail!("--where edits what matches under one target; give one");
        };
        args.selector.target = targets.first().cloned();
        let scope = Target::of(&args.selector)?.find_or_service(&document, &settings_file)?;
        let mut matched = where_matches(&mut document, rows, &service, scope, query)?;
        let property_scope = parse_property_scope(&args.scope)?;
        let parent = assignments.iter().find(|(name, _)| {
            is_structural_property(name, property_scope) && name.eq_ignore_ascii_case("parent")
        });
        if let Some((_, parent)) = parent {
            let parent = Reads::Open.read(parent.clone())?;
            let parent = instance_api::resolve_parent_index(&document, &parent)?;
            retain_moving(&document, &mut matched, parent);
            if let (Some(parent), true) = (parent, matched.is_empty()) {
                bail!(
                    "Everything under {} that matches '{query}' is in {} already",
                    place_text(&document, &settings_file, scope),
                    place_text(&document, &settings_file, parent)
                );
            }
        }
        result["where"] = json!(query);
        result["scope"] = json!(place_text(&document, &settings_file, scope));
        result["matched"] = json!(matched.len());
        matched
    } else {
        if Target::of(&args.selector)?.is_given() {
            bail!("Give the targets after the service or one with an option, not both");
        }
        let mut found = Vec::new();
        let mut refusals = Refusals::default();
        for (position, target) in targets.iter().enumerate() {
            match Target::id(target).find(&document, &settings_file) {
                Ok(index) if found.contains(&index) => {}
                Ok(index) => found.push(index),
                Err(error) => refusals.add(position, "", &error),
            }
        }
        refusals.check()?;
        found
    };
    let mut shifts = Vec::new();
    if args.ground {
        ensure!(
            !edited.is_empty(),
            "--ground takes what to set down: `rbx bs {service} Map.Props.Bench --ground`, or a folder for what stands out in it"
        );
        let paths = target::place_texts(&document, &settings_file, &edited);
        let moves = ground::moves(&settings_file, &paths, query.is_some(), &mut result)?;
        if moves.is_empty() {
            return print_json_output(&result, args.pretty);
        }
        edited = (moves.iter())
            .map(|(path, _)| Target::path(path).find(&document, &settings_file))
            .collect::<Result<_>>()?;
        let shift = |(_, by)| ("Position.Y+=".to_string(), json!(by));
        shifts = moves.into_iter().map(shift).collect();
    }
    let mut paths = instance_paths(&document, &settings_file, &edited);
    let ids = edited
        .iter()
        .map(|&index| document.instances[index].settings_id.clone())
        .collect::<Vec<_>>();
    let own = |item| shifts.get(item).map(std::slice::from_ref);
    let edits = (ids.iter().enumerate())
        .map(|(item, id)| (Edited::Id(id), own(item).unwrap_or(&assignments)))
        .collect::<Vec<_>>();
    let (mut outcomes, studio, noted) = set_store_properties(&args, stores, &edits)?;
    let mut stands = Vec::with_capacity(paths.len());
    for (path, set) in paths.iter_mut().zip(&outcomes) {
        let now = set.iter().find_map(|outcome| {
            Some(EditorInstancePath {
                path_segments: edit::path_segments_from_value(outcome.get("pathSegments")?)?,
                path_ordinals: edit::path_ordinals_from_value(outcome.get("pathOrdinals")?)?,
                settings_id: path.settings_id.clone(),
            })
        });
        stands.push(now.is_none());
        if let Some(now) = now {
            *path = now;
        }
    }
    let store_paths = StorePaths::of_store(&settings_file);
    let shared = |item: usize, level| {
        stands[item] && store_paths.shares_name(&document, edited[item], level)
    };
    let (instances, left_out) = listed_paths(&paths, EXAMPLES, shared);
    // One write covers them all, so the outcome of the first names the
    // properties set and every changed path.
    let outcome = assignments_result(outcomes[0].clone(), &args.property, inline_values);
    if !args.ground {
        result["instances"] = json!(instances);
        result["set"] = match outcome.get("set") {
            Some(names) => names.clone(),
            None => json!([outcome["property"]]),
        };
    }
    result["changedPaths"] = outcome["changedPaths"].clone();
    result["settingsFile"] = json!(settings_file);
    add_attribute_types(&mut result, outcomes.iter().flatten());
    note_settled(&mut result, told);
    if left_out > 0 && !args.ground {
        result["truncated"] = json!(true);
        result["leftOut"] = json!(left_out);
    }
    let moved = (outcomes.iter())
        .filter_map(|set| {
            set.iter()
                .find_map(|outcome| outcome.get("moved")?.as_u64())
        })
        .reduce(|sum, count| sum + count);
    if let Some(moved) = moved.filter(|_| !args.ground) {
        result["moved"] = json!(moved);
    }
    if args.push {
        let edited = PushedMatches {
            settings_file: &settings_file,
            ids: &ids,
        };
        edited.push(&mut result, studio, noted, args.slow_import)?;
    }
    let placed = (outcomes.iter_mut().flatten())
        .flat_map(|outcome| placed_path(outcome, false))
        .collect::<Vec<_>>();
    note_requires(&mut result, &placed, args.push)?;
    print_json_output(&result, args.pretty)
}

/// Renames every instance under the scope that matches `query` and whose name
/// contains `from`, replacing `from` with `to`; one push covers them all and
/// the read-back judges `verified`. A rename that would change a read-only
/// link refuses the call before anything is written, unless packages are
/// overridden.
pub(crate) fn bytecode_rename_where(
    settings_file: PathBuf,
    scope_settings_id: Option<String>,
    query: &str,
    from: &str,
    to: &str,
    push: bool,
    override_packages: bool,
) -> Result<()> {
    if from.is_empty() {
        bail!("--replace FROM must not be empty");
    }
    let args = BytecodeSetPropertyArgs {
        more_targets: Vec::new(),
        slow_import: false,
        where_query: None,
        input: BytecodeFileArgs::settings_file(settings_file.clone()),
        selector: BytecodeInstanceSelectorArgs::by_settings_id(None),
        property: vec!["Name".to_string()],
        value_json: None,
        value_str: None,
        value_num: None,
        value_bool: None,
        value_null: false,
        scope: "metadata".to_string(),
        ground: false,
        // Every rename is checked against the read-only links below.
        override_packages: true,
        push,
        pretty: false,
    };
    let stores = EditedStores::lock(&args, None, &[("Name".to_string(), Value::Null)])?;
    let (mut document, rows) = read_whole_store(&settings_file)?;
    let service = bytecode_service_name(&document, &settings_file, "");
    let scope = Target {
        id: scope_settings_id.as_deref(),
        ..Target::default()
    };
    let scope = scope.find_or_service(&document, &settings_file)?;
    let matched = where_matches(&mut document, rows, &service, scope, query)?;
    let renamed = |index: &usize| {
        let name = &document.instances[*index].name;
        let to = name.replace(from, to);
        (to != *name).then_some((*index, to))
    };
    let (rows, names): (Vec<_>, Vec<_>) = matched.iter().filter_map(renamed).unzip();
    if rows.is_empty() {
        bail!(
            "No instance under {} matching '{query}' has '{from}' in its name",
            place_text(&document, &settings_file, scope)
        );
    }
    let paths = instance_paths(&document, &settings_file, &rows);
    check_link_paths(&settings_file, &paths, override_packages)?;
    let ids = (rows.iter())
        .map(|&row| document.instances[row].settings_id.clone())
        .collect::<Vec<_>>();
    let named = (names.iter())
        .map(|name| [("Name".to_string(), json!(name))])
        .collect::<Vec<_>>();
    let edits = (ids.iter().zip(&named))
        .map(|(id, name)| (Edited::Id(id), name.as_slice()))
        .collect::<Vec<_>>();
    let (mut outcomes, studio, noted) = set_store_properties(&args, stores, &edits)?;
    let placed = (outcomes.iter_mut().flatten())
        .flat_map(|outcome| placed_path(outcome, false))
        .collect::<Vec<_>>();
    // One write covers every rename, so each outcome lists every changed path.
    let changed_paths = outcomes
        .first()
        .and_then(|outcome| outcome.first())
        .and_then(|outcome| outcome.get("changedPaths"))
        .cloned()
        .unwrap_or_default();
    let lines = listed(&names.iter().zip(&paths).collect::<Vec<_>>());
    let left_out = (lines.iter().skip(EXAMPLES).map(|line| line.items.len())).sum::<usize>();
    let renamed = (lines.into_iter().take(EXAMPLES))
        .map(|line| json!({ "from": line.path(unshared), "to": names[line.items[0]] }))
        .collect::<Vec<_>>();
    let mut result = json!({
        "ok": true,
        "where": query,
        "scope": place_text(&document, &settings_file, scope),
        "matched": matched.len(),
        "renamed": renamed,
        "set": ["Name"],
        "changedPaths": changed_paths,
        "settingsFile": settings_file,
    });
    if left_out > 0 {
        result["truncated"] = json!(true);
        result["leftOut"] = json!(left_out);
    }
    if push {
        let matches = PushedMatches {
            settings_file: &settings_file,
            ids: &ids,
        };
        matches.push(&mut result, studio, noted, false)?;
    }
    note_requires(&mut result, &placed, push)?;
    print_json_output(&result, false)
}

/// The ids of the instances under the one with the id `scope` that match
/// `query`, for a move into another store. One that would change a read-only
/// link refuses the call, unless packages are overridden.
pub(crate) fn matched_to_move(
    settings_file: &Path,
    scope: &str,
    query: &str,
    override_packages: bool,
) -> Result<Vec<String>> {
    let (mut document, rows) = read_whole_store(settings_file)?;
    let service = bytecode_service_name(&document, settings_file, "");
    let scope = Target::id(scope).find(&document, settings_file)?;
    let mut matched = where_matches(&mut document, rows, &service, scope, query)?;
    retain_moving(&document, &mut matched, None);
    let paths = instance_paths(&document, settings_file, &matched);
    check_link_paths(settings_file, &paths, override_packages)?;
    let ids = matched.iter().map(|&row| &document.instances[row]);
    Ok(ids.map(|instance| instance.settings_id.clone()).collect())
}

/// Leaves of `matched` what a move under `parent` takes: no match below
/// another, which goes with that one, and none that is, holds or is in the
/// parent.
fn retain_moving(document: &SettingsBytecode, matched: &mut Vec<usize>, parent: Option<usize>) {
    let above = |index: usize| {
        let parent_of = |index: &usize| document.instances[*index].parent_index;
        std::iter::successors(parent_of(&index), parent_of)
    };
    let stays = (parent.into_iter())
        .flat_map(|parent| std::iter::once(parent).chain(above(parent)))
        .collect::<HashSet<_>>();
    let moves = (matched.iter().copied())
        .filter(|index| !stays.contains(index))
        .collect::<HashSet<_>>();
    matched.retain(|index| {
        let goes_along = |above: usize| moves.contains(&above) || Some(above) == parent;
        moves.contains(index) && !above(*index).any(goes_along)
    });
}

/// `check_link_path` with what is below them, for each of `paths`.
fn check_link_paths(
    settings_file: &Path,
    paths: &[EditorInstancePath],
    override_packages: bool,
) -> Result<()> {
    let links = store_link_enforcement(settings_file, override_packages)?;
    let mut refusals = Refusals::default();
    for (position, path) in paths.iter().enumerate() {
        if let Err(error) = check_link_path(&links, path, true) {
            refusals.add(position, "", &error);
        }
    }
    refusals.check()
}

/// The property Studio saves in place of one it derives: the CFrame for a part
/// of it (`cframe_of_part`), and TimeOfDay for Lighting's ClockTime.
pub(crate) fn property_derived_from(class_name: &str, property: &str) -> Option<&'static str> {
    edit::cframe_of_part(class_name, property).or_else(|| {
        let is_clock = class_name == "Lighting" && property.eq_ignore_ascii_case("clocktime");
        is_clock.then_some("TimeOfDay")
    })
}

/// Properties Studio derives rather than saves become the saved property
/// (`property_derived_from`). A null gives them the value of a new instance.
pub(crate) fn fold_derived_property(
    document: &mut SettingsBytecode,
    index: usize,
    property: &mut String,
    value: &mut Value,
    scope: PropertyScope,
) -> Result<()> {
    let instance = &mut document.instances[index];
    if !names_property(instance, property, scope) {
        return Ok(());
    }
    let Some(saved) = property_derived_from(&instance.class_name, property) else {
        return Ok(());
    };
    let held = instance.properties.get(saved);
    let new = match property.to_ascii_lowercase().as_str() {
        "axis" => json!([1, 0, 0]),
        "secondaryaxis" => json!([0, 1, 0]),
        _ => json!([0, 0, 0]),
    };
    *value = match saved {
        _ if value.is_null() && (saved == "TimeOfDay" || held.is_none()) => Value::Null,
        "TimeOfDay" => edit::time_of_day_from_hours(value)?,
        _ if value.is_null() => edit::cframe_with_part(held, property, &new)?,
        _ => edit::cframe_with_part(held, property, value)?,
    };
    instance
        .properties
        .retain(|name, _| !name.eq_ignore_ascii_case(property));
    *property = saved.to_string();
    Ok(())
}

/// Whether `name` is a property of the instance: with the scope `auto` it is an
/// attribute where the class has no such property and the instance has the
/// attribute.
fn names_property(instance: &SettingsBytecodeInstance, name: &str, scope: PropertyScope) -> bool {
    match scope {
        PropertyScope::Property => true,
        PropertyScope::Auto => {
            (instance.attributes.keys()).all(|held| !held.eq_ignore_ascii_case(name))
                || rbx_reflection_database::get().is_ok_and(|database| {
                    rbx_logical_property_name(database, &instance.class_name, name).is_some()
                })
        }
        PropertyScope::Metadata | PropertyScope::Attribute => false,
    }
}

/// The store indices under `scope_index` (every instance when the scope is
/// the service root) that match a `--where` query. A store read by its rows
/// gives each instance the values the query compares while it is matched
/// (`visit_rows`), and `document` holds after what it held before. A query
/// that nothing matches is refused.
pub(crate) fn where_matches(
    document: &mut SettingsBytecode,
    rows: Option<RowReader>,
    service: &str,
    scope_index: usize,
    query: &str,
) -> Result<Vec<usize>> {
    let test = Test::query(query)?;
    let test = test.with_context(|| format!("--where needs a query: {}", search::FORMS))?;
    let search = Search::new(vec![test]);
    let paths = StorePaths::default();
    let whole_service = editor_service_root_index(document, service) == Some(scope_index);
    let under_scope = |index: usize| {
        let mut cursor = document.instances[index].parent_index;
        while let Some(parent) = cursor {
            if parent == scope_index {
                return true;
            }
            cursor = document.instances[parent].parent_index;
        }
        false
    };
    let scoped = (0..document.instances.len())
        .filter(|&index| index != scope_index && (whole_service || under_scope(index)))
        .collect::<Vec<_>>();
    let mut matched = Vec::new();
    search_rows(
        document,
        rows.as_ref(),
        &paths,
        &scoped,
        (&search, &[]),
        |instance| {
            matched.push(instance.index);
            true
        },
    )?;
    matched.sort_unstable();
    search.check(!matched.is_empty())?;
    if matched.is_empty() {
        let scope = path_of_names(&paths.names(document, scope_index));
        let hint = search
            .hint()
            .map_or_else(String::new, |hint| format!("; {hint}"));
        bail!("No instance under {scope} matches '{query}'{hint}");
    }
    Ok(matched)
}

/// A `bs` edit as its result: one `-p NAME` with a value flag, or several
/// `-p NAME=VALUE`, applied to the selected instance. Beside it are what a push
/// renames and moves in the open place first and what it then sends.
pub(crate) fn set_property_outcome(
    mut args: BytecodeSetPropertyArgs,
) -> Result<(Value, add_batch::StudioPrep, Edits)> {
    place_store_target(&mut args.input, None, &mut args.selector.target)?;
    let (mut assignments, inline_values) = parse_set_assignments(&args)?;
    let told = settle_assets(&args, &mut assignments)?;
    let target = Target::of(&args.selector)?;
    let named = target.path.or(target.id).into_iter().collect::<Vec<_>>();
    let named = (target.is_given() != named.is_empty()).then_some(named.as_slice());
    let stores = EditedStores::lock(&args, named, &assignments)?;
    let edits = [(Edited::Selected(&args.selector), assignments.as_slice())];
    let (mut outcomes, studio, noted) = set_store_properties(&args, stores, &edits)?;
    let mut result = assignments_result(outcomes.swap_remove(0), &args.property, inline_values);
    note_settled(&mut result, told);
    Ok((result, studio, noted))
}

/// A rename or a move: references to the instance and its descendants carry
/// their paths, so every store of the project is rewritten with them.
fn is_structural_property(property: &str, scope: PropertyScope) -> bool {
    matches!(scope, PropertyScope::Auto | PropertyScope::Metadata)
        && (property.eq_ignore_ascii_case("name") || property.eq_ignore_ascii_case("parent"))
}

/// The store at `settings_file` and the project's other stores, each file
/// once (`first_of_each_file`), the edited one as `settings_file` spells it.
/// An edit that renames, moves or removes instances locks them all, since
/// any of them may hold a reference it has to update.
pub(crate) fn project_store_files(settings_file: &Path) -> Result<BTreeSet<PathBuf>> {
    let _span = crate::app::profile::span("project stores listed");
    let mut files = vec![settings_file.to_path_buf()];
    if let Some(source_root) = crate::project::storage::source_root_of(settings_file) {
        files.extend(crate::project::storage::stores_beside(&source_root)?);
    }
    Ok(first_of_each_file(files).into_iter().collect())
}

/// Of `paths`, the first that names each file. A store is listed under two
/// spellings where the disk takes both for one file, as it does for a service
/// folder in another letter case than its store; read and written as two
/// stores, the one written last would undo the other's edit. A path the disk
/// tells nothing about stays.
pub(crate) fn first_of_each_file(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let first = |path: &PathBuf| identity(path).map_or(true, |identity| seen.insert(identity));
    paths.into_iter().filter(first).collect()
}

/// The instance an edit of a store changes.
enum Edited<'a> {
    Selected(&'a BytecodeInstanceSelectorArgs),
    Id(&'a str),
}

/// The store an edit of properties changes, locked from before its instances
/// are looked up until its files are written.
struct EditedStores {
    edited: PathBuf,
    service_hint: String,
    /// The edited store, and every other of the project where it renames or
    /// moves instances.
    locked: BTreeSet<PathBuf>,
    locks: HeldStores,
    structural: bool,
}

impl EditedStores {
    /// Locks the stores an edit of `targets` changes, of the service itself
    /// where there are none, or of what a query finds.
    fn lock(
        args: &BytecodeSetPropertyArgs,
        targets: Option<&[&str]>,
        assignments: &[(String, Value)],
    ) -> Result<Self> {
        let names = || assignments.iter().map(|(property, _)| property);
        let (edited, service_hint) = resolve_bytecode_cli_settings_file(
            args.input.settings_file.as_deref(),
            args.input.service_or_file.as_deref(),
            None,
        )?;
        if let Some(targets) = targets {
            missing::add_engine_instances(&edited, targets, args.push)?;
        }
        let scope = parse_property_scope(&args.scope)?;
        let structural = names().any(|property| is_structural_property(property, scope));
        let locked = if structural {
            project_store_files(&edited)?
        } else {
            BTreeSet::from([edited.clone()])
        };
        let locks = lock_existing_service_stores(locked.iter().map(PathBuf::as_path))?;
        Ok(Self {
            edited,
            service_hint,
            locked,
            locks,
            structural,
        })
    }
}

/// Applies to each edited instance of one store its assignments and returns
/// one result per instance and assignment. The instances are resolved before
/// anything changes and the files are written once, after every assignment
/// was accepted; a refusal names all that is wrong and leaves them untouched.
///
/// The second value is what the edit renamed and moved, taken from the store
/// as it was under the edit's lock. A push pairs the store with Studio by
/// path, so it applies that to the open place first; otherwise it would
/// create a copy at the new path and leave the original. The third is what
/// the push then sends.
fn set_store_properties(
    args: &BytecodeSetPropertyArgs,
    stores: EditedStores,
    edits: &[(Edited<'_>, &[(String, Value)])],
) -> Result<(Vec<Vec<Value>>, add_batch::StudioPrep, Edits)> {
    let EditedStores {
        edited: settings_file,
        service_hint,
        locked: locked_stores,
        locks,
        structural,
    } = stores;
    let assigned = || edits.iter().flat_map(|(_, assignments)| assignments.iter());
    let scope = parse_property_scope(&args.scope)?;
    // An edit that may change a script path reads the store by its instances,
    // each script with what its path depends on; any other edit keeps the
    // columns of a store of an older version. Either way the edited instances
    // take their values.
    let paths_change = structural
        || assigned().any(|(property, _)| {
            property_affects_source_path(scope, property) || property.eq_ignore_ascii_case("source")
        });
    let (mut document, mut stored) = if paths_change {
        read_store_for_structure(&settings_file, ScriptFiles::TakenIn)?
    } else {
        let _span = crate::app::profile::span("store read for values");
        read_store_for_edit(&settings_file, read_for_property_edit(&settings_file)?)?
    };
    let service = bytecode_service_name(&document, &settings_file, &service_hint);
    let by_id = (edits
        .iter()
        .any(|(edited, _)| matches!(edited, Edited::Id(_))))
    .then(|| document.instances.iter().enumerate())
    .into_iter()
    .flatten()
    .map(|(row, instance)| (instance.settings_id.as_str(), row))
    .collect::<HashMap<_, _>>();
    let indices = (edits.iter())
        .map(|(edited, _)| match edited {
            Edited::Id(id) => by_id.get(id).copied().context("No matching instance"),
            Edited::Selected(selector) => {
                Target::of(selector)?.find_or_service(&document, &settings_file)
            }
        })
        .collect::<Result<Vec<_>>>()?;
    for (name, value) in edits
        .first()
        .map_or(&[][..], |(_, assignments)| *assignments)
    {
        let mut scaled = indices.clone();
        scaled.retain(|index| assign::scales(&document.instances[*index], name, scope));
        if !scaled.is_empty() {
            let (_, sign) = assign::split_sign(name);
            return Err(assign::scale_refusal(
                &document,
                Some(&settings_file),
                &scaled,
                sign,
                value,
            ));
        }
    }
    let materialized = crate::app::profile::span("edited rows read");
    let placed = (indices.iter().zip(edits))
        .filter(|(index, (_, assignments))| {
            let instance = &document.instances[**index];
            (assignments.iter()).any(|(name, _)| assign::places(instance, name, scope))
        })
        .map(|(index, _)| *index)
        .collect::<Vec<_>>();
    let mut rows = indices.clone();
    for (index, (_, assignments)) in indices.iter().zip(edits) {
        let class_name = &document.instances[*index].class_name;
        let in_world = |name: &str| assign::place_in_world(class_name, name).is_some();
        if (assignments.iter()).any(|(name, _)| in_world(name)) {
            rows.extend(assign::carriers(&document, Some(*index)));
        }
    }
    if !placed.is_empty() {
        let children = settings_children_by_parent(&document);
        for index in placed {
            collect_settings_subtree_preorder(&children, index, &mut rows);
        }
    }
    stored.materialize(&mut document, &rows)?;
    drop(materialized);
    let referring = if structural {
        let _span = crate::app::profile::span("references read for moves");
        references::read_for_moves(
            (&settings_file, &service),
            (&mut document, &mut stored),
            &indices,
            locked_stores.iter().filter(|path| **path != settings_file),
        )?
    } else {
        BTreeMap::new()
    };
    let links = store_link_enforcement(&settings_file, args.override_packages)?;
    let mut edit = StorePropertyEdit {
        settings_file: &settings_file,
        service: &service,
        service_dir: crate::project::storage::source_directory(&settings_file),
        scope,
        links: &links,
        document,
        stored,
        by_instances: paths_change,
        referring,
        references: references::ReferencedStores::default(),
        before: None,
        moved: HashSet::new(),
        children: None,
        parent: None,
        sources: Vec::new(),
        store_edited: false,
        edits: Edits::new(args.push),
    };
    let assigning = crate::app::profile::span("property assignments");
    let mut applied = Vec::with_capacity(indices.len());
    let mut refusals = Refusals::default();
    let linked = match links.is_active() {
        true => instance_paths(&edit.document, &settings_file, &indices),
        false => Vec::new(),
    };
    // What a shifted Model or Folder holds goes along with it.
    let shifted = match assigned().any(|(name, _)| assign::shifts(name)) {
        true => indices.iter().copied().collect::<HashSet<_>>(),
        false => HashSet::new(),
    };
    for (position, (&index, (_, assignments))) in indices.iter().zip(edits).enumerate() {
        let owned = reject_owned_instance(&edit.document, index).and_then(|()| {
            let path = linked.get(position);
            path.map_or(Ok(()), |path| check_link_path(&links, path, false))
        });
        if let Err(error) = owned {
            refusals.add(position, "", &error);
            continue;
        }
        let mut outcomes = Vec::with_capacity(assignments.len());
        let carried = !shifted.is_empty() && edit.is_carried(index, &shifted);
        for (property, value) in *assignments {
            if carried && assign::shifts(property) {
                outcomes.push(AppliedAssignment::moved(index, property.clone(), 0));
                continue;
            }
            match edit.apply(index, property, value.clone()) {
                Ok(outcome) => outcomes.push(outcome),
                Err(error) => refusals.add(position, "", &error),
            }
        }
        applied.push(outcomes);
    }
    if edits.len() > 1 {
        refusals.name(|refused| {
            let rows = refused.into_iter().map(|position| indices[position]);
            target::place_texts(
                &edit.document,
                edit.settings_file,
                &rows.collect::<Vec<_>>(),
            )
        });
    }
    // One assignment to many instances is refused for much the same reason.
    refusals.check_first(10)?;
    drop(assigning);
    let finished = edit.finish(applied);
    locks.release();
    finished
}

/// One store's document while a `bs` call edits it in memory.
struct StorePropertyEdit<'a> {
    settings_file: &'a Path,
    service: &'a str,
    service_dir: PathBuf,
    scope: PropertyScope,
    links: &'a LinkEnforcement,
    document: SettingsBytecode,
    /// The store's file as the edit read it, with the values of the instances
    /// the document holds without theirs.
    stored: RetainedPropertyColumns,
    /// Whether the edit may change a script path, and so read the store by
    /// its instances.
    by_instances: bool,
    /// The project's other stores as such an edit reads them, by service and
    /// with their files.
    referring: BTreeMap<String, references::ReferringStore>,
    /// The stores the written references point into.
    references: references::ReferencedStores,
    /// The document and its script paths before the first assignment that
    /// changes a script path.
    before: Option<(SettingsBytecode, Vec<Option<PathBuf>>)>,
    /// The renamed and moved instances with their descendants.
    moved: HashSet<usize>,
    /// The children of each instance, as the assignments so far leave them.
    children: Option<Vec<Vec<usize>>>,
    /// The last parent given, and its row.
    parent: Option<(Value, usize)>,
    /// The script sources to write, by instance index.
    sources: Vec<(usize, String)>,
    store_edited: bool,
    edits: Edits,
}

/// One accepted assignment, kept for its result.
struct AppliedAssignment {
    index: usize,
    /// The requested name, after a derived property was folded.
    requested: String,
    /// The name the value is stored under; a script source goes to its file
    /// and has none.
    stored: Option<String>,
    requested_differs: bool,
    structural: bool,
    /// How many parts the place given to a Model or a Folder moved.
    moved: Option<usize>,
    guessed: Option<String>,
}

impl AppliedAssignment {
    fn moved(index: usize, place: String, parts: usize) -> Self {
        Self {
            index,
            stored: Some(place.clone()),
            requested: place,
            requested_differs: false,
            structural: false,
            moved: Some(parts),
            guessed: None,
        }
    }
}

impl StorePropertyEdit<'_> {
    /// Whether a Model or a Folder of `shifted` holds the instance at `index`.
    fn is_carried(&self, index: usize, shifted: &HashSet<usize>) -> bool {
        let parent = |index: &usize| self.document.instances[*index].parent_index;
        std::iter::successors(parent(&index), parent).any(|above| {
            shifted.contains(&above)
                && edit::places_container(&self.document.instances[above], "Position")
        })
    }

    /// The instance at `index` and those below it.
    fn subtree(&mut self, index: usize) -> Vec<usize> {
        let children =
            (self.children).get_or_insert_with(|| settings_children_by_parent(&self.document));
        let mut subtree = Vec::new();
        collect_settings_subtree_preorder(children, index, &mut subtree);
        subtree
    }

    fn check_links(&self, index: usize, subtree: bool) -> Result<()> {
        if !self.links.is_active() {
            return Ok(());
        }
        let path = &instance_paths(&self.document, self.settings_file, &[index])[0];
        check_link_path(self.links, path, subtree)
    }

    fn apply(&mut self, index: usize, property: &str, value: Value) -> Result<AppliedAssignment> {
        let structural = is_structural_property(property, self.scope);
        if structural {
            target::reject_mapped_root(&self.document, self.settings_file, index)?;
        }
        let placed = assign::places(&self.document.instances[index], property, self.scope);
        let rows = match placed {
            true => {
                self.check_links(index, true)?;
                self.subtree(index)
            }
            false => vec![index],
        };
        let assigned = assign::assign(&mut self.document, &rows, property, value, self.scope)?;
        let (property, (stored, live), mut value, scope, others, requested_differs, guessed) =
            match assigned {
                Assigned::Moved {
                    place,
                    pivot,
                    parts,
                    rows,
                } => {
                    (self.edits).note_place(&self.document, index, (place, &pivot), &rows);
                    self.store_edited = true;
                    return Ok(AppliedAssignment::moved(index, place.to_string(), parts));
                }
                Assigned::Value {
                    named,
                    stored,
                    live,
                    value,
                    scope,
                    others,
                    renamed,
                    guessed,
                } => (
                    named,
                    (stored, live),
                    value,
                    scope,
                    others,
                    renamed,
                    guessed,
                ),
            };
        (self.links.file_values).reject(&self.document, index, [&property, &stored], scope)?;
        let own = (self.settings_file, &self.document);
        let holder = references::Holder {
            row: index,
            property: &stored,
            early: false,
        };
        let unresolved = self.references.qualify(&mut value, own, holder)?;
        references::Unresolved::check(unresolved)?;
        if matches!(self.scope, PropertyScope::Auto | PropertyScope::Metadata)
            && matches!(property.as_str(), "Name" | "ClassName" | "Parent")
            && is_protected_engine_container(&self.document, index)
        {
            bail!(
                "{} metadata is read-only",
                self.document.instances[index].name
            );
        }
        if property == "Source" && scope == PropertyScope::Property {
            let source = value.as_str().context("Source must be a string")?;
            let class_name = &self.document.instances[index].class_name;
            if script_file_names(class_name).is_none() {
                bail!("{class_name} is not a Lua source container");
            }
            self.sources.push((index, source.to_string()));
            let id = &self.document.instances[index].settings_id;
            self.edits.note(id, [property.clone()]);
            return Ok(AppliedAssignment {
                index,
                requested: property,
                stored: None,
                requested_differs: false,
                structural: false,
                moved: None,
                guessed: None,
            });
        }
        if structural {
            self.check_links(index, true)?;
            let subtree = self.subtree(index);
            self.moved.extend(subtree);
            if let ("Name", Value::String(name)) = (stored.as_str(), &mut value) {
                let class_name = &self.document.instances[index].class_name;
                let given = std::mem::take(name);
                *name = name_without_file_ending(class_name, given, &self.service_dir)?;
            }
        }
        if self.before.is_none() && property_affects_source_path(scope, &stored) {
            let _span = crate::app::profile::span("edit before kept");
            let source_paths =
                build_editor_source_paths_by_index(&self.document, self.service, &self.service_dir);
            self.before = Some((self.document.copied(), source_paths));
        }
        let reparents = structural && stored == "Parent";
        if reparents {
            let parent = match self.parent.take() {
                Some((given, row)) if given == value => Some(row),
                _ => instance_api::resolve_parent_index(&self.document, &value)?,
            };
            let given = std::mem::replace(&mut value, json!(parent));
            self.parent = parent.map(|row| (given, row));
        }
        let from = self.document.instances[index].parent_index;
        instance_api::set_instance_property(&mut self.document, index, &stored, value, scope)?;
        let id = &self.document.instances[index].settings_id;
        (self.edits).note_value(id, (&stored, &live), others, scope);
        if structural {
            self.references.forget_own();
        }
        if reparents && let Some(parent) = self.document.instances[index].parent_index {
            if let (Some(children), Some(from)) = (&mut self.children, from) {
                children[from].retain(|child| *child != index);
                let place = children[parent].partition_point(|child| *child < index);
                children[parent].insert(place, index);
            }
            self.check_links(parent, false)?;
        }
        self.store_edited = true;
        Ok(AppliedAssignment {
            index,
            requested: property,
            stored: Some(stored),
            requested_differs,
            structural,
            moved: None,
            guessed,
        })
    }

    /// Writes the store, the script files and the references to renamed and
    /// moved instances in one step, then gives each assignment its result.
    fn finish(
        mut self,
        mut applied: Vec<Vec<AppliedAssignment>>,
    ) -> Result<(Vec<Vec<Value>>, add_batch::StudioPrep, Edits)> {
        let ordering = crate::app::profile::span("edit order");
        if let Some((before_document, _)) = &self.before
            && let Some(moved_to) =
                instance_api::order_reparented_instances_last(&mut self.document, before_document)
        {
            self.moved = self.moved.iter().map(|index| moved_to[*index]).collect();
            for (index, _) in &mut self.sources {
                *index = moved_to[*index];
            }
            for assignment in applied.iter_mut().flatten() {
                assignment.index = moved_to[assignment.index];
            }
        }
        drop(ordering);
        let moving = crate::app::profile::span("edit script moves");
        let mut writes = BTreeMap::new();
        let mut removals = Vec::new();
        let source_paths = match &self.before {
            Some((before_document, source_paths_before)) => collect_source_path_updates(
                &SourcePathsBefore::of_edit(
                    (before_document, &self.document),
                    &self.service_dir,
                    source_paths_before,
                )?,
                &self.document,
                self.service,
                &self.service_dir,
                &mut writes,
                &mut removals,
            )?,
            None if self.sources.is_empty() => Vec::new(),
            None => {
                build_editor_source_paths_by_index(&self.document, self.service, &self.service_dir)
            }
        };
        let mut written_sources = HashMap::new();
        for (index, source) in &self.sources {
            let source_path = source_paths
                .get(*index)
                .and_then(Clone::clone)
                .with_context(|| {
                    format!(
                        "Could not resolve source file path for {}",
                        self.document.instances[*index].name
                    )
                })?;
            writes.insert(source_path.clone(), source.clone().into_bytes());
            written_sources.insert(*index, source_path);
        }
        drop(moving);
        let mut followed = false;
        if !self.moved.is_empty() {
            let _span = crate::app::profile::span("references followed");
            let own_service = crate::project::storage::store_key(self.settings_file)
                .context("Service settings path has no service name")?;
            let placed = references::PlacedStores::beside(self.settings_file);
            let version = self.document.version;
            let own = std::mem::replace(
                &mut self.document,
                SettingsBytecode {
                    version,
                    instances: Vec::new(),
                },
            );
            let mut documents = BTreeMap::from([(own_service.clone(), own)]);
            let mut stores = BTreeMap::new();
            for (service, store) in std::mem::take(&mut self.referring) {
                documents.insert(service.clone(), store.document);
                stores.insert(service, (store.file, store.stored));
            }
            let edited = self
                .before
                .iter()
                .map(|(before_document, _)| (own_service.clone(), before_document))
                .collect();
            let mut changed_services =
                references::follow_edited_references(&edited, &mut documents, &placed);
            changed_services.extend(canonicalize_settings_references_for_moves(
                &mut documents,
                &references::MovedRows::within(&own_service, std::mem::take(&mut self.moved)),
                &placed,
            ));
            for changed_service in changed_services {
                match stores.get(&changed_service) {
                    Some((file, stored)) => {
                        let document = &documents[&changed_service];
                        writes.insert(file.clone(), stored.encode(document)?);
                    }
                    None => followed = documents.contains_key(&changed_service),
                }
            }
            self.document = (documents.remove(&own_service))
                .context("The edited store left the reference update")?;
            rayon::spawn(move || drop((documents, stores)));
        }
        let (document, stored) = (&self.document, &self.stored);
        let encode = || {
            let _span = crate::app::profile::span("edited store encode");
            match self.by_instances {
                true => stored.encode_restructured(document),
                false => stored.encode(document),
            }
        };
        let changed = (self.before.as_ref()).map(|(before, _)| {
            add_batch::ChangedStore::alone(self.settings_file, before, document)
        });
        let prepare = || {
            let _span = crate::app::profile::span("studio prep");
            add_batch::StudioPrep::between(changed.as_slice())
        };
        let is_edited = self.store_edited || followed;
        let (encoded, mut studio) = rayon::join(|| is_edited.then(encode).transpose(), prepare);
        if let Some(encoded) = encoded? {
            writes.insert(self.settings_file.to_path_buf(), encoded);
        }
        let folders = FolderSpellings::respell(&writes, &removals, &[]);
        let changed_paths = folders.changed_paths(&writes, &removals);
        studio.write_files(&folders, writes, &removals)?;
        let structural = (applied.iter().flatten())
            .filter(|assignment| assignment.structural)
            .map(|assignment| assignment.index)
            .collect::<Vec<_>>();
        let paths = edit::studio_paths(&self.document, self.settings_file, &structural);
        let from = self
            .before
            .as_ref()
            .map_or_else(HashMap::new, |(before, _)| {
                let ids = structural
                    .iter()
                    .map(|index| &self.document.instances[*index].settings_id);
                edit::stored_paths(before, self.settings_file, &ids.collect())
            });
        let results = applied
            .iter()
            .map(|outcomes| {
                outcomes
                    .iter()
                    .map(|assignment| {
                        let mut result = json!({
                            "ok": true,
                            "settingsFile": self.settings_file,
                            "property": assignment.stored.as_ref().unwrap_or(&assignment.requested),
                            "changedPaths": changed_paths,
                        });
                        if assignment.stored.is_none() {
                            let path = written_sources.get(&assignment.index);
                            result["sourcePath"] =
                                json!(path.map(|path| folders.spelled(path, true)));
                        }
                        if let Some(moved) = assignment.moved {
                            result["moved"] = json!(moved);
                        }
                        if let Some(guessed) = &assignment.guessed {
                            result["attributeTypes"] = json!({ &assignment.requested: guessed });
                        }
                        if assignment.requested_differs {
                            result["requestedProperty"] = json!(assignment.requested);
                        }
                        if assignment.structural {
                            let index = assignment.index;
                            let instance = &self.document.instances[index];
                            let path = paths.get(&index);
                            result["settingsId"] = json!(instance.settings_id);
                            result["name"] = json!(instance.name);
                            result["className"] = json!(instance.class_name);
                            result["pathSegments"] = json!(path.map(|path| &path.path_segments));
                            result["pathOrdinals"] = json!(path.map(|path| &path.path_ordinals));
                            result["from"] = json!(from.get(&instance.settings_id));
                        }
                        result
                    })
                    .collect()
            })
            .collect();
        let Self {
            document,
            stored,
            before,
            mut edits,
            ..
        } = self;
        edits.keep_document(document);
        rayon::spawn(move || drop((stored, before)));
        Ok((results, studio, edits))
    }
}

pub(super) fn bytecode_apply_property_batch(args: BytecodeApplyPropertyBatchArgs) -> Result<()> {
    let loaded = load_structural_project(None, &args.project_root)?;
    let link_enforcement = build_loaded_package_enforcement(&loaded, args.override_packages)?;
    let input = fs::read_to_string(&args.input)
        .with_context(|| format!("Failed to read {}", args.input.display()))?;
    let entries = serde_json::from_str::<Vec<BytecodePropertyBatchEntry>>(&input)
        .with_context(|| format!("Invalid property batch {}", args.input.display()))?;
    if entries.is_empty() {
        return print_json_output(
            &json!({"ok": true, "applied": 0, "filtered": 0, "changedPaths": [], "sourcePaths": []}),
            false,
        );
    }
    let filter_direction = match args.direction.trim().to_ascii_lowercase().as_str() {
        "studio-to-files" | "studio" => config::FilterDirection::StudioToFiles,
        "files-to-studio" | "files" => config::FilterDirection::FilesToStudio,
        value => bail!(
            "Unknown property batch direction '{value}'; expected studio-to-files or files-to-studio"
        ),
    };

    let mut services = entries
        .iter()
        .map(|entry| entry.service.trim().to_string())
        .collect::<BTreeSet<_>>();
    if services.remove("") {
        bail!("Property batch service cannot be empty");
    }
    for service in &services {
        validate_filesystem_instance_name(service, "service")?;
    }
    let mut result = if config::project_requires_temporary_stage(&loaded)? {
        let service_list = services.iter().cloned().collect::<Vec<_>>();
        let stage =
            ExportProjectStage::create(&loaded.root, &loaded.project.source_root, &service_list)?;
        let mut result = apply_property_batch_to_root(
            &loaded,
            &stage.import_project_root,
            entries,
            &services,
            filter_direction,
            &link_enforcement,
        )?;
        if let (Some(stage_loaded), Some(stage_projection)) =
            (stage.loaded.as_ref(), stage.projection.as_ref())
        {
            let mut sources = config::StagedSources::of(stage_loaded)?;
            for (_, source_path) in &mut result.source_paths {
                let relative = source_path
                    .strip_prefix(stage_projection.root())
                    .with_context(|| {
                        format!(
                            "Projected source path {} is outside {}",
                            source_path.display(),
                            stage_projection.root().display()
                        )
                    })?;
                let canonical = sources.source_of(relative)?;
                let canonical_relative = canonical.strip_prefix(&stage.project_root)?;
                *source_path = loaded.root.join(canonical_relative);
            }
        }
        stage.finish_projection(true)?;
        if let Some(note) = stage.unheld_note() {
            bail!(note);
        }
        let operations = stage.preview_operations(&loaded.root)?;
        result.changed_paths = operations
            .iter()
            .filter_map(|operation| operation.get("path").and_then(Value::as_str))
            .map(|path| loaded.root.join(path))
            .collect();
        let published = stage.publish(&loaded.root, false)?;
        let source = &loaded.project.source_root;
        record_published_files(&loaded.root, source, &published)?;
        result
    } else {
        let projection = config::stage_project(&loaded)?;
        apply_property_batch_to_root(
            &loaded,
            projection.root(),
            entries,
            &services,
            filter_direction,
            &link_enforcement,
        )?
    };
    result.changed_paths.sort();
    result.changed_paths.dedup();
    result.source_paths.sort_by_key(|entry| entry.0);
    print_json_output(
        &json!({
            "ok": true,
            "applied": result.applied,
            "filtered": result.filtered,
            "changedPaths": result.changed_paths,
            "sourcePaths": result.source_paths.into_iter().map(|(entry_index, path)| {
                json!({
                    "entryIndex": entry_index,
                    "path": path,
                })
            }).collect::<Vec<_>>(),
        }),
        false,
    )
}

fn resolve_property_batch_entries(
    entries: Vec<BytecodePropertyBatchEntry>,
    documents: &BTreeMap<String, BytecodePropertyBatchDocument>,
) -> Result<Vec<ResolvedBytecodePropertyBatchEntry>> {
    let mut resolved = Vec::with_capacity(entries.len());
    for (entry_index, entry) in entries.into_iter().enumerate() {
        let service = entry.service.trim().to_string();
        let state = documents
            .get(&service)
            .with_context(|| format!("Missing service settings for {service}"))?;
        if entry.property.eq_ignore_ascii_case("classname") {
            bail!("ClassName is read-only");
        }
        let scope = parse_property_scope(&entry.scope)?;
        let settings_id = entry
            .settings_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let instance_index = if let Some(settings_id) = settings_id {
            state
                .settings_id_indices
                .get(settings_id)
                .copied()
                .with_context(|| format!("No matching instance id: {settings_id}"))?
        } else {
            if entry.path_segments.first().map(String::as_str) != Some(service.as_str()) {
                bail!("Property batch path must start with service {service}");
            }
            let path = json!(entry.path_segments).to_string();
            let target = Target {
                path: Some(&path),
                ordinals: entry.path_ordinals.clone(),
                ..Target::default()
            };
            target.find(&state.document, &state.settings_file)?
        };
        let instance = &state.document.instances[instance_index];
        reject_package_link_instance_mutation(&state.document, instance_index, "edited")?;
        if !entry.class_name.trim().is_empty() && instance.class_name != entry.class_name {
            bail!(
                "Class mismatch for {}: expected {}, found {}",
                instance.settings_id,
                entry.class_name,
                instance.class_name
            );
        }
        if entry.property == "Source" && !is_lua_source_class(&instance.class_name) {
            bail!("Source is only valid for Lua source containers");
        }
        if matches!(scope, PropertyScope::Auto | PropertyScope::Metadata)
            && matches!(entry.property.as_str(), "ClassName" | "Parent")
            && is_protected_engine_container(&state.document, instance_index)
        {
            bail!("{} metadata is read-only", instance.name);
        }
        let mut value = entry.value;
        let form = stored_property_form(
            &state.document,
            instance_index,
            &entry.property,
            &mut value,
            scope,
        )?;
        resolved.push(ResolvedBytecodePropertyBatchEntry {
            entry_index,
            service,
            instance_index,
            scope,
            form,
            value,
        });
    }
    Ok(resolved)
}

fn apply_non_source_batch_entries(
    documents: &mut BTreeMap<String, SettingsBytecode>,
    entries: &[ResolvedBytecodePropertyBatchEntry],
) -> Result<()> {
    for entry in entries {
        if entry.form.name == "Source" {
            continue;
        }
        let document = documents
            .get_mut(&entry.service)
            .context("Property batch service disappeared")?;
        entry.apply(document)?;
    }
    Ok(())
}

fn validate_property_batch_entries(
    documents: &BTreeMap<String, BytecodePropertyBatchDocument>,
    entries: &[ResolvedBytecodePropertyBatchEntry],
) -> Result<()> {
    for entry in entries {
        if entry.form.name == "Source" && !entry.value.is_string() {
            bail!("Source must be a string");
        }
    }
    let mut validation_documents = documents
        .iter()
        .map(|(service, state)| (service.clone(), state.document.clone()))
        .collect();
    apply_non_source_batch_entries(&mut validation_documents, entries)
}

fn evaluate_property_batch_filters(
    loaded: &config::LoadedProject,
    filter_direction: config::FilterDirection,
    document: &SettingsBytecode,
    service: &str,
    instance_index: usize,
    entries: &[ResolvedBytecodePropertyBatchEntry],
) -> Result<(bool, Vec<bool>)> {
    let instance = document
        .instances
        .get(instance_index)
        .context("Property batch candidate instance disappeared")?;
    let paths = build_editor_instance_paths(document, service);
    let path_segments = &paths
        .get(instance_index)
        .and_then(Option::as_ref)
        .context("Could not resolve final instance path")?
        .path_segments;
    let path = config::filter_path_segments(path_segments);
    let fields = config::filter_candidate_fields(&instance.properties, &instance.attributes);
    let candidate = fields.candidate(
        &instance.settings_id,
        &path,
        &instance.name,
        &instance.class_name,
    );
    let instance_allowed =
        config::filter_allows_instance(&loaded.project.filters, filter_direction, &candidate)?;
    let field_allowed = entries
        .iter()
        .map(|entry| {
            if entry.scope == PropertyScope::Attribute {
                config::filter_allows_attribute(
                    &loaded.project.filters,
                    filter_direction,
                    &candidate,
                    &entry.form.name,
                )
            } else {
                config::filter_allows_property(
                    &loaded.project.filters,
                    filter_direction,
                    &candidate,
                    &entry.form.name,
                )
            }
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((instance_allowed, field_allowed))
}

fn apply_permitted_entries(
    document: &mut SettingsBytecode,
    entries: &[ResolvedBytecodePropertyBatchEntry],
    permitted: &[bool],
) -> Result<()> {
    for (entry, allowed) in entries.iter().zip(permitted) {
        if *allowed && entry.form.name != "Source" {
            entry.apply(document)?;
        }
    }
    Ok(())
}

fn filter_property_batch_entries(
    loaded: &config::LoadedProject,
    documents: &BTreeMap<String, BytecodePropertyBatchDocument>,
    resolved: Vec<ResolvedBytecodePropertyBatchEntry>,
    filter_direction: config::FilterDirection,
) -> Result<(Vec<ResolvedBytecodePropertyBatchEntry>, usize)> {
    if loaded.project.filters.is_empty() {
        return Ok((resolved, 0));
    }
    let mut entries_by_instance = BTreeMap::new();
    for entry in resolved {
        entries_by_instance
            .entry((entry.service.clone(), entry.instance_index))
            .or_insert_with(Vec::new)
            .push(entry);
    }
    let mut allowed_entries = Vec::new();
    let mut filtered = 0;
    for entries in entries_by_instance.into_values() {
        let first = entries
            .first()
            .context("Property batch instance group is empty")?;
        let original = &documents
            .get(&first.service)
            .context("Property batch source service disappeared")?
            .document;
        let (original_allowed, _) = evaluate_property_batch_filters(
            loaded,
            filter_direction,
            original,
            &first.service,
            first.instance_index,
            &entries,
        )?;
        if !original_allowed {
            filtered += entries.len();
            continue;
        }
        let mut permitted = vec![true; entries.len()];
        let mut seen = HashSet::new();
        for _ in 0..=entries.len() + 1 {
            if !seen.insert(permitted.clone()) {
                for index in 0..permitted.len() {
                    permitted[index] = seen.iter().all(|mask| mask[index]);
                }
                break;
            }
            let mut candidate = original.clone();
            apply_permitted_entries(&mut candidate, &entries, &permitted)?;
            let (_, next) = evaluate_property_batch_filters(
                loaded,
                filter_direction,
                &candidate,
                &first.service,
                first.instance_index,
                &entries,
            )?;
            if next == permitted {
                break;
            }
            permitted = next;
        }
        let mut candidate = original.clone();
        apply_permitted_entries(&mut candidate, &entries, &permitted)?;
        let (instance_allowed, final_fields) = evaluate_property_batch_filters(
            loaded,
            filter_direction,
            &candidate,
            &first.service,
            first.instance_index,
            &entries,
        )?;
        if instance_allowed {
            for ((entry, allowed), field_allowed) in
                entries.into_iter().zip(permitted).zip(final_fields)
            {
                if allowed && field_allowed {
                    allowed_entries.push(entry);
                } else {
                    filtered += 1;
                }
            }
        } else {
            filtered += entries.len();
        }
    }
    allowed_entries.sort_by_key(|entry| entry.entry_index);
    Ok((allowed_entries, filtered))
}

/// Refuses a batch that edits an instance at or inside a read-only link
/// target, before or after the batch, and one that renames or moves an
/// instance holding such a target, which would change what the link's path
/// leads to. `structural_roots` holds the renamed and moved instances.
fn reject_read_only_package_changes(
    documents: &BTreeMap<String, BytecodePropertyBatchDocument>,
    entries: &[ResolvedBytecodePropertyBatchEntry],
    structural_roots: &HashMap<String, HashSet<usize>>,
    link_enforcement: &LinkEnforcement,
) -> Result<()> {
    if link_enforcement.read_only_packages.is_empty() {
        return Ok(());
    }
    let mut final_documents = documents
        .iter()
        .map(|(service, state)| (service.clone(), state.document.clone()))
        .collect();
    apply_non_source_batch_entries(&mut final_documents, entries)?;
    let original_paths = documents
        .iter()
        .map(|(service, state)| {
            (
                service.clone(),
                build_editor_instance_paths(&state.document, service),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let final_paths = final_documents
        .iter()
        .map(|(service, document)| {
            (
                service.clone(),
                build_editor_instance_paths(document, service),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let mut checked = HashSet::new();
    for entry in entries {
        if !checked.insert((entry.service.clone(), entry.instance_index)) {
            continue;
        }
        let renamed_or_moved = structural_roots
            .get(&entry.service)
            .is_some_and(|roots| roots.contains(&entry.instance_index));
        for (paths, holds_checked) in [(&original_paths, renamed_or_moved), (&final_paths, false)] {
            let path = paths
                .get(&entry.service)
                .and_then(|paths| paths.get(entry.instance_index))
                .and_then(Option::as_ref)
                .context("Could not resolve package-protected instance path")?;
            if holds_checked {
                link_enforcement.reject_read_only_package_subtree(
                    &entry.service,
                    &path.path_segments,
                    &path.path_ordinals,
                )?;
            } else {
                link_enforcement.reject_read_only_package_path(
                    &entry.service,
                    &path.path_segments,
                    &path.path_ordinals,
                )?;
            }
        }
    }
    Ok(())
}

fn apply_property_batch_entries(
    documents: &mut BTreeMap<String, BytecodePropertyBatchDocument>,
    entries: &[ResolvedBytecodePropertyBatchEntry],
) -> Result<()> {
    for entry in entries {
        if entry.form.name == "Source" {
            continue;
        }
        let state = documents
            .get_mut(&entry.service)
            .context("Property batch service disappeared")?;
        if property_affects_source_path(entry.scope, &entry.form.name)
            && state.source_paths_before.is_none()
        {
            let service_directory = crate::project::storage::source_directory(&state.settings_file);
            let service_dir = service_directory.as_path();
            state.source_paths_before = Some(build_editor_source_paths_by_index(
                &state.document,
                &entry.service,
                service_dir,
            ));
        }
        entry.apply(&mut state.document)?;
        state.settings_changed = true;
    }
    Ok(())
}

/// The instances a property batch renames or moves, by service.
fn property_batch_structural_roots(
    entries: &[ResolvedBytecodePropertyBatchEntry],
) -> HashMap<String, HashSet<usize>> {
    let mut roots_by_service = HashMap::<String, HashSet<usize>>::new();
    for entry in entries {
        if matches!(
            entry.form.name.to_ascii_lowercase().as_str(),
            "name" | "parent"
        ) && matches!(entry.scope, PropertyScope::Auto | PropertyScope::Metadata)
        {
            roots_by_service
                .entry(entry.service.clone())
                .or_default()
                .insert(entry.instance_index);
        }
    }
    roots_by_service
}

/// Brings the references to the renamed and moved instances up to date in
/// every loaded store. `before` holds the stores of `roots_by_service` as
/// they were before the entries were applied.
fn canonicalize_property_batch_references(
    documents: &mut BTreeMap<String, BytecodePropertyBatchDocument>,
    roots_by_service: HashMap<String, HashSet<usize>>,
    before: &BTreeMap<String, SettingsBytecode>,
) -> Result<()> {
    if roots_by_service.is_empty() {
        return Ok(());
    }
    let mut rows = references::MovedRows::default();
    for (service, roots) in roots_by_service {
        let document = &documents
            .get(&service)
            .context("Property batch service disappeared")?
            .document;
        let children = settings_children_by_parent(document);
        let indices = rows.moved.entry(service).or_default();
        for root in roots {
            let mut subtree = Vec::new();
            collect_settings_subtree_preorder(&children, root, &mut subtree);
            indices.extend(subtree);
        }
    }
    let mut reference_documents = documents
        .iter()
        .map(|(service, state)| (service.clone(), state.document.clone()))
        .collect::<BTreeMap<_, _>>();
    let edited = before
        .iter()
        .map(|(service, document)| (service.clone(), document))
        .collect();
    let mut settings_files = documents.values().map(|state| &state.settings_file);
    let placed = (settings_files.next()).map(|file| references::PlacedStores::beside(file));
    let placed = placed.unwrap_or_default();
    let mut changed_services =
        references::follow_edited_references(&edited, &mut reference_documents, &placed);
    changed_services.extend(canonicalize_settings_references_for_moves(
        &mut reference_documents,
        &rows,
        &placed,
    ));
    for service in changed_services {
        let state = documents
            .get_mut(&service)
            .context("Reference owner service disappeared")?;
        state.document = reference_documents
            .remove(&service)
            .context("Canonical reference document disappeared")?;
        state.settings_changed = true;
    }
    Ok(())
}

type PropertyBatchMutations = (
    BTreeMap<PathBuf, Vec<u8>>,
    Vec<PathBuf>,
    Vec<(usize, PathBuf)>,
);

fn property_batch_file_mutations(
    documents: &BTreeMap<String, BytecodePropertyBatchDocument>,
    before: &BTreeMap<String, SettingsBytecode>,
    entries: &[ResolvedBytecodePropertyBatchEntry],
) -> Result<PropertyBatchMutations> {
    let mut writes = BTreeMap::new();
    let mut removals = Vec::new();
    let mut source_paths = Vec::new();
    for (service, state) in documents {
        let source_entries = entries
            .iter()
            .filter(|entry| entry.service == *service && entry.form.name == "Source")
            .collect::<Vec<_>>();
        if state.source_paths_before.is_some() || !source_entries.is_empty() {
            let service_directory = crate::project::storage::source_directory(&state.settings_file);
            let service_dir = service_directory.as_path();
            let source_paths_after = match &state.source_paths_before {
                Some(paths) => collect_source_path_updates(
                    &match before.get(service) {
                        Some(before) => {
                            let stores = (before, &state.document);
                            SourcePathsBefore::of_edit(stores, service_dir, paths)?
                        }
                        None => SourcePathsBefore::capture(&state.document, paths),
                    },
                    &state.document,
                    service,
                    service_dir,
                    &mut writes,
                    &mut removals,
                )?,
                None => build_editor_source_paths_by_index(&state.document, service, service_dir),
            };
            for entry in source_entries {
                let source_path = source_paths_after
                    .get(entry.instance_index)
                    .and_then(Option::as_ref)
                    .context("Could not resolve source file path")?;
                let source = entry.value.as_str().context("Source must be a string")?;
                writes.insert(source_path.clone(), source.as_bytes().to_vec());
                source_paths.push((entry.entry_index, source_path.clone()));
            }
        }
        if state.settings_changed {
            writes.insert(
                state.settings_file.clone(),
                encode_settings_bytecode(&state.document)?,
            );
        }
    }
    Ok((writes, removals, source_paths))
}

fn apply_property_batch_to_root(
    loaded: &config::LoadedProject,
    root: &Path,
    entries: Vec<BytecodePropertyBatchEntry>,
    services: &BTreeSet<String>,
    filter_direction: config::FilterDirection,
    link_enforcement: &LinkEnforcement,
) -> Result<BytecodePropertyBatchResult> {
    let structural_reference_update = entries.iter().any(|entry| {
        matches!(
            entry.property.to_ascii_lowercase().as_str(),
            "name" | "parent"
        ) && matches!(
            entry.scope.trim().to_ascii_lowercase().as_str(),
            "auto" | "metadata" | "meta"
        )
    });
    let mut loaded_services = services.clone();
    if structural_reference_update {
        for service in crate::project::storage::service_directories(root)? {
            if service_settings_path(&service).is_file() {
                loaded_services.insert(service.file_name().unwrap().to_string_lossy().into_owned());
            }
        }
    }
    let settings_files = loaded_services
        .iter()
        .map(|service| (service.clone(), service_settings_path(&root.join(service))))
        .collect::<BTreeMap<_, _>>();
    let _locks = lock_existing_service_stores(settings_files.values().map(PathBuf::as_path))?;
    let mut documents = BTreeMap::new();
    for (service, settings_file) in &settings_files {
        let document = read_decoded_store(settings_file)?;
        let settings_id_indices = document
            .instances
            .iter()
            .enumerate()
            .map(|(index, instance)| (instance.settings_id.clone(), index))
            .collect();
        documents.insert(
            service.clone(),
            BytecodePropertyBatchDocument {
                settings_file: settings_file.clone(),
                document,
                settings_id_indices,
                source_paths_before: None,
                settings_changed: false,
            },
        );
    }

    let resolved = resolve_property_batch_entries(entries, &documents)?;
    validate_property_batch_entries(&documents, &resolved)?;
    let (allowed_entries, filtered) =
        filter_property_batch_entries(loaded, &documents, resolved, filter_direction)?;
    let structural_roots = property_batch_structural_roots(&allowed_entries);
    reject_read_only_package_changes(
        &documents,
        &allowed_entries,
        &structural_roots,
        link_enforcement,
    )?;
    let before = structural_roots
        .keys()
        .filter_map(|service| Some((service.clone(), documents.get(service)?.document.clone())))
        .collect::<BTreeMap<_, _>>();
    apply_property_batch_entries(&mut documents, &allowed_entries)?;
    canonicalize_property_batch_references(&mut documents, structural_roots, &before)?;
    let (writes, removals, source_paths) =
        property_batch_file_mutations(&documents, &before, &allowed_entries)?;
    let folders = FolderSpellings::respell(&writes, &removals, &[]);
    let changed_paths = folders.changed_paths(&writes, &removals);
    folders.apply(&writes, &removals)?;
    Ok(BytecodePropertyBatchResult {
        applied: allowed_entries.len(),
        filtered,
        changed_paths,
        source_paths,
    })
}

pub(super) fn bytecode_set_source(mut args: BytecodeSetSourceArgs) -> Result<()> {
    let service = args.service.as_deref();
    place_store_target(&mut args.input, service, &mut args.selector.target)?;
    let (settings_file, service_hint) = resolve_bytecode_cli_settings_file(
        args.input.settings_file.as_deref(),
        args.input.service_or_file.as_deref(),
        args.service.as_deref(),
    )?;
    let project_service = project_service_input(
        args.input.settings_file.as_deref(),
        args.input.service_or_file.as_deref(),
        args.service.as_deref(),
    );
    let _lock = settings_file
        .exists()
        .then(|| lock_existing_service_stores([settings_file.as_path()]))
        .transpose()?;
    let direct = read_bytecode_document_if_present(&settings_file, &service_hint)?;
    let target = Target::of(&args.selector)?;
    let use_project = project_service.is_some()
        && direct
            .as_ref()
            .is_none_or(|(document, _, _)| target.find(document, &settings_file).is_err());
    let (document, service, source_paths) = if use_project {
        let service = project_service.context("Project service is missing")?;
        let mut context = high_level_context(Path::new("."), Path::new("src"), service, true)?;
        (
            std::mem::take(&mut context.document),
            std::mem::take(&mut context.service),
            Some(std::mem::take(&mut context.source_paths_by_index)),
        )
    } else {
        let (document, service, _) =
            direct.ok_or_else(|| missing_service_store_error(&settings_file))?;
        (document, service, None)
    };
    let index = target.find(&document, &settings_file)?;

    let source = match &args.source_file {
        Some(path) => {
            if args.value_json.is_some() || args.value_str.is_some() {
                bail!("Provide either --source-file or --str/--value-json, not both");
            }
            fs::read_to_string(path)
                .with_context(|| format!("Failed to read source file {}", path.display()))?
        }
        None => parse_cli_source_text(args.value_json.as_deref(), args.value_str.as_deref())?,
    };
    let links = store_link_enforcement(&settings_file, args.override_packages)?;
    reject_read_only_link_edit(&links, &document, &settings_file, index)?;
    let _editing = config::try_resolve_project_path(None, Some(&settings_file))
        .ok()
        .flatten()
        .and_then(|project| {
            project
                .parent()
                .map(crate::system::project_access::edit_scripts)
        })
        .transpose()?;
    let (source_path, changed) = if let Some(source_paths) = source_paths {
        if let Some(loaded) = config::try_load_project(None, Some(Path::new(".")))? {
            let path = StorePaths::default().of(&document, index);
            config::resolve_project_write_segments(&loaded, &path.path_segments)?;
        }
        let source_path = source_paths
            .get(index)
            .and_then(Option::as_ref)
            .context("Could not resolve projected source file path")?;
        (source_path.clone(), write_source(source_path, &source)?)
    } else {
        write_bytecode_source_file(&settings_file, &document, &service, index, &source)?
    };
    let instance = &document.instances[index];
    let mut result = Map::from_iter([
        ("ok".to_string(), Value::Bool(true)),
        ("sourcePath".to_string(), json!(&source_path)),
        ("service".to_string(), Value::String(service)),
        (
            "settingsId".to_string(),
            Value::String(instance.settings_id.clone()),
        ),
        (
            "changedPaths".to_string(),
            Value::Array(changed.then(|| json!(&source_path)).into_iter().collect()),
        ),
    ]);
    if settings_file.exists() {
        result.insert("settingsFile".to_string(), json!(settings_file));
    }
    print_json_output(&Value::Object(result), args.pretty)
}

/// The store at `settings_file` as `read_store` reads it, with its service.
fn read_bytecode_document_if_present(
    settings_file: &Path,
    service_hint: &str,
) -> Result<Option<(SettingsBytecode, String, Option<RowReader>)>> {
    if !settings_file.exists() {
        return Ok(None);
    }
    let (document, rows) = read_store(settings_file)
        .with_context(|| format!("Failed to read {}", settings_file.display()))?;
    let service = bytecode_service_name(&document, settings_file, service_hint);
    Ok(Some((document, service, rows)))
}

fn project_service_input<'a>(
    settings_file: Option<&Path>,
    service_or_file: Option<&'a str>,
    explicit_service: Option<&'a str>,
) -> Option<&'a str> {
    if settings_file.is_some()
        || service_or_file.is_some_and(bytecode_input_looks_like_settings_file)
    {
        return None;
    }
    explicit_service
        .or(service_or_file)
        .map(str::trim)
        .filter(|service| !service.is_empty())
}

fn write_bytecode_source_file(
    settings_file: &Path,
    document: &SettingsBytecode,
    service: &str,
    index: usize,
    source: &str,
) -> Result<(PathBuf, bool)> {
    let instance = document
        .instances
        .get(index)
        .ok_or_else(|| anyhow::anyhow!("Invalid instance index {index}"))?;
    if script_file_names(&instance.class_name).is_none() {
        bail!("{} is not a Lua source container", instance.class_name);
    }
    let service_dir = crate::project::storage::source_directory(settings_file);
    let source_path = build_editor_source_paths_by_index(document, service, &service_dir)
        .get(index)
        .and_then(Clone::clone)
        .ok_or_else(|| {
            anyhow::anyhow!("Could not resolve source file path for {}", instance.name)
        })?;
    let changed = write_source(&source_path, source)?;
    Ok((source_path, changed))
}

/// Writes one script file and says whether it held another text.
fn write_source(path: &Path, source: &str) -> Result<bool> {
    let changed = read_file_if_present(path)?.is_none_or(|current| current != source.as_bytes());
    let writes = BTreeMap::from([(path.to_path_buf(), source.as_bytes().to_vec())]);
    apply_file_mutations(&writes, &[])?;
    Ok(changed)
}

pub(crate) fn check_new_source_file(path: &Path, expected: &[u8]) -> Result<()> {
    match fs::read(path) {
        Ok(current) if current != expected => bail!(
            "{} already exists with different contents; move or rename it before creating this script",
            path.display()
        ),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("Failed to read {}", path.display())),
    }
}

fn collect_source_path_move_pairs<'a>(
    pairs: impl IntoIterator<Item = (&'a Path, &'a Path)>,
    writes: &mut BTreeMap<PathBuf, Vec<u8>>,
    removals: &mut Vec<PathBuf>,
) -> Result<()> {
    for (from, to) in pairs {
        if exact_path_key(from) == exact_path_key(to) || !from.is_file() {
            continue;
        }
        writes.insert(
            to.to_path_buf(),
            fs::read(from).with_context(|| format!("Failed to read {}", from.display()))?,
        );
        removals.push(from.to_path_buf());
    }
    let written = writes.keys().map(|write| exact_path_key(write));
    let written = written.collect::<HashSet<_>>();
    removals.retain(|path| !written.contains(&exact_path_key(path)));
    removals.sort_by_key(|path| exact_path_key(path));
    removals.dedup_by(|left, right| exact_path_key(left) == exact_path_key(right));
    Ok(())
}

pub(crate) fn preserve_source_path_extension(from: &Path, to: &mut PathBuf) {
    let Some(extension) = from.extension().and_then(|value| value.to_str()) else {
        return;
    };
    if extension.eq_ignore_ascii_case("lua") || extension.eq_ignore_ascii_case("luau") {
        to.set_extension(extension);
    }
}

/// The script file and the folder each instance of a store had before an
/// edit, by settings id.
pub(crate) struct SourcePathsBefore {
    pub(super) files: HashMap<String, PathBuf>,
    pub(super) folders: HashMap<String, PathBuf>,
    /// Those that held others.
    holders: HashSet<String>,
    described: described::DescribedMoves,
}

impl SourcePathsBefore {
    /// `paths` holds one entry for each instance of `document`.
    pub(crate) fn capture(document: &SettingsBytecode, paths: &[Option<PathBuf>]) -> Self {
        Self {
            files: document
                .instances
                .iter()
                .zip(paths)
                .filter_map(|(instance, path)| Some((instance.settings_id.clone(), path.clone()?)))
                .collect(),
            folders: source_folders_by_index(document, paths)
                .into_iter()
                .map(|(index, folder)| {
                    let id = document.instances[index].settings_id.clone();
                    (id, folder.to_path_buf())
                })
                .collect(),
            holders: (document.instances.iter())
                .zip(holding(document))
                .zip(paths)
                .filter(|((_, holds), path)| *holds && path.is_some())
                .map(|((instance, _), _)| instance.settings_id.clone())
                .collect(),
            described: described::DescribedMoves::default(),
        }
    }

    /// `capture` for an edit that renames, moves or removes instances of
    /// `before`, the store of the scripts in `folder`, and makes it `after`.
    pub(crate) fn of_edit(
        (before, after): (&SettingsBytecode, &SettingsBytecode),
        folder: &Path,
        paths: &[Option<PathBuf>],
    ) -> Result<Self> {
        let describe = || {
            let [was, now] = [before, after].map(|store| described::Named::new(store, folder));
            let mut described = described::DescribedMoves::default();
            described.between(&was, &now, &HashSet::new())?;
            anyhow::Ok(described)
        };
        let (described, captured) = rayon::join(describe, || Self::capture(before, paths));
        Ok(Self {
            described: described?,
            ..captured
        })
    }

    /// Plans the moves of the files that are no scripts along with the folders
    /// they are in, `moved` from the settings id of its
    /// instance to its new place. One whose name is taken there stays, as does
    /// one of the `removals`.
    pub(crate) fn collect_other_file_moves<'a>(
        &self,
        moved: impl IntoIterator<Item = (&'a str, &'a Path)>,
        writes: &mut BTreeMap<PathBuf, Vec<u8>>,
        removals: &mut Vec<PathBuf>,
    ) -> Result<()> {
        self.collect_moves_along(moved, |path| !has_script_extension(path), writes, removals)
    }

    /// `collect_other_file_moves` of the script files that no instance has.
    pub(super) fn collect_new_script_moves<'a>(
        &self,
        moved: impl IntoIterator<Item = (&'a str, &'a Path)>,
        writes: &mut BTreeMap<PathBuf, Vec<u8>>,
        removals: &mut Vec<PathBuf>,
    ) -> Result<()> {
        let scripts = self.files.values().map(|path| path_key(path));
        let scripts = scripts.collect::<HashSet<_>>();
        let is_new = |path: &Path| has_script_extension(path) && !scripts.contains(&path_key(path));
        self.collect_moves_along(moved, is_new, writes, removals)
    }

    fn collect_moves_along<'a>(
        &self,
        moved: impl IntoIterator<Item = (&'a str, &'a Path)>,
        goes: impl Fn(&Path) -> bool,
        writes: &mut BTreeMap<PathBuf, Vec<u8>>,
        removals: &mut Vec<PathBuf>,
    ) -> Result<()> {
        let mut moved = (moved.into_iter())
            .filter_map(|(id, to)| Some((self.folders.get(id)?.as_path(), to)))
            .filter(|(from, to)| exact_path_key(from) != exact_path_key(to))
            .collect::<Vec<_>>();
        if moved.is_empty() && self.described.folders.is_empty() {
            return Ok(());
        }
        let folders = (self.folders.values()).map(|path| path_key(path));
        let mut folders = folders.collect::<HashSet<_>>();
        for (from, to) in &self.described.folders {
            if folders.insert(path_key(from)) {
                moved.push((from, to));
            }
        }
        let left = removals.iter().map(|path| path_key(path));
        let left = left.collect::<HashSet<_>>();
        let mut pairs = Vec::new();
        for (from, to) in moved {
            let within = walkdir::WalkDir::new(from).min_depth(1).into_iter();
            for entry in within.filter_entry(|entry| !folders.contains(&path_key(entry.path()))) {
                let Ok(entry) = entry else { continue };
                let place = to.join(entry.path().strip_prefix(from)?);
                if !entry.file_type().is_dir()
                    && goes(entry.path())
                    && !left.contains(&path_key(entry.path()))
                {
                    pairs.push((entry.into_path(), place));
                }
            }
        }
        let leaving = pairs.iter().map(|(from, _)| path_key(from));
        let leaving = leaving.collect::<HashSet<_>>();
        pairs.retain(|(_, place)| leaving.contains(&path_key(place)) || !place.exists());
        let pairs = pairs
            .iter()
            .map(|(from, to)| (from.as_path(), to.as_path()));
        collect_source_path_move_pairs(pairs, writes, removals)
    }
}

/// Which instances have children.
fn holding(document: &SettingsBytecode) -> Vec<bool> {
    let mut holds = vec![false; document.instances.len()];
    for parent in (document.instances.iter()).filter_map(|instance| instance.parent_index) {
        holds[parent] = true;
    }
    holds
}

/// The folder of each instance below the service that holds scripts, by the
/// `paths` of those.
pub(crate) fn source_folders_by_index<'a>(
    document: &SettingsBytecode,
    paths: &'a [Option<PathBuf>],
) -> HashMap<usize, &'a Path> {
    let instances = &document.instances;
    let holds = holding(document);
    let mut folders = HashMap::new();
    for (index, path) in paths.iter().enumerate() {
        let mut folder = path.as_deref().and_then(Path::parent);
        let mut at = if holds[index] || path.as_deref().is_some_and(is_folder_form) {
            Some(index)
        } else {
            instances[index].parent_index
        };
        while let (Some(index), Some(path)) = (at, folder) {
            at = instances[index].parent_index;
            if at.is_none() || folders.insert(index, path).is_some() {
                break;
            }
            folder = path.parent();
        }
    }
    folders
}

/// Leaves scripts of one name in one folder their files where the edit has them
/// only trade these: with each file an instance, no name tells which is whose.
fn keep_files_of_twins(
    before: &SourcePathsBefore,
    document: &SettingsBytecode,
    after: &mut [Option<PathBuf>],
) {
    let rows = &document.instances;
    let from = |row: usize| before.files.get(&rows[row].settings_id);
    let leaves = |row: &usize| after[*row].is_some() && from(*row) != after[*row].as_ref();
    let moved = (0..after.len()).filter(leaves).collect::<Vec<_>>();
    if moved.len() < 2 {
        return;
    }
    let takes = (moved.iter())
        .filter_map(|row| Some((after[*row].clone()?, *row)))
        .collect::<HashMap<_, _>>();
    let mut kept = HashMap::new();
    for row in moved {
        let twin = |other: &usize| {
            let [row, other] = [&rows[row], &rows[*other]];
            (row.parent_index, &row.name) == (other.parent_index, &other.name)
        };
        let next = |at: &usize| takes.get(from(*at)?).copied().filter(twin);
        let mut ring = std::iter::successors(next(&row), next).take(rows.len());
        if let Some(file) = from(row)
            && file
                .parent()
                .is_some_and(|folder| config::cached_script_naming(folder).apart)
            && ring.any(|at| at == row)
        {
            kept.insert(row, file.clone());
        }
    }
    for (row, file) in kept {
        after[row] = Some(file);
    }
}

/// Plans the file moves an edit caused, of the scripts and of what else is in
/// their folders, and returns the script paths after it, each keeping the
/// extension its file had before.
pub(super) fn collect_source_path_updates(
    before: &SourcePathsBefore,
    after_document: &SettingsBytecode,
    service: &str,
    service_dir: &Path,
    writes: &mut BTreeMap<PathBuf, Vec<u8>>,
    removals: &mut Vec<PathBuf>,
) -> Result<Vec<Option<PathBuf>>> {
    let _span = crate::app::profile::span("script moves planned");
    let mut after = build_editor_source_paths_by_index(after_document, service, service_dir);
    keep_files_of_twins(before, after_document, &mut after);
    let holds = holding(after_document);
    for (index, (instance, to)) in after_document.instances.iter().zip(&mut after).enumerate() {
        if let Some(to) = to
            && let Some(from) = before.files.get(&instance.settings_id)
        {
            preserve_source_path_extension(from, to);
            // One that held nothing before either keeps the folder it has, and
            // one that no longer holds anything gives up its own.
            let held = before.holders.contains(&instance.settings_id);
            if holds[index] || from == to && !held {
                continue;
            }
            let keeps = || {
                to.parent()
                    .is_some_and(|folder| config::cached_script_naming(folder).keeps_folders)
            };
            let in_folder = match held {
                true => is_folder_form(to) && keeps(),
                false => is_folder_form(from) && !to.is_file(),
            };
            if in_folder != is_folder_form(to)
                && let Some(other) = in_other_form(to, &instance.class_name, &instance.properties)
            {
                *to = other;
            }
        }
    }
    collect_source_path_move_pairs(
        after_document
            .instances
            .iter()
            .zip(&after)
            .filter_map(|(instance, to)| {
                let to = to.as_deref()?;
                Some((before.files.get(&instance.settings_id)?.as_path(), to))
            }),
        writes,
        removals,
    )?;
    before.described.plan(writes, removals)?;
    let folders = source_folders_by_index(after_document, &after);
    let moved = (folders.into_iter())
        .map(|(index, to)| (after_document.instances[index].settings_id.as_str(), to));
    before.collect_other_file_moves(moved, writes, removals)?;
    Ok(after)
}

pub(super) fn apply_file_mutations(
    writes: &BTreeMap<PathBuf, Vec<u8>>,
    removals: &[PathBuf],
) -> Result<()> {
    apply_file_mutations_with_permissions(writes, removals, &BTreeMap::new())
}

/// The folders of an edit's files that the disk holds under a name in another
/// letter case, on a file system that ignores case; one that keeps case apart
/// has none. Each is keyed by its path as the edit spells it, with the name
/// the disk holds and whether it took the edit's spelling: a folder of a file
/// the edit writes takes it where the edit removes files from it under the
/// name the disk holds, as a rename in another case does, and the rename goes
/// through. Elsewhere the edit's files land in the folder as the disk spells
/// it.
#[derive(Default)]
pub(super) struct FolderSpellings(BTreeMap<String, (PathBuf, std::ffi::OsString, bool)>);

impl FolderSpellings {
    /// Finds the folders of an edit's `writes` and `removals` and of the files
    /// it reads, `read`, below the source folders of the stores it writes, and
    /// renames the folders that take its spelling.
    pub(super) fn respell(
        writes: &BTreeMap<PathBuf, Vec<u8>>,
        removals: &[PathBuf],
        read: &[&Path],
    ) -> Self {
        Self::found(writes, removals, read, true)
    }

    /// The folders of `respell`, or with `every` false only the ones the edit
    /// renames, wherever they are.
    fn found(
        writes: &BTreeMap<PathBuf, Vec<u8>>,
        removals: &[PathBuf],
        read: &[&Path],
        every: bool,
    ) -> Self {
        let _span = crate::app::profile::span("folder spellings");
        let mut folders = Self::default();
        let stores = (writes.keys().chain(removals)).filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "renium")
        });
        let roots = if every {
            (stores.map(|store| crate::project::storage::source_directory(store)))
                .filter(|root| ignores_case(root))
                .collect::<Vec<_>>()
        } else {
            vec![PathBuf::new()]
        };
        if roots.is_empty() || (removals.is_empty() && !every) {
            return folders;
        }
        let under = |path: &Path| roots.iter().find(|root| path.starts_with(root));
        let mut removed = HashMap::new();
        for path in removals {
            if let Some(root) = under(path) {
                for folder in folders_below(path, root) {
                    removed.insert(case_folded_path_key(folder), folder);
                }
            }
        }
        let (mut seen, mut listed) = (HashSet::new(), HashMap::new());
        let others = (removals.iter().map(PathBuf::as_path)).chain(read.iter().copied());
        let paths = (writes.keys().map(|path| (path.as_path(), true)))
            .chain(others.map(|path| (path, false)));
        for (path, written) in paths {
            let Some(root) = under(path) else {
                continue;
            };
            for folder in folders_below(path, root) {
                let key = exact_path_key(folder);
                if !seen.insert(key.clone()) {
                    continue;
                }
                let old = written.then(|| removed.get(&case_folded_path_key(folder)));
                let old = old.flatten().filter(|old| exact_path_key(old) != key);
                if (old.is_none() && !every) || !folder.is_dir() {
                    continue;
                }
                if let Some(held) = held_otherwise(folder, &mut listed) {
                    let taken = old.is_some_and(|old| old.file_name() == Some(held.as_os_str()));
                    folders.0.insert(key, (folder.to_path_buf(), held, taken));
                }
            }
        }
        for (folder, held, respelled) in folders.0.values_mut().filter(|(.., taken)| *taken) {
            *respelled = fs::rename(folder.with_file_name(&*held), &*folder).is_ok();
        }
        folders
    }

    /// The paths an edit changes, as the disk spells them after it, with the
    /// spelling before it of each written file whose folder it renamed. A
    /// removal the disk takes for a written file that already holds its bytes
    /// changes nothing: the edit keeps that file (`kept_removals`).
    pub(super) fn changed_paths(
        &self,
        writes: &BTreeMap<PathBuf, Vec<u8>>,
        removals: &[PathBuf],
    ) -> Vec<PathBuf> {
        let _span = crate::app::profile::span("changed files compare");
        let pairs = case_pairs(writes, removals);
        let from_of = pairs
            .iter()
            .map(|(from, to)| (to.as_path(), from.as_path()));
        let from_of = from_of.collect::<HashMap<_, _>>();
        let mut changed = BTreeSet::new();
        let mut unchanged = HashMap::<u64, Vec<&Path>>::new();
        for (path, bytes) in writes {
            let landed = self.spelled(path, true);
            let held = self.spelled(from_of.get(path.as_path()).copied().unwrap_or(path), false);
            let moved = exact_path_key(&landed) != exact_path_key(&held) && held.is_file();
            if moved || fs::read(path).map_or(true, |current| current != *bytes) {
                changed.insert(landed);
            } else {
                let sized = unchanged.entry(bytes.len() as u64).or_default();
                sized.push(path);
            }
            if moved {
                changed.insert(held);
            }
        }
        let paired = pairs.iter().map(|(from, _)| *from).collect::<HashSet<_>>();
        // The disk is asked about each unchanged file once.
        let mut files = HashMap::<u64, HashSet<Identity>>::new();
        for path in removals.iter().filter(|path| !paired.contains(path)) {
            let Ok(data) = fs::metadata(path) else {
                continue;
            };
            if !data.is_file() {
                continue;
            }
            let sized = files.entry(data.len()).or_insert_with(|| {
                let sized = unchanged.get(&data.len()).into_iter().flatten();
                sized.filter_map(|written| identity(written).ok()).collect()
            });
            let written =
                !sized.is_empty() && identity(path).is_ok_and(|file| sized.contains(&file));
            if !written {
                changed.insert(self.spelled(path, false));
            }
        }
        changed.into_iter().collect()
    }

    /// Script file copies with both files as the disk spells them after the
    /// edit.
    pub(super) fn landed(&self, copies: Vec<(PathBuf, PathBuf)>) -> Vec<(PathBuf, PathBuf)> {
        let landed =
            |(from, to): (PathBuf, PathBuf)| (self.spelled(&from, true), self.spelled(&to, true));
        copies.into_iter().map(landed).collect()
    }

    /// Writes and removes the files of the edit these spellings were found
    /// for, and the folders it leaves without a file.
    pub(super) fn apply(
        &self,
        writes: &BTreeMap<PathBuf, Vec<u8>>,
        removals: &[PathBuf],
    ) -> Result<()> {
        self.applied(write_file_mutations(writes, removals, &BTreeMap::new()))?;
        for store in (writes.keys().chain(removals)).filter(|path| is_store_path(path)) {
            let service_dir = crate::project::storage::source_directory(store);
            crate::bytecode::edit::prune_removed_source_dirs(&service_dir, removals);
        }
        if !removals.is_empty() {
            list_again();
        }
        Ok(())
    }

    /// `written`, the outcome of writing the edit's files, with the folders
    /// that took its spelling renamed back where it failed.
    fn applied(&self, written: Result<()>) -> Result<()> {
        let Err(error) = written else {
            return Ok(());
        };
        list_again();
        let mut failed = Vec::new();
        for (folder, held, respelled) in self.0.values().rev() {
            if *respelled && let Err(rename) = fs::rename(folder, folder.with_file_name(held)) {
                failed.push(format!("{}: {rename}", folder.display()));
            }
        }
        if failed.is_empty() {
            return Err(error);
        }
        Err(error).context(format!(
            "Folder renames were not undone: {}",
            failed.join("; ")
        ))
    }

    /// `path` with the names the disk holds: of the folders that keep their
    /// spelling where `kept`, else of every folder, as it was before the edit.
    pub(super) fn spelled(&self, path: &Path, kept: bool) -> PathBuf {
        if self.0.is_empty() {
            return path.to_path_buf();
        }
        let (mut spelled, mut held, mut otherwise) = (PathBuf::new(), PathBuf::new(), false);
        for component in path.components() {
            spelled.push(component);
            match self.0.get(&exact_path_key(&spelled)) {
                Some((_, name, respelled)) if !(kept && *respelled) => {
                    held.push(name);
                    otherwise = true;
                }
                _ => held.push(component),
            }
        }
        if otherwise { held } else { path.to_path_buf() }
    }
}

/// The names a folder holds, by each name in lower case: the names that
/// differ only in letter case, in the order the folder lists them.
type NamesByFold = HashMap<String, Vec<std::ffi::OsString>>;

/// The name the parent of `folder` holds it under, where that differs from
/// the name `folder` spells only in letter case. `listed` keeps each parent's
/// names once read, so that a folder of many folders is asked for each of
/// them without going through its names again.
fn held_otherwise(
    folder: &Path,
    listed: &mut HashMap<String, NamesByFold>,
) -> Option<std::ffi::OsString> {
    let (parent, name) = (folder.parent()?, folder.file_name()?);
    let names = listed.entry(exact_path_key(parent)).or_insert_with(|| {
        let mut names = NamesByFold::new();
        for entry in fs::read_dir(parent).into_iter().flatten().flatten() {
            let folded = entry.file_name().to_string_lossy().to_lowercase();
            names.entry(folded).or_default().push(entry.file_name());
        }
        names
    });
    let alike = names.get(&name.to_string_lossy().to_lowercase())?;
    if alike.iter().any(|held| held.as_os_str() == name) {
        return None;
    }
    alike.first().cloned()
}

/// The folders `path` is in below `root`, nearest first.
fn folders_below<'a>(path: &'a Path, root: &'a Path) -> impl Iterator<Item = &'a Path> {
    let below = move |folder: &&Path| *folder != root;
    path.ancestors().skip(1).take_while(below)
}

/// Whether the file system holding `folder` finds it under its name in other
/// letter case.
fn ignores_case(folder: &Path) -> bool {
    let Some(name) = folder.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let swapped = |letter: char| {
        if letter.is_ascii_uppercase() {
            letter.to_ascii_lowercase()
        } else {
            letter.to_ascii_uppercase()
        }
    };
    let other = name.chars().map(swapped).collect::<String>();
    other != name && same_file(folder, &folder.with_file_name(other))
}

#[cfg(unix)]
type Identity = (u64, u64);
#[cfg(not(unix))]
type Identity = PathBuf;

// The disk's answers to `identity` on this thread.
#[cfg(test)]
thread_local! {
    static IDENTITIES_ASKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What tells the file or folder at `path` apart from every other on its
/// disk.
fn identity(path: &Path) -> io::Result<Identity> {
    #[cfg(test)]
    IDENTITIES_ASKED.with(|asked| asked.set(asked.get() + 1));
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(path).map(|data| (data.dev(), data.ino()))
    }
    #[cfg(not(unix))]
    fs::canonicalize(path)
}

/// Whether `left` and `right` name one file or folder on the disk.
pub(super) fn same_file(left: &Path, right: &Path) -> bool {
    matches!((identity(left), identity(right)), (Ok(left), Ok(right)) if left == right)
}

/// Whether the disk shows `from` and `to` to be files of their own: `to` is
/// missing, or both have identities and they differ. Where it cannot tell,
/// they are taken for one file, which an edit never removes.
fn other_files(from: &Path, to: &Path) -> bool {
    if fs::symlink_metadata(to).is_err_and(|error| error.kind() == io::ErrorKind::NotFound) {
        return true;
    }
    matches!((identity(from), identity(to)), (Ok(from), Ok(to)) if from != to)
}

/// Each removal of an edit that one of its writes spells only in another
/// letter case, with that write.
fn case_pairs<'a>(
    writes: &'a BTreeMap<PathBuf, Vec<u8>>,
    removals: &'a [PathBuf],
) -> Vec<(&'a PathBuf, &'a PathBuf)> {
    if removals.is_empty() {
        return Vec::new();
    }
    let mut folded = HashMap::new();
    for to in writes.keys() {
        folded.entry(case_folded_path_key(to)).or_insert(to);
    }
    let pair = |from: &'a PathBuf| {
        let to = *folded.get(&case_folded_path_key(from))?;
        (exact_path_key(from) != exact_path_key(to)).then_some((from, to))
    };
    removals.iter().filter_map(pair).collect()
}

/// Writes and removes an edit's files, first renaming the folders whose
/// letter case it changes where they take it (`FolderSpellings`).
pub(super) fn apply_file_mutations_with_permissions(
    writes: &BTreeMap<PathBuf, Vec<u8>>,
    removals: &[PathBuf],
    permissions: &BTreeMap<PathBuf, bool>,
) -> Result<()> {
    let folders = FolderSpellings::found(writes, removals, &[], false);
    folders.applied(write_file_mutations(writes, removals, permissions))
}

/// Puts a case-only move back: the file under its name before the move, with
/// the bytes it held. Where the rename back fails, as it does while another
/// program holds the file open, the bytes are written into the file where it
/// is, which such a program does not stop as it stops a replacement.
fn put_back(from: &Path, to: &Path, renamed: bool, original: &[u8]) -> Result<()> {
    let moved = if renamed {
        retry_denied(|| fs::rename(to, from))
    } else {
        Ok(())
    };
    let Err(error) = moved else {
        return write_bytes_if_changed(from, original);
    };
    reach(from, |at| fs::write(at, original))?;
    Err(error.into())
}

/// The removals of an edit that it leaves alone, by their exact keys, from
/// its `paths` and what each held before it wrote, `originals`. A path that
/// was no file then names, where it is one after, a file the edit wrote. A
/// path the disk takes for a file the edit writes under another name, as it
/// does for names it folds otherwise than `case_pairs`, is that file; two
/// names of one file held the same bytes, so the disk is asked only about
/// those.
fn kept_removals(
    writes: &BTreeMap<PathBuf, Vec<u8>>,
    paths: &[PathBuf],
    originals: &[Option<Vec<u8>>],
) -> HashSet<String> {
    let held = || paths.iter().zip(originals);
    let mut rewritten = HashMap::<usize, Vec<(&Path, &[u8])>>::new();
    for (path, original) in held() {
        if let Some(original) = original
            && writes.contains_key(path)
        {
            let sized = rewritten.entry(original.len()).or_default();
            sized.push((path.as_path(), original.as_slice()));
        }
    }
    // The disk is asked about each written file once, however many removals
    // share its size.
    let mut files = HashMap::<usize, HashMap<Identity, Vec<&[u8]>>>::new();
    let mut kept = HashSet::new();
    for (path, original) in held().filter(|(path, _)| !writes.contains_key(*path)) {
        let written = original.as_ref().is_none_or(|original| {
            let sized = files.entry(original.len()).or_insert_with(|| {
                let mut sized = HashMap::<Identity, Vec<&[u8]>>::new();
                for (to, bytes) in rewritten.get(&original.len()).into_iter().flatten() {
                    if let Ok(file) = identity(to) {
                        sized.entry(file).or_default().push(bytes);
                    }
                }
                sized
            });
            !sized.is_empty()
                && identity(path).is_ok_and(|file| {
                    (sized.get(&file).into_iter().flatten())
                        .any(|bytes| *bytes == original.as_slice())
                })
        });
        if written {
            kept.insert(exact_path_key(path));
        }
    }
    kept
}

/// The links to folders of which an edit leaves nothing to the project. They
/// go, and what is behind them stays: it may be there for others too.
fn emptied_links(
    writes: &BTreeMap<PathBuf, Vec<u8>>,
    removals: &[PathBuf],
) -> Result<Vec<PathBuf>> {
    let mut seen = HashSet::new();
    let mut links = BTreeSet::new();
    for path in removals {
        let above = path.ancestors().take_while(|at| seen.insert(*at));
        links.extend(above.filter(|at| at.is_symlink() && is_folder(at)));
    }
    let mut emptied = Vec::<PathBuf>::new();
    for link in links {
        let Some((root, _, _)) = crate::project::storage::project_of(link) else {
            continue;
        };
        if emptied.iter().any(|above| link.starts_with(above))
            || writes.keys().any(|path| path.starts_with(link))
        {
            continue;
        }
        let removed = removals.iter().collect::<HashSet<_>>();
        let project = config::DescribedFiles::of(&root)?;
        if project.maps_from(link) {
            continue;
        }
        let is_left = |file: &PathBuf| {
            !removed.contains(file) && (has_script_extension(file) || project.holds(file))
        };
        if removed.contains(&link.to_path_buf())
            || !Listing::anew(link).under(link).iter().any(is_left)
        {
            emptied.push(link.to_path_buf());
        }
    }
    Ok(emptied)
}

/// The folders that files at `paths` lack, each before those in it.
fn missing_folders<'a>(paths: impl Iterator<Item = &'a PathBuf>) -> Result<Vec<PathBuf>> {
    let mut missing = BTreeSet::new();
    for mut folder in paths.filter_map(|path| path.parent()) {
        while !missing.contains(folder) && !folder.exists() {
            missing.insert(folder.to_path_buf());
            folder = (folder.parent()).context("Source path has no existing ancestor")?;
        }
    }
    Ok(missing.into_iter().collect())
}

/// Writes and removes an edit's files: a file moved to a name in another
/// letter case on a file system that ignores case is renamed in place before
/// any other file is written, and a removal that names a file the edit writes
/// is left alone (`kept_removals`).
fn write_file_mutations(
    writes: &BTreeMap<PathBuf, Vec<u8>>,
    removals: &[PathBuf],
    permissions: &BTreeMap<PathBuf, bool>,
) -> Result<()> {
    let _span = crate::app::profile::span("file writes");
    let links = emptied_links(writes, removals)?;
    let stays = |path: &&PathBuf| !links.iter().any(|link| path.starts_with(link));
    let removals = &removals.iter().filter(stays).cloned().collect::<Vec<_>>();
    let mut case_moves = Vec::new();
    for (from, to) in case_pairs(writes, removals) {
        if from.is_file() && !other_files(from, to) {
            let original =
                fs::read(from).with_context(|| format!("Failed to read {}", from.display()))?;
            case_moves.push((from, to, original));
        }
    }
    let case_paths = case_moves
        .iter()
        .flat_map(|(from, to, _)| [exact_path_key(from), exact_path_key(to)])
        .collect::<BTreeSet<_>>();
    let mut paths = writes.keys().cloned().collect::<Vec<_>>();
    paths.extend(removals.iter().cloned());
    paths.extend(permissions.keys().cloned());
    paths.retain(|path| !case_paths.contains(&exact_path_key(path)));
    paths.sort_by_key(|path| exact_path_key(path));
    paths.dedup_by(|left, right| exact_path_key(left) == exact_path_key(right));
    let originals = paths
        .par_iter()
        .with_min_len(crate::system::files::FILES_PER_TASK)
        .map(|path| read_file_if_present(path))
        .collect::<Result<Vec<_>>>()?;
    let in_place = removals.is_empty()
        && links.is_empty()
        && case_moves.is_empty()
        && originals.iter().all(Option::is_some);
    let kept = kept_removals(writes, &paths, &originals);
    let removed = removals
        .iter()
        .map(|path| exact_path_key(path))
        .filter(|key| !kept.contains(key))
        .collect::<HashSet<_>>();
    let replaced = paths.iter().zip(&originals).filter_map(|(path, original)| {
        let after = writes.get(path).map(Vec::as_slice);
        let changes = after.is_some() || removed.contains(&exact_path_key(path));
        changes.then_some((path.as_path(), [original.as_deref(), after]))
    });
    let recased = case_moves.iter().flat_map(|(from, to, original)| {
        [
            (from.as_path(), [Some(original.as_slice()), None]),
            (to.as_path(), [None, Some(writes[*to].as_slice())]),
        ]
    });
    let unlinked = links
        .iter()
        .map(|link| (link.as_path(), [Some(&[][..]), None]));
    let history = keep_files(replaced.chain(recased).chain(unlinked))?;
    let in_line = InLine::before_write(writes.keys().chain(removals));
    let mut permission_paths = paths.clone();
    for (from, to, _) in &case_moves {
        permission_paths.push((*from).clone());
        permission_paths.push((*to).clone());
    }
    permission_paths.sort_by_key(|path| exact_path_key(path));
    permission_paths.dedup_by(|left, right| exact_path_key(left) == exact_path_key(right));
    let original_permissions = permission_paths
        .iter()
        .map(|path| {
            fs::metadata(path)
                .ok()
                .map(|metadata| metadata.permissions())
        })
        .collect::<Vec<_>>();
    let mut created_directories = Vec::new();
    let mut started = Vec::new();
    let mut notes = Vec::new();
    let apply = (|| -> Result<()> {
        // All that takes room on the disk comes before the first change.
        let missing = missing_folders(writes.keys())?;
        let files = paths.len() + case_moves.len() + links.len();
        notes = begin_writes(&history, files, &missing)?;
        for folder in missing {
            make_folder(&folder)?;
            created_directories.push(folder);
        }
        let mut prepared = Vec::new();
        for (path, bytes) in writes {
            if !case_paths.contains(&exact_path_key(path)) {
                prepared.extend(PreparedFile::of(path, bytes)?);
            }
        }
        for (index, (from, to, _)) in case_moves.iter().enumerate() {
            let renamed = from.file_name() != to.file_name();
            if renamed {
                crate::system::files::retry_denied(|| fs::rename(from, to)).with_context(|| {
                    format!("Failed to move {} to {}", from.display(), to.display())
                })?;
            }
            started.push((index, renamed));
            write_bytes_if_changed(to, &writes[*to])?;
        }
        for file in prepared {
            file.publish()?;
        }
        for path in removals {
            let key = exact_path_key(path);
            if case_paths.contains(&key) || kept.contains(&key) {
                continue;
            }
            if path.is_file() {
                set_path_readonly(path, false)?;
                retry_denied(|| crate::system::files::remove_file(path))
                    .with_context(|| format!("Failed to remove {}", path.display()))?;
            }
        }
        for (path, readonly) in permissions {
            if !path.is_file() {
                bail!(
                    "Linked mirror does not exist while setting permissions: {}",
                    path.display()
                );
            }
            set_path_readonly(path, *readonly)?;
        }
        for link in &links {
            // It takes the link alone, also one that Windows holds as a folder.
            retry_denied(|| fs::remove_dir_all(link))
                .with_context(|| format!("Failed to remove {}", link.display()))?;
        }
        Ok(())
    })();
    match in_place {
        true => read_again(
            (writes.keys().chain(removals)).any(|path| config::is_nested_project_path(path)),
        ),
        false => list_again(),
    }
    let Err(error) = apply else {
        end_writes(notes);
        if let Some(in_line) = in_line {
            in_line.after_write(writes.keys().chain(removals));
        }
        return Ok(());
    };
    let mut rollback_errors = Vec::new();
    for (path, original) in paths.iter().zip(originals).rev() {
        let restore = if let Some(original) = original {
            if let Some(parent) = path.parent()
                && let Err(create_error) = retry_denied(|| fs::create_dir_all(parent))
            {
                rollback_errors.push(format!("{}: {create_error}", parent.display()));
                continue;
            }
            write_bytes_if_changed(path, &original)
        } else if path.is_file() {
            reach(path, crate::system::files::remove_file)
        } else {
            Ok(())
        };
        if let Err(restore_error) = restore {
            rollback_errors.push(format!("{}: {restore_error}", path.display()));
        }
    }
    for (index, renamed) in started.into_iter().rev() {
        let (from, to, original) = &case_moves[index];
        if let Err(restore_error) = put_back(from, to, renamed, original) {
            rollback_errors.push(format!("{}: {restore_error}", from.display()));
        }
    }
    for (path, original) in permission_paths.iter().zip(original_permissions).rev() {
        let Some(original) = original else {
            continue;
        };
        if path.exists()
            && let Err(permission_error) = fs::set_permissions(path, original)
        {
            rollback_errors.push(format!("{}: {permission_error}", path.display()));
        }
    }
    created_directories.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    created_directories.dedup_by(|left, right| exact_path_key(left) == exact_path_key(right));
    for directory in created_directories {
        match retry_denied(|| fs::remove_dir(&directory)) {
            Ok(()) => {}
            Err(remove_error)
                if matches!(
                    remove_error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                ) => {}
            Err(remove_error) => {
                rollback_errors.push(format!("{}: {remove_error}", directory.display()));
            }
        }
    }
    if rollback_errors.is_empty() {
        end_writes(notes);
        history.into_iter().for_each(KeptFiles::withdraw);
        Err(error)
    } else {
        // The notes stay, and the next command takes the edit back by them.
        Err(error).context(format!(
            "The edit failed, and what it had written could not all be taken back: the next command in this project tries that again. {}",
            rollback_errors.join("; ")
        ))
    }
}

/// Held from reading a store to writing it back, so that edits from several
/// processes follow each other. The system owns the lock and releases it when
/// its process ends. A file for it in the local state of a project stays:
/// making and removing one for each store takes longer than the edit.
pub(super) struct SettingsFileLock {
    path: PathBuf,
    _file: same_file::Handle,
}

impl Drop for SettingsFileLock {
    fn drop(&mut self) {
        let mut state = self.path.iter().skip_while(|part| *part != ".renium");
        if state.nth(1).is_none_or(|part| part != "locks") {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// The locks of the stores an edit reads and writes. While it holds them it
/// lists each folder of the project once.
pub(super) struct HeldStores {
    locks: Vec<SettingsFileLock>,
    _listed: ListedOnce,
}

impl HeldStores {
    pub(super) fn lock<'a>(settings_files: impl IntoIterator<Item = &'a Path>) -> Result<Self> {
        let _span = crate::app::profile::span("store locks");
        let locks = acquire_settings_file_locks(settings_files)?;
        // Another command may have moved files until it gave the locks back.
        list_again();
        Ok(Self {
            locks,
            _listed: ListedOnce::begin(),
        })
    }

    /// Releases the locks all at once: each is a file of its own to delete,
    /// and a delete waits on the disk.
    pub(super) fn release(self) {
        use rayon::prelude::*;
        let _span = crate::app::profile::span("store locks released");
        self.locks.into_par_iter().for_each(drop);
    }
}

/// Brings in a missing service store before a command reads or edits it, so
/// the first `bs`, `tr`, `in` or batch op on a service goes on instead of
/// stopping at "pull from Studio" or losing what the service holds: from
/// Studio, where a running daemon is connected to the place already, since
/// work in the files waits for no Studio, else from the place the project was
/// imported from. Where neither has it the store stays missing.
fn pull_missing_service_store(settings_file: &Path) -> Result<()> {
    if !is_gone(settings_file) {
        return Ok(());
    }
    let Some(service) = crate::project::storage::service_of_store(settings_file)
        .filter(|name| check_service(name).is_ok())
    else {
        return Ok(());
    };
    let Ok(Some(loaded)) = config::try_load_project(None, settings_file.parent()) else {
        return Ok(());
    };
    if crate::daemon::can_ask_daemon(false) {
        pull_service_from_studio(settings_file, &loaded, &service);
    }
    if !settings_file.exists()
        && let Some(place) = crate::snapshot::place_import::import_from_base(&loaded, &service)
            .with_context(|| format!("{service} is not in the project files yet"))?
    {
        eprintln!(
            "[renium] {service} had no store; took it from {}, which the project was imported from",
            place.display()
        );
    }
    list_again();
    Ok(())
}

fn pull_service_from_studio(settings_file: &Path, loaded: &config::LoadedProject, service: &str) {
    let parameters = json!({
        "srcDir": loaded.project.source_root,
        "services": service,
        "bridgeWaitSeconds": 0.0,
    });
    let pulled = crate::daemon::daemon_control_request(
        crate::automation::op::PULL,
        Some(&loaded.root),
        parameters,
        false,
    );
    if let Some(told) = told_of_pull(settings_file, service, &pulled) {
        eprintln!("[renium] {told}");
    }
}

/// What a command says of the pull that was to bring the store it lacked.
fn told_of_pull(store: &Path, service: &str, pulled: &Result<Value>) -> Option<String> {
    match pulled {
        Ok(result) if store.exists() => {
            let kept = result["keptFileCount"]
                .as_u64()
                .map_or_else(String::new, |kept| {
                    format!(" and kept {kept} local file(s) it has not synced")
                });
            Some(format!(
                "{service} had no store; pulled it from Studio first{kept}"
            ))
        }
        // A command beside this one may have brought the store.
        Err(error) if !store.exists() && !crate::automation::script_edit::no_studio(error) => {
            let error = format!("{error:#}");
            let reason = error.split(';').next().unwrap_or_default();
            Some(format!(
                "{service} has no store and the pull from Studio failed: {reason}"
            ))
        }
        Ok(_) | Err(_) => None,
    }
}

#[test]
fn a_failed_pull_is_told_only_where_no_other_command_brought_the_store() -> Result<()> {
    let folder = crate::tests::support::temp_dir("told-of-pull");
    let store = folder.join("Lighting.renium");
    let told = |pulled: Result<Value>| told_of_pull(&store, "Lighting", &pulled);
    let failed = || Err(anyhow::anyhow!("the files changed; try again"));
    assert_eq!(
        told(failed()).as_deref(),
        Some("Lighting has no store and the pull from Studio failed: the files changed")
    );
    assert_eq!(told(Ok(json!({}))), None);
    fs::write(&store, "")?;
    assert_eq!(told(failed()), None);
    assert_eq!(
        told(Ok(json!({"keptFileCount": 2}))).as_deref(),
        Some(
            "Lighting had no store; pulled it from Studio first and kept 2 local file(s) it has not synced"
        )
    );
    Ok(())
}

pub(crate) fn missing_service_store_error(settings_file: &Path) -> anyhow::Error {
    let service =
        crate::project::storage::service_of_store(settings_file).filter(|name| !name.is_empty());
    match service {
        Some(service) => match check_service(&service) {
            Err(unknown) => unknown,
            Ok(()) => anyhow::anyhow!(
                "{service} has no instances in the project files. `rbx pl -s {service}` pulls it from Studio, `rbx ba {service} -n NAME -c CLASS` starts it here"
            ),
        },
        None => anyhow::anyhow!(
            "No Renium settings store at {}. Pass a synced service name or a .renium file.",
            settings_file.display()
        ),
    }
}

pub(crate) fn write_store(path: &Path, document: &SettingsBytecode) -> Result<()> {
    let bytes = encode_settings_bytecode(document)?;
    apply_file_mutations(&BTreeMap::from([(path.to_path_buf(), bytes)]), &[])
}

thread_local! {
    /// The stores this command made, as it wrote them.
    static MADE_STORES: RefCell<Vec<(PathBuf, Vec<u8>)>> = const { RefCell::new(Vec::new()) };
}

/// Writes a store the project lacks, with its root alone in it.
pub(crate) fn make_store(settings_file: &Path, service: &str) -> Result<()> {
    let bytes = encode_settings_bytecode(&add_batch::new_store_document(settings_file, service)?)?;
    let written = BTreeMap::from([(settings_file.to_path_buf(), bytes.clone())]);
    apply_file_mutations(&written, &[])?;
    MADE_STORES.with_borrow_mut(|made| made.push((settings_file.to_path_buf(), bytes)));
    Ok(())
}

/// Removes the stores that a command made and then put nothing in: a service
/// with a store is no longer pulled from Studio by itself.
pub(crate) fn remove_unused_stores() {
    for (store, bytes) in MADE_STORES.take() {
        if fs::read(&store).is_ok_and(|held| held == bytes) {
            let _ = fs::remove_file(&store);
        }
    }
}

/// Locks the store of a service, with an empty one made where the project has
/// none.
pub(super) fn lock_or_create_service_store(
    settings_file: &Path,
    service_hint: &str,
) -> Result<HeldStores> {
    pull_missing_service_store(settings_file)?;
    let service = service_hint.trim();
    let is_service = crate::project::storage::names_above(settings_file).is_empty();
    if is_service && !service.is_empty() && !settings_file.exists() {
        check_service(service)?;
    }
    let held = locked_in_line(settings_file, || HeldStores::lock([settings_file]))?;
    if is_gone(settings_file) {
        make_store(settings_file, service)
            .with_context(|| format!("Failed to create {}", settings_file.display()))?;
        list_again();
    }
    Ok(held)
}

/// Gets a service the store its instances are changed in: Studio's, or a new
/// one where the project has only its scripts.
pub(crate) fn find_service_store(settings_file: &Path) -> Result<()> {
    pull_missing_service_store(settings_file)?;
    if !is_gone(settings_file) {
        return Ok(());
    }
    let service = crate::project::storage::service_of_store(settings_file);
    let folder = crate::project::storage::source_directory(settings_file);
    if service.is_some_and(|service| check_service(&service).is_ok())
        && !crate::automation::tools::script_files(&folder).is_empty()
    {
        return make_store(settings_file, "");
    }
    Err(missing_service_store_error(settings_file))
}

/// Locks stores that are there (`find_service_store`) for an edit, in the
/// order `acquire_settings_file_locks` gives them.
pub(super) fn lock_existing_service_stores<'a>(
    settings_files: impl IntoIterator<Item = &'a Path>,
) -> Result<HeldStores> {
    let settings_files = settings_files.into_iter().collect::<Vec<_>>();
    for settings_file in &settings_files {
        find_service_store(settings_file)?;
    }
    let lock = || HeldStores::lock(settings_files.iter().copied());
    (settings_files.first()).map_or_else(lock, |file| locked_in_line(file, lock))
}

/// Where a store's lock stands in the order every command takes store locks
/// in: by its absolute path, whichever way the command spelled it.
pub(super) fn settings_lock_order_key(settings_file: &Path) -> String {
    crate::system::files::path_key(&crate::system::files::absolutize_for_daemon(settings_file))
}

/// Locks several stores, each once, in one order for every command: by their
/// order keys without letter case, so that the order is the same however a
/// command spells them. Two commands that need the same stores then never
/// hold one each while they wait for the other's, which would stop both until
/// a lock times out. A store named twice in different letter case is locked
/// once where the disk takes the lock just taken under the one name for the
/// lock file of the other, which tells also for a store that has no file yet.
pub(super) fn acquire_settings_file_locks<'a>(
    settings_files: impl IntoIterator<Item = &'a Path>,
) -> Result<Vec<SettingsFileLock>> {
    let keyed = |settings_file: &'a Path| {
        let key = settings_lock_order_key(settings_file);
        (key.to_lowercase(), key, settings_file)
    };
    let mut ordered = settings_files.into_iter().map(keyed).collect::<Vec<_>>();
    ordered.sort();
    ordered.dedup_by(|later, earlier| later.1 == earlier.1);
    let mut locks = Vec::<SettingsFileLock>::new();
    let (mut alike, mut spelled) = (0, None);
    for (folded, _, settings_file) in &ordered {
        if spelled != Some(folded) {
            (alike, spelled) = (locks.len(), Some(folded));
        }
        let lock_path = settings_lock_path(settings_file);
        let held = |lock: &SettingsFileLock| same_file(&lock.path, &lock_path);
        if !locks[alike..].iter().any(held) {
            locks.push(acquire_settings_file_lock(settings_file)?);
        }
    }
    Ok(locks)
}

/// The lock file of the store at `settings_file`: in the local state of its
/// project, where Git does not see it come and go, and beside a store that is
/// in none.
fn settings_lock_path(settings_file: &Path) -> PathBuf {
    static FOUND: LazyLock<Recent> = LazyLock::new(Default::default);
    let locks = |folder: &Path| {
        local_state_of(folder).map_or_else(
            || folder.to_path_buf(),
            |(state, inside)| state.join("locks").join(inside),
        )
    };
    let folder = settings_file.parent().unwrap_or(Path::new(""));
    let found = FOUND.get(folder, || Ok(locks(&canonical_path(folder)?)));
    let mut name = settings_file.file_name().unwrap_or_default().to_owned();
    name.push(".lock");
    found
        .map_or_else(|_| locks(folder), |(found, _)| found)
        .join(name)
}

/// What tells a store a command holds the lock of apart from the others it
/// locked: its lock file as the disk knows it, so that a store named under
/// two spellings is one.
pub(super) fn locked_store_key(settings_file: &Path) -> String {
    match identity(&settings_lock_path(settings_file)) {
        Ok(identity) => format!("{identity:?}"),
        Err(_) => settings_lock_order_key(settings_file),
    }
}

pub(super) fn acquire_settings_file_lock(settings_file: &Path) -> Result<SettingsFileLock> {
    if let Some(parent) = settings_file.parent() {
        make_folder(parent)?;
    }
    let path = settings_lock_path(settings_file);
    let locked = || -> io::Result<same_file::Handle> {
        loop {
            let mut options = OpenOptions::new();
            options.create(true).truncate(false).write(true);
            let file = match options.open(&path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    path.parent().map_or(Ok(()), fs::create_dir_all)?;
                    options.open(&path)?
                }
                opened => opened?,
            };
            let file = same_file::Handle::from_file(file)?;
            file.as_file().lock()?;
            // The holder before removed the file; one made since is another lock.
            match same_file::Handle::from_path(&path) {
                Ok(current) if current == file => return Ok(file),
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
    };
    // Denied while the holder before removes the file.
    let file = crate::system::files::retry_denied(locked)
        .with_context(|| format!("Failed to lock {}", settings_file.display()))?;
    Ok(SettingsFileLock { path, _file: file })
}

#[cfg(test)]
mod case_move_tests {
    use super::*;

    #[test]
    fn a_store_waits_for_whoever_holds_it_and_not_for_a_lock_left_behind() {
        let root = crate::tests::support::project_dir("left-lock");
        for store in [
            root.join("instances/Workspace.renium"),
            root.join("x.renium"),
        ] {
            let left = settings_lock_path(&store);
            fs::create_dir_all(left.parent().unwrap()).unwrap();
            fs::write(&left, "4242\n").unwrap();
            let held = acquire_settings_file_lock(&store).unwrap();
            let (got, next) = std::sync::mpsc::channel();
            let waits = std::thread::spawn(move || {
                let lock = acquire_settings_file_lock(&store).unwrap();
                got.send(()).unwrap();
                drop(lock);
            });
            let early = next.recv_timeout(std::time::Duration::from_millis(200));
            assert!(early.is_err(), "two held {}", left.display());
            drop(held);
            waits.join().unwrap();
            next.recv().unwrap();
        }
    }

    /// A command lists a folder once, and again after it put a file there.
    #[test]
    fn a_written_file_is_listed_from_then_on() {
        let root = crate::tests::support::temp_dir("listed-again");
        let _listed = ListedOnce::begin();
        let file = root.join("a.luau");
        assert!(!Listing::of(&root).has(&file));
        let writes = BTreeMap::from([(file.clone(), b"return 1".to_vec())]);
        write_file_mutations(&writes, &[], &BTreeMap::new()).unwrap();
        assert!(Listing::of(&root).has(&file));
    }

    /// An edit that could not be written leaves no entry in the undo history,
    /// and one that follows another of its command leaves that one's.
    #[test]
    fn an_edit_that_failed_leaves_no_undo() {
        let root = crate::tests::support::project_dir("failed-edit");
        let file = root.join("src/ServerStorage/Main.luau");
        let gone = BTreeMap::from([(root.join("src/ServerStorage/Gone.luau"), true)]);
        let none = BTreeMap::new();
        let write = |text: &str, permissions| {
            let writes = BTreeMap::from([(file.clone(), text.as_bytes().to_vec())]);
            write_file_mutations(&writes, &[], permissions)
        };
        let entries = || {
            let entries = fs::read_dir(root.join(".renium/editor-history/sync"));
            let entries = entries.into_iter().flatten().flatten();
            let entries = entries.filter(|entry| entry.path().join("entry.rmp").is_file());
            entries.count()
        };
        let text = || fs::read_to_string(&file).ok();
        let _command = crate::app::context::run_as("ba");
        assert!(write("one", &gone).is_err());
        assert_eq!((text(), entries()), (None, 0));
        assert!(crate::app::context::running_entry(&root).is_none());

        write("one", &none).unwrap();
        let entry = crate::app::context::running_entry(&root).unwrap();
        assert!(write("two", &gone).is_err());
        assert_eq!((text().as_deref(), entries()), (Some("one"), 1));
        let source = root.join("src");
        let id = entry.file_name().unwrap().to_str().unwrap();
        crate::automation::reconcile::history::revert_sync(&root, &source, id).unwrap();
        assert_eq!(text(), None);
    }

    /// A case-only move put back gives its file the bytes it held even where
    /// the rename back fails, and says that it failed. Only Windows lets a
    /// test hold a file so that its rename fails; here the rename fails for a
    /// file that is gone, on every system.
    #[test]
    fn a_case_move_put_back_restores_the_bytes_when_its_rename_fails() {
        let root = crate::tests::support::temp_dir("case-move-back");
        let (from, gone) = (root.join("A.luau"), root.join("gone.luau"));
        fs::write(&from, "edited").unwrap();
        assert!(put_back(&from, &gone, true, b"original").is_err());
        assert_eq!(fs::read(&from).unwrap(), b"original");
    }

    /// A removal the disk takes for a written file, under a name no fold of
    /// letter case pairs with it, keeps that file: the short name Windows
    /// gives a long one where the disk keeps short names, and on macOS a
    /// sigma for a final sigma and a decomposed letter for the composed one.
    /// A disk that keeps the two names apart holds the written file alone
    /// after the edit.
    #[test]
    fn a_removal_the_disk_takes_for_a_written_file_keeps_it() {
        let root = crate::tests::support::temp_dir("case-move-alias");
        let pairs = [
            ("LongScriptName.lua", "LONGSC~1.LUA"),
            ("aς.luau", "aσ.luau"),
            ("é.luau", "e\u{301}.luau"),
        ];
        for (from, to) in pairs {
            let (from, to) = (root.join(from), root.join(to));
            fs::write(&from, "return 1\n").unwrap();
            let writes = BTreeMap::from([(to.clone(), b"return 1\n".to_vec())]);
            apply_file_mutations(&writes, &[from]).unwrap();
            assert_eq!(fs::read(&to).unwrap(), b"return 1\n", "{}", to.display());
            assert_eq!(fs::read_dir(&root).unwrap().count(), 1, "{}", to.display());
            fs::remove_file(&to).unwrap();
        }
    }
}

#[cfg(all(test, unix))]
mod whole_write_tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    /// A folder that takes no new file stands for a full disk.
    #[test]
    fn files_change_only_once_all_of_them_are_written() {
        let root = crate::tests::support::temp_dir("whole-write");
        let (first, full) = (root.join("a.luau"), root.join("z"));
        fs::create_dir(&full).unwrap();
        let last = full.join("b.luau");
        for file in [&first, &last] {
            fs::write(file, "before").unwrap();
        }
        let node = fs::metadata(&first).unwrap().ino();
        let writes = [&first, &last].map(|file| (file.clone(), b"after".to_vec()));
        fs::set_permissions(&full, fs::Permissions::from_mode(0o555)).unwrap();
        let written = write_file_mutations(&writes.into(), &[], &BTreeMap::new());
        fs::set_permissions(&full, fs::Permissions::from_mode(0o755)).unwrap();
        written.unwrap_err();
        assert_eq!(fs::read_to_string(&first).unwrap(), "before");
        assert_eq!(fs::metadata(&first).unwrap().ino(), node, "was replaced");
    }
}

#[cfg(test)]
mod listed_write_tests {
    use super::*;

    #[test]
    fn a_new_store_is_found_by_a_command_that_listed_the_folder_before() {
        let root = crate::tests::support::project_dir("write-listed");
        let source = root.join("src");
        fs::create_dir_all(source.join("Workspace")).unwrap();
        let _listed = ListedOnce::begin();
        let stores = || crate::project::storage::stores_beside(&source).unwrap();
        assert!(stores().is_empty());
        let store = root.join("instances/Workspace.renium");
        let writes = BTreeMap::from([(store.clone(), b"new".to_vec())]);
        write_file_mutations(&writes, &[], &BTreeMap::new()).unwrap();
        assert_eq!(stores(), [store]);
    }
}

#[cfg(test)]
mod source_folder_tests {
    use super::*;
    use crate::settings::bytecode::SETTINGS_BINARY_VERSION;
    use crate::tests::support::settings_instance;

    #[test]
    fn an_init_that_holds_nothing_has_its_own_folder() {
        let rows = [
            ("Shared", "Folder", None),
            ("Kept", "Folder", Some(0)),
            ("A", "ModuleScript", Some(1)),
            ("Tool", "ModuleScript", Some(1)),
        ];
        let document = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: (rows.into_iter())
                .map(|(name, class, above)| settings_instance(name, name, class, above))
                .collect(),
        };
        let file = |path: &str| Some(PathBuf::from(path));
        let tool = file("shared/Kept/Tool/init.luau");
        let paths = [None, None, file("shared/Kept/A.luau"), tool];
        let folders = source_folders_by_index(&document, &paths);
        assert_eq!(folders[&1], Path::new("shared/Kept"));
        assert_eq!(folders[&3], Path::new("shared/Kept/Tool"));
    }
}

#[cfg(test)]
mod closest_name_tests {
    #[test]
    fn one_of_two_spellings_is_offered_whatever_their_order() {
        for names in [["ShopId", "ShopID"], ["ShopID", "ShopId"]] {
            assert_eq!(super::closest_property_names("ShopIt", names), ["ShopID"]);
        }
    }
}

#[cfg(test)]
mod content_successor_tests {
    use super::*;
    use crate::settings::bytecode::SETTINGS_BINARY_VERSION;

    #[test]
    fn a_content_id_is_stored_under_the_name_studio_saves_it() {
        assert_eq!(
            content_successor("Animation", "AnimationId").as_deref(),
            Some("AnimationContent")
        );
        assert_eq!(content_successor("Part", "Transparency"), None);
        assert_eq!(content_successor("Sound", "Volume"), None);

        let mut animation =
            SettingsBytecodeInstance::new("a".into(), "Idle".into(), "Animation".into(), None);
        animation
            .properties
            .insert("AnimationContent".into(), json!("rbxassetid://1"));
        animation
            .properties
            .insert("AnimationId".into(), json!("rbxassetid://1"));
        let mut document = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![animation],
        };
        let mut value = json!("rbxassetid://2");
        let (name, differs, _) = stored_property_edit(
            &mut document,
            0,
            "AnimationId",
            &mut value,
            PropertyScope::Auto,
        )
        .unwrap();
        assert_eq!((name.as_str(), differs), ("AnimationContent", true));
        assert_eq!(value, json!("rbxassetid://2"));
        assert!(!document.instances[0].properties.contains_key("AnimationId"));

        let mut decal =
            SettingsBytecodeInstance::new("d".into(), "Mark".into(), "Texture".into(), None);
        for name in ["TextureContent", "ColorMapContent"] {
            decal
                .properties
                .insert(name.into(), json!("rbxassetid://1"));
        }
        let mut document = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![decal],
        };
        for (requested, text) in [
            ("Texture", "rbxassetid://3"),
            ("ColorMap", "rbxassetid://4"),
        ] {
            let mut value = json!(text);
            stored_property_edit(&mut document, 0, requested, &mut value, PropertyScope::Auto)
                .unwrap();
            let properties = &mut document.instances[0].properties;
            let stored = properties.entry(
                if requested == "Texture" {
                    "TextureContent"
                } else {
                    "ColorMapContent"
                }
                .to_string(),
            );
            stored.or_insert(Value::Null).clone_from(&value);
            assert_eq!(properties.len(), 2, "{properties:?}");
            assert!(properties.values().all(|held| held == &json!(text)));
        }
    }

    #[test]
    fn an_attribute_in_another_case_is_the_one_there_is() {
        let mut part =
            SettingsBytecodeInstance::new("p".into(), "Door".into(), "Part".into(), None);
        part.attributes.insert("Coins".into(), json!(1));
        let mut document = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![part],
        };
        for (given, differs) in [("coins", true), ("Coins", false)] {
            let (value, scope) = (&mut json!(5), PropertyScope::Auto);
            let edit = stored_property_edit(&mut document, 0, given, value, scope).unwrap();
            assert_eq!((edit.0.as_str(), edit.1), ("Coins", differs));
        }
    }

    fn locked(stores: &[PathBuf]) -> Vec<String> {
        let locks = acquire_settings_file_locks(stores.iter().map(PathBuf::as_path)).unwrap();
        let listed = fs::read_dir(stores[0].parent().unwrap()).unwrap();
        assert_eq!(listed.count(), 0, "a store's folder shows no lock");
        let name = |lock: &SettingsFileLock| lock.path.file_name().map(|name| name.to_owned());
        let names = locks.iter().filter_map(name);
        names
            .map(|name| name.to_string_lossy().to_lowercase())
            .collect()
    }

    /// Stores are locked in one order however a command spells them, and out
    /// of the project's own folders, where Git would add the locks.
    #[test]
    fn stores_are_locked_in_one_order_in_any_spelling() {
        let root = crate::tests::support::temp_dir("store-lock-order");
        crate::project::version_control::ensure_renium_local_state_ignored(&root).unwrap();
        let root = root.join("src");
        let first = locked(&[root.join("ä.renium"), root.join("Ö.renium")]);
        let second = locked(&[root.join("Ä.renium"), root.join("ö.renium")]);
        assert_eq!(first, ["ä.renium.lock", "ö.renium.lock"]);
        assert_eq!(second, first);
        fs::remove_dir_all(root.parent().unwrap()).unwrap();
    }
}

#[cfg(test)]
mod stored_name_tests {
    use super::*;

    #[test]
    fn a_script_file_is_changed_by_another_text_alone() -> Result<()> {
        let file = crate::tests::support::temp_dir("written-source").join("Main.luau");
        for (text, changed) in [("one", true), ("one", false), ("two", true)] {
            assert_eq!(write_source(&file, text)?, changed, "{text}");
            assert_eq!(fs::read_to_string(&file)?, text);
        }
        Ok(())
    }

    #[test]
    fn a_property_is_named_as_its_instance_holds_it() {
        let named = |held: &str, asked: &str| {
            let root =
                crate::tests::support::settings_instance("root", "StarterGui", "StarterGui", None);
            let mut icon =
                crate::tests::support::settings_instance("icon", "Icon", "ImageButton", Some(0));
            icon.properties.insert(held.into(), json!(1));
            let document = crate::tests::support::settings_document(vec![root, icon]);
            let name = canonical_stored_property_name(&document, 1, asked, PropertyScope::Auto);
            name.unwrap()
        };
        for (held, asked, name) in [
            ("ImageContent", "Image", Some("ImageContent")),
            ("Visible", "Image", None),
            ("NotKnownYet", "notknownyet", Some("NotKnownYet")),
            ("NotKnownYet", "NotKnownYet", None),
        ] {
            assert_eq!(named(held, asked).as_deref(), name, "{held} {asked}");
        }
    }
}
