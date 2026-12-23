use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rbx_dom_weak::types::VariantType as RbxVariantType;
use rbx_reflection::DataType as RbxDataType;
use serde::Deserialize;
use serde_json::{Map, Value, json};

pub(crate) mod add_batch;
pub(crate) mod answer;
pub(crate) mod edit;
pub(crate) mod explorer;
pub(crate) mod missing;
pub(crate) mod query;
pub(crate) mod references;
pub(crate) mod search;
pub(crate) mod store_index;
pub(crate) mod tree_text;
pub(crate) mod value_text;

use crate::app::output::{OutputMode, ReportedFailure, print_json_output};
use crate::app::timing::current_millis;
use crate::automation::reconcile::history::{SyncHistory, keep_scripts, record_published_files};
use crate::bytecode::answer::{LISTED, Refusals, listed, listed_paths};
use crate::bytecode::edit::{
    bytecode_service_name, collect_settings_subtree_preorder, reject_package_link_instance_mutation,
};
use crate::bytecode::explorer::{
    BytecodeNodeProjection, TextForm, insert_top_field, parse_requested_fields,
    text_form_prints_fields,
};
use crate::bytecode::query::{
    BytecodeInstanceTarget, parse_property_scope, resolve_bytecode_instance_index,
};
use crate::bytecode::search::{Field, FieldScope, Search, StoreInstance, Test};
use crate::cli::{
    BytecodeApplyPropertyBatchArgs, BytecodeFileArgs, BytecodeGetPropertyArgs,
    BytecodeInstanceSelectorArgs, BytecodeSetPropertyArgs, BytecodeSetSourceArgs,
    FIND_DEFAULT_FIELDS, FindArgs, HighLevelTargetArgs, INSPECT_DEFAULT_FIELDS, InspectArgs,
    ProjectSourceArgs, TREE_DEFAULT_FIELDS, TreeArgs, UiArgs,
};
use crate::daemon::is_process_alive;
use crate::editor::document::is_protected_engine_container;
use crate::editor::paths::{
    ServiceScripts, build_editor_instance_path_parts, build_editor_instance_paths,
    build_editor_instance_paths_for_indices, build_editor_source_paths_by_index,
    document_instance_index_by_path_unique, path_ordinals_match, script_file_names,
};
use crate::editor::sync::is_lua_source_class;
use crate::editor::types::EditorInstancePath;
use crate::project::commands::load_structural_project;
use crate::project::config;
use crate::project::layout::configured_project_layout;
use crate::project::package_links::{LinkEnforcement, build_loaded_project_link_enforcement};
use crate::rbx::decode::rbx_variant_to_settings_json;
use crate::rbx::encode::{
    rbx_logical_property_name, rbx_model_property_descriptor, rbx_property_descriptor,
};
use crate::rbx::model::{
    BytecodeModelImportRefs, canonicalize_settings_references_for_move,
    canonicalize_settings_references_for_moves, source_structure_settings_document,
};
use crate::roblox::services::without_game;
use crate::settings::bytecode::blocks::RowReader;
use crate::settings::bytecode::property_edit::{
    RetainedPropertyColumns, decode_for_property_edit, read_for_property_edit,
    read_for_structural_edit,
};
use crate::settings::bytecode::{
    SETTINGS_BINARY_VERSION, SettingsBytecode, SettingsBytecodeInstance, encode_settings_bytecode,
    stabilize_reference_objects,
};
use crate::settings::equivalence::legacy_property_migration;
use crate::settings::instance::{self as instance_api, PropertyScope};
use crate::settings::tree::{editor_service_root_index, settings_children_by_parent};
use crate::snapshot::export::{ExportProjectStage, is_store_path};
use crate::system::files::{
    absolutize_under, canonical_path, case_folded_path_key, exact_path_key, path_key,
    read_file_if_present, service_settings_path, set_path_readonly,
    validate_filesystem_instance_name, write_bytes_if_changed,
};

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

fn parse_cli_value(
    attribute: bool,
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
        bail!("Provide exactly one value: --value-json/--json, --str, --num, --bool, or --null");
    }
    if let Some(value_json) = value_json {
        if value_json == "-" {
            let piped = crate::app::context::read_stdin_to_string()?;
            return crate::rbx::encode::given_value(piped.trim(), attribute);
        }
        return crate::rbx::encode::given_value(value_json, attribute);
    }
    if let Some(value_str) = value_str {
        return Ok(Value::String(value_str.to_string()));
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
    if rbx_model_property_descriptor(database, class_name, property).is_some()
        || rbx_logical_property_name(database, class_name, property).is_some()
    {
        return Ok(());
    }
    bail!(
        "Property {property:?} does not exist on {class_name}; use --scope property only for an unlisted Roblox property"
    )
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
    with_scripts_of_files(path, SettingsBytecode::read_by_rows(path)?)
}

/// `read_store` for a command that answers for the whole store
/// (`SettingsBytecode::read_whole_by_rows`).
pub(crate) fn read_whole_store(path: &Path) -> Result<(SettingsBytecode, Option<RowReader>)> {
    with_scripts_of_files(path, SettingsBytecode::read_whole_by_rows(path)?)
}

fn with_scripts_of_files(
    path: &Path,
    read: (SettingsBytecode, Option<RowReader>),
) -> Result<(SettingsBytecode, Option<RowReader>)> {
    let read = with_run_contexts(read)?;
    Ok(match ServiceScripts::merged(path, &read.0)? {
        Some((document, _)) => (document, None),
        None => read,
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
/// (`blocks::damaged`), for a command that read its store whole.
pub(crate) fn read_store_checked(path: &Path) -> Result<(SettingsBytecode, Option<RowReader>)> {
    if crate::settings::bytecode::blocks::damaged(path) {
        return Ok((read_decoded_store(path)?, None));
    }
    read_store(path)
}

/// The scripts and values of a store, decoded whole, as `read_store` gives
/// them.
fn read_decoded_store(path: &Path) -> Result<SettingsBytecode> {
    let document = SettingsBytecode::read_file(path)?;
    let merged = ServiceScripts::merged(path, &document)?;
    Ok(merged.map_or(document, |(document, _)| document))
}

/// A store as a command that adds, removes or moves instances reads it
/// (`read_for_structural_edit`): a store read by its instances gives each
/// Script its RunContext, which names its source file.
pub(crate) fn read_store_for_structure(
    path: &Path,
) -> Result<(SettingsBytecode, RetainedPropertyColumns)> {
    let _span = crate::app::profile::span("store read by instances");
    read_store_for_edit(path, read_for_structural_edit(path)?)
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
    let Some((merged, moves)) = ServiceScripts::merged(path, document)? else {
        return Ok(None);
    };
    for (from, to) in &moves {
        fs::create_dir_all(to.parent().context("A script file has no folder")?)?;
        fs::rename(from, to).with_context(|| format!("Failed to move {}", from.display()))?;
    }
    Ok(Some(merged))
}

/// Writes the scripts that have files now into the store at `path`; whether
/// it lacked some or held others.
pub(crate) fn take_in_script_files(path: &Path) -> Result<bool> {
    let _lock = acquire_settings_file_lock(path)?;
    let (document, _) = with_run_contexts(SettingsBytecode::read_by_rows(path)?)?;
    let merged = placed_scripts(path, &document)?;
    if let Some(merged) = &merged {
        merged.write_file(path)?;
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
    children_by_parent: Vec<Vec<usize>>,
    path_segments_by_index: Vec<Option<Vec<String>>>,
    path_ordinals_by_index: Vec<Option<Vec<usize>>>,
    canonical_settings_ids_by_index: Vec<Option<String>>,
    source_paths_by_index: Vec<Option<PathBuf>>,
    _projection: Option<config::ProjectionStage>,
}

impl HighLevelBytecodeContext {
    fn instance(&self, index: usize) -> StoreInstance<'_> {
        StoreInstance {
            document: &self.document,
            index,
            paths: (&self.path_segments_by_index, &self.path_ordinals_by_index),
            folded_names: None,
        }
    }

    fn fill(&mut self, indices: &[usize]) -> Result<()> {
        fill_rows(&mut self.document, self.rows.as_mut(), indices)
    }

    fn projection<'a>(
        &'a self,
        mode: OutputMode,
        fields: Option<&'a HashSet<String>>,
    ) -> BytecodeNodeProjection<'a> {
        BytecodeNodeProjection {
            document: &self.document,
            children_by_parent: &self.children_by_parent,
            path_segments_by_index: &self.path_segments_by_index,
            path_ordinals_by_index: &self.path_ordinals_by_index,
            canonical_settings_ids_by_index: &self.canonical_settings_ids_by_index,
            source_paths_by_index: &self.source_paths_by_index,
            mode,
            fields,
        }
    }
}

fn no_project_error(project_root: &Path) -> anyhow::Error {
    anyhow::anyhow!(
        "No Renium project in {} or its parents; run the command from the project folder, pass -r DIR, or create one with `rbx init`",
        project_root.display()
    )
}

fn high_level_context(
    project_root: &Path,
    src_root: &Path,
    service: &str,
) -> Result<HighLevelBytecodeContext> {
    validate_filesystem_instance_name(service, "service")?;
    let (project_root, src_root) = configured_project_layout(project_root, src_root)?;
    let src_root = absolutize_under(&project_root, &src_root);
    let canonical_service_dir = src_root.join(service);
    let settings_file = service_settings_path(&canonical_service_dir);
    pull_missing_service_store(&settings_file);
    let loaded = config::try_load_project(None, Some(&project_root))?
        .filter(|loaded| absolutize_under(&loaded.root, &loaded.project.source_root) == src_root);
    let projection = loaded.as_ref().map(config::stage_project).transpose()?;
    let service_dir = projection
        .as_ref()
        .map_or(canonical_service_dir, |stage| stage.root().join(service));
    let projected_settings = service_settings_path(&service_dir);
    let (document, rows) = if projected_settings.exists() {
        read_store(&projected_settings)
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
        (document, None)
    } else if loaded.is_none() {
        return Err(no_project_error(&project_root));
    } else {
        return Err(missing_service_store_error(&settings_file));
    };
    let children_by_parent = settings_children_by_parent(&document);
    let (path_segments_by_index, path_ordinals_by_index) =
        build_editor_instance_path_parts(&document, service);
    let canonical_settings_ids_by_index = document
        .instances
        .iter()
        .map(|instance| {
            projection
                .as_ref()
                .and_then(|stage| stage.canonical_identity(&instance.settings_id))
                .map_or_else(
                    || Some(instance.settings_id.clone()),
                    |(_, settings_id)| Some(settings_id.to_string()),
                )
        })
        .collect();
    let mut source_paths_by_index =
        build_editor_source_paths_by_index(&document, service, &service_dir);
    if let (Some(loaded), Some(projection)) = (loaded.as_ref(), projection.as_ref()) {
        for source in &mut source_paths_by_index {
            let Some(path) = source.as_ref() else {
                continue;
            };
            let Ok(relative) = path.strip_prefix(projection.root()) else {
                *source = None;
                continue;
            };
            *source = config::staged_path_to_project_source(loaded, relative)?
                .map(|path| canonical_path(&path).unwrap_or(path));
        }
    }

    Ok(HighLevelBytecodeContext {
        service: service.to_string(),
        settings_file,
        document,
        rows,
        children_by_parent,
        path_segments_by_index,
        path_ordinals_by_index,
        canonical_settings_ids_by_index,
        source_paths_by_index,
        _projection: projection,
    })
}

pub(crate) fn stabilize_reference_output(
    document: &SettingsBytecode,
    path_segments_by_index: &[Option<Vec<String>>],
    path_ordinals_by_index: &[Option<Vec<usize>>],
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
        if let (Some(Some(path_segments)), Some(Some(path_ordinals))) = (
            path_segments_by_index.get(index),
            path_ordinals_by_index.get(index),
        ) {
            object.insert("pathSegments".to_string(), json!(path_segments));
            object.insert("pathOrdinals".to_string(), json!(path_ordinals));
        }
    });
}

struct HighLevelSelection {
    service: String,
    value: Option<String>,
}

fn high_level_service_and_value(
    project: &ProjectSourceArgs,
    explicit_service: Option<&str>,
    first: Option<&str>,
    second: Option<&str>,
    command: &str,
) -> Result<HighLevelSelection> {
    let given = |value: Option<&str>| {
        let value = value.filter(|value| !value.trim().is_empty());
        value.map(ToString::to_string)
    };
    if let Some(service) = given(explicit_service) {
        let value = match (given(first), given(second)) {
            (Some(first), Some(second)) => Some(format!("{} {}", first.trim(), second.trim())),
            (first, second) => first.or(second),
        };
        return Ok(HighLevelSelection { service, value });
    }

    let first = given(first)
        .with_context(|| format!("Provide a service: {command} <SERVICE> [TARGET_OR_QUERY]"))?;
    let known = |name: &str| project_knows_service(&project.project_root, &project.src_root, name);
    let second = given(second);
    if known(&first) {
        return Ok(HighLevelSelection {
            service: first,
            value: second,
        });
    }
    let target = match second {
        Some(second) => format!("{first}.{second}"),
        None => first,
    };
    // The whole dotted string stays the target: the service becomes the
    // root segment, so a child that carries the service's own name still
    // resolves as a child.
    if let Some((service, _)) = split_leading_service(&target, known) {
        return Ok(HighLevelSelection {
            service,
            value: Some(target),
        });
    }
    let (service, path) = instance_in_any_service(project, &target)?;
    eprintln!("{target} is {path}");
    Ok(HighLevelSelection {
        service,
        value: Some(path),
    })
}

/// The service and the path of the one instance a name or the end of a path
/// (`Models.Zombies`) means where no service is given; of several the one
/// nearest its service, when no other is as near.
fn instance_in_any_service(project: &ProjectSourceArgs, target: &str) -> Result<(String, String)> {
    let (names, ordinals) = split_inline_ordinals(high_level_split_path(target));
    let mut found = Vec::new();
    for service in saved_services(project)? {
        let ctx = high_level_context(&project.project_root, &project.src_root, &service)?;
        let paths = ctx
            .path_segments_by_index
            .iter()
            .zip(&ctx.path_ordinals_by_index);
        for (path, numbers) in paths {
            let (Some(path), Some(numbers)) = (path, numbers) else {
                continue;
            };
            if path.ends_with(&names) && (ordinals.is_empty() || numbers.ends_with(&ordinals)) {
                let text = explorer::compact_path_string(path, Some(numbers));
                let text = text.unwrap_or_else(|| json!(path).to_string());
                found.push((path.len(), service.clone(), text));
            }
        }
    }
    found.sort_by_key(|(depth, ..)| *depth);
    match found.as_slice() {
        [] => bail!(
            "No service or instance is named {target}; `rbx f {target}` finds names that hold it"
        ),
        [(_, service, path)] => Ok((service.clone(), path.clone())),
        [(depth, service, path), (next, ..), ..] if depth < next => {
            Ok((service.clone(), path.clone()))
        }
        _ => {
            let paths = found.iter().take(5).map(|(.., path)| path.as_str());
            bail!(
                "{} instances are named {target}, give one by its path: {}{}",
                found.len(),
                paths.collect::<Vec<_>>().join(", "),
                if found.len() > 5 { ", ..." } else { "" }
            )
        }
    }
}

/// `StarterGui.Main.HUD.Timer` given as the only positional names the service
/// first; the rest is the dotted path inside it.
fn split_leading_service(
    raw: &str,
    known_service: impl Fn(&str) -> bool,
) -> Option<(String, String)> {
    let (service, path) = raw.trim().split_once(['.', '/', '\\'])?;
    let service = service.trim();
    let path = path.trim();
    if service.is_empty() || path.is_empty() || !known_service(service) {
        return None;
    }
    Some((service.to_string(), path.to_string()))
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
    service_settings_path(&absolutize_under(&project_root, &src_root).join(name)).is_file()
}

pub(super) fn high_level_split_path(raw: &str) -> Vec<String> {
    without_game(raw)
        .split(['/', '\\', '.'])
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .map(ToString::to_string)
        .collect()
}

pub(super) fn parse_path_segments(raw: &str) -> Result<Vec<String>> {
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

pub(super) fn high_level_path_segments(raw: &str, service: &str) -> Result<Vec<String>> {
    let mut segments = parse_path_segments(raw)?;
    if segments
        .first()
        .is_none_or(|segment| segment.as_str() != service)
    {
        segments.insert(0, service.to_string());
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
        let ordinal = segment
            .strip_suffix(']')
            .and_then(|rest| rest.rsplit_once('['))
            .filter(|(name, digits)| {
                !name.is_empty() && !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
            })
            .and_then(|(name, digits)| digits.parse::<usize>().ok().map(|n| (name.to_string(), n)))
            .filter(|(_, n)| *n >= 1);
        match ordinal {
            Some((name, n)) => {
                any = true;
                bare.push(name);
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

const HIGH_LEVEL_AMBIGUITY_LIMIT: usize = 20;

enum HighLevelTargetResolution {
    Found(usize),
    Ambiguous(Vec<usize>),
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
    !raw.is_empty()
        && (raw.contains(['/', '\\'])
            || raw
                .get(raw.len().saturating_sub(7)..)
                .is_some_and(|suffix| suffix.eq_ignore_ascii_case(".renium")))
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
        validate_filesystem_instance_name(&service, "service")?;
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

    bail!("Provide a settings file or service")
}

/// With `-f STORE` or `-s SERVICE` the store is named, so the first
/// positional is the target, not a service; clap still parses it into the
/// service slot. Returns the positional the target displaced, if any.
pub(super) fn adopt_positional_target(
    input: &mut BytecodeFileArgs,
    explicit_service: Option<&str>,
    selector: &mut BytecodeInstanceSelectorArgs,
) -> Option<String> {
    let store_named = input.settings_file.is_some()
        || explicit_service.is_some_and(|service| !service.trim().is_empty());
    if !store_named
        || input
            .service_or_file
            .as_deref()
            .is_none_or(bytecode_input_looks_like_settings_file)
    {
        return None;
    }
    let target = input.service_or_file.take();
    std::mem::replace(&mut selector.target, target)
}

/// Commands with one target refuse a second positional after it.
pub(crate) fn adopt_single_positional_target(
    input: &mut BytecodeFileArgs,
    explicit_service: Option<&str>,
    selector: &mut BytecodeInstanceSelectorArgs,
) -> Result<()> {
    if adopt_positional_target(input, explicit_service, selector).is_some() {
        bail!("Give the target once: as the positional argument, --path or one selector option");
    }
    Ok(())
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
    pull_missing_service_store(&settings_file);
    if !settings_file.exists() {
        return Err(missing_service_store_error(&settings_file));
    }
    let (document, rows) = read_store(&settings_file)
        .with_context(|| format!("Failed to read {}", settings_file.display()))?;
    let service = bytecode_service_name(&document, &settings_file, &service_hint);
    Ok((settings_file, document, rows, service))
}

pub(super) fn parse_bytecode_path_segments(
    raw: Option<&str>,
    service: &str,
) -> Result<Option<Vec<String>>> {
    match raw.map(str::trim).filter(|value| !value.is_empty()) {
        Some(raw) if service.is_empty() && raw.starts_with('[') => Ok(Some(
            serde_json::from_str::<Vec<String>>(raw)
                .with_context(|| format!("Invalid path JSON: {raw}"))?,
        )),
        Some(raw) if service.is_empty() => {
            let segments = high_level_split_path(raw);
            if segments.is_empty() {
                bail!("Path target cannot be empty");
            }
            Ok(Some(segments))
        }
        Some(raw) => Ok(Some(high_level_path_segments(raw, service)?)),
        None => Ok(None),
    }
}

pub(super) struct ResolvedBytecodeSelector {
    pub index: usize,
    pub path_segments: Option<Vec<String>>,
}

pub(super) fn resolve_bytecode_selector(
    document: &SettingsBytecode,
    service: &str,
    selector: &BytecodeInstanceSelectorArgs,
    not_found: &str,
) -> Result<ResolvedBytecodeSelector> {
    let _span = crate::app::profile::span("edit target resolve");
    if let Some(target) = selector
        .target
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if bytecode_selector_args_specified(selector) {
            bail!(
                "Give the target once: as the positional argument, --path or one selector option"
            );
        }
        return Ok(ResolvedBytecodeSelector {
            index: query::resolve_document_target(document, target)?,
            path_segments: None,
        });
    }
    let path_segments =
        parse_bytecode_path_segments(selector.path_segments_json.as_deref(), service)?;
    let path_ordinals = if path_segments.is_some() {
        high_level_path_ordinals(Some(&selector.path_ordinals_json))?
    } else {
        Vec::new()
    };
    let index = resolve_bytecode_instance_index(
        document,
        BytecodeInstanceTarget {
            path_segments: path_segments.as_deref(),
            path_ordinals: &path_ordinals,
            index: selector.index,
            settings_id: selector.settings_id.as_deref(),
            name: selector.name.as_deref(),
            class_name: selector.class_name.as_deref(),
        },
        not_found,
    )?;
    Ok(ResolvedBytecodeSelector {
        index,
        path_segments,
    })
}

/// Property reads and writes without a selector address the service itself,
/// so `bg Workspace -p Gravity` works like `in Workspace`.
pub(super) fn resolve_bytecode_selector_or_service_root(
    document: &SettingsBytecode,
    service: &str,
    selector: &BytecodeInstanceSelectorArgs,
    not_found: &str,
) -> Result<ResolvedBytecodeSelector> {
    let unselected = !service.is_empty()
        && selector
            .target
            .as_deref()
            .is_none_or(|value| value.trim().is_empty())
        && !bytecode_selector_args_specified(selector);
    if unselected && let Some(index) = editor_service_root_index(document, service) {
        return Ok(ResolvedBytecodeSelector {
            index,
            path_segments: None,
        });
    }
    resolve_bytecode_selector(document, service, selector, not_found)
}

fn bytecode_selector_args_specified(selector: &BytecodeInstanceSelectorArgs) -> bool {
    selector
        .path_segments_json
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
        || selector.index.is_some()
        || selector
            .settings_id
            .as_deref()
            .is_some_and(|value| !value.is_empty())
        || selector
            .name
            .as_deref()
            .is_some_and(|value| !value.is_empty())
        || selector
            .class_name
            .as_deref()
            .is_some_and(|value| !value.is_empty())
}

pub(super) fn ensure_bytecode_service_path_segments(
    path_segments: &[String],
    service: &str,
) -> Vec<String> {
    if path_segments
        .first()
        .is_some_and(|segment| segment == service)
    {
        path_segments.to_vec()
    } else {
        let mut out = Vec::with_capacity(path_segments.len() + 1);
        out.push(service.to_string());
        out.extend(path_segments.iter().cloned());
        out
    }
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
    let segments = path.split('.').map(str::to_string).collect::<Vec<_>>();
    let service = segments.first()?;
    let (project_root, src_root) = configured_project_layout(root, src).ok()?;
    if validate_filesystem_instance_name(service, "service").is_err()
        || !service_settings_path(&absolutize_under(&project_root, &src_root).join(service))
            .is_file()
    {
        return None;
    }
    let ctx = high_level_context(root, src, service).ok()?;
    let [index] = high_level_match_path_candidates(&ctx, &segments)[..] else {
        return None;
    };
    ctx.children_by_parent
        .get(index)?
        .iter()
        .any(|child| ctx.document.instances[*child].name == missing)
        .then(|| format!(
            "the saved place has {missing} in {path}; it is not there in this session (not replicated or streamed in yet, or removed by a script)"
        ))
}

fn high_level_match_path_candidates(
    ctx: &HighLevelBytecodeContext,
    segments: &[String],
) -> Vec<usize> {
    ctx.path_segments_by_index
        .iter()
        .enumerate()
        .filter_map(|(index, candidate)| {
            candidate
                .as_ref()
                .is_some_and(|path_segments| path_segments == segments)
                .then_some(index)
        })
        .collect()
}

fn high_level_match_name_candidates(ctx: &HighLevelBytecodeContext, name: &str) -> Vec<usize> {
    let named = ctx
        .document
        .instances
        .iter()
        .enumerate()
        .filter_map(|(index, instance)| (instance.name == name).then_some(index))
        .collect::<Vec<_>>();
    query::prefer_shallowest(&ctx.document, &named)
}

fn high_level_match_class_candidates(
    ctx: &HighLevelBytecodeContext,
    class_name: &str,
) -> Vec<usize> {
    ctx.document
        .instances
        .iter()
        .enumerate()
        .filter_map(|(index, instance)| (instance.class_name == class_name).then_some(index))
        .collect()
}

fn high_level_candidate_resolution(candidates: Vec<usize>) -> Result<HighLevelTargetResolution> {
    match candidates.len() {
        0 => bail!("No matching instance"),
        1 => Ok(HighLevelTargetResolution::Found(candidates[0])),
        _ => Ok(HighLevelTargetResolution::Ambiguous(candidates)),
    }
}

fn high_level_ambiguity_nodes(
    ctx: &HighLevelBytecodeContext,
    indices: &[usize],
    mode: OutputMode,
) -> Vec<Value> {
    let fields = parse_requested_fields(Some("lookup,ords"));
    let projection = ctx.projection(mode, fields.as_ref());
    indices
        .iter()
        .take(HIGH_LEVEL_AMBIGUITY_LIMIT)
        .map(|index| projection.node(*index, false))
        .collect()
}

/// Same-named matches under one parent share their path; compact output
/// prints it once and lists each match by id and ordinal.
fn high_level_shared_ambiguity(
    ctx: &HighLevelBytecodeContext,
    indices: &[usize],
) -> Option<(Value, Option<String>, Vec<Value>)> {
    let shown = &indices[..indices.len().min(HIGH_LEVEL_AMBIGUITY_LIMIT)];
    let first = ctx.path_segments_by_index.get(*shown.first()?)?.as_ref()?;
    if !shown.iter().all(|index| {
        ctx.path_segments_by_index
            .get(*index)
            .and_then(|segments| segments.as_ref())
            == Some(first)
    }) {
        return None;
    }
    let path = match crate::bytecode::explorer::compact_path_string(first, None) {
        Some(path) => Value::String(path),
        None => Value::Array(
            first
                .iter()
                .map(|segment| Value::String(segment.clone()))
                .collect(),
        ),
    };
    let class_name = &ctx.document.instances[shown[0]].class_name;
    let same_class = shown
        .iter()
        .all(|index| &ctx.document.instances[*index].class_name == class_name);
    let matches = shown
        .iter()
        .map(|index| {
            let instance = &ctx.document.instances[*index];
            let ordinal = ctx
                .path_ordinals_by_index
                .get(*index)
                .and_then(|ordinals| ordinals.as_ref())
                .and_then(|ordinals| ordinals.last().copied())
                .unwrap_or(1);
            let mut node = Map::new();
            node.insert(
                "id".to_string(),
                Value::String(instance.settings_id.clone()),
            );
            node.insert("ord".to_string(), json!(ordinal as u64));
            if !same_class {
                node.insert("c".to_string(), Value::String(instance.class_name.clone()));
            }
            Value::Object(node)
        })
        .collect();
    Some((path, same_class.then(|| class_name.clone()), matches))
}

fn high_level_print_ambiguity(
    ctx: &mut HighLevelBytecodeContext,
    mode: OutputMode,
    indices: &[usize],
    pretty: bool,
) -> Result<()> {
    let mut response = Map::new();
    insert_top_field(
        &mut response,
        mode,
        "error",
        Value::String("ambiguous".to_string()),
    );
    insert_top_field(&mut response, mode, "count", json!(indices.len() as u64));
    if indices.len() > HIGH_LEVEL_AMBIGUITY_LIMIT {
        insert_top_field(&mut response, mode, "truncated", Value::Bool(true));
    }
    let shared = if mode.uses_short_keys() {
        high_level_shared_ambiguity(ctx, indices)
    } else {
        None
    };
    match shared {
        Some((path, class_name, matches)) => {
            response.insert("path".to_string(), path);
            if let Some(class_name) = class_name {
                response.insert("c".to_string(), Value::String(class_name));
            }
            insert_top_field(&mut response, mode, "matches", Value::Array(matches));
        }
        None => {
            ctx.fill(&indices[..indices.len().min(HIGH_LEVEL_AMBIGUITY_LIMIT)])?;
            let mut nodes = high_level_ambiguity_nodes(ctx, indices, mode);
            if mode.uses_short_keys() {
                // A field every match shares is printed once at the top.
                for key in ["n", "c"] {
                    let shared = nodes
                        .first()
                        .and_then(|node| node.get(key))
                        .cloned()
                        .filter(|value| nodes.iter().all(|node| node.get(key) == Some(value)));
                    if let Some(value) = shared {
                        for node in nodes.iter_mut().filter_map(Value::as_object_mut) {
                            node.remove(key);
                        }
                        response.insert(key.to_string(), value);
                    }
                }
            }
            insert_top_field(&mut response, mode, "matches", Value::Array(nodes));
        }
    }
    print_json_output(&Value::Object(response), pretty)?;
    Err(ReportedFailure.into())
}

/// The instance a path ending in `Spawn3` means when nothing has that name
/// but several siblings are named `Spawn`: the third of them, which the tree
/// prints inside `Spawn[1-10]`. Says on stderr how the path was read.
fn numbered_sibling(ctx: &HighLevelBytecodeContext, segments: &[String]) -> Option<usize> {
    let last = segments.last()?;
    let name = last.trim_end_matches(|character: char| character.is_ascii_digit());
    if name.is_empty() || name.len() == last.len() {
        return None;
    }
    let number = last[name.len()..].parse::<usize>().ok()?;
    let mut siblings = segments.to_vec();
    *siblings.last_mut()? = name.to_string();
    let named = high_level_match_path_candidates(ctx, &siblings);
    let count = named.len();
    let mut numbered = named.into_iter().filter(|index| {
        ctx.path_ordinals_by_index
            .get(*index)
            .and_then(|ordinals| ordinals.as_ref())
            .and_then(|ordinals| ordinals.last().copied())
            == Some(number)
    });
    let found = numbered
        .next()
        .filter(|_| count > 1 && numbered.next().is_none())?;
    eprintln!("nothing is named {last}; read as {name}[{number}], one of {count} named {name}");
    Some(found)
}

fn high_level_resolve_path_candidates(
    ctx: &HighLevelBytecodeContext,
    segments: &[String],
    ordinals: &[usize],
) -> Result<HighLevelTargetResolution> {
    let path_label = segments.join(".");
    let candidates = high_level_match_path_candidates(ctx, segments);
    if candidates.is_empty()
        && ordinals.is_empty()
        && let Some(index) = numbered_sibling(ctx, segments)
    {
        return Ok(HighLevelTargetResolution::Found(index));
    }
    if !ordinals.is_empty() {
        let matched = candidates
            .into_iter()
            .filter(|index| {
                ctx.path_ordinals_by_index
                    .get(*index)
                    .and_then(|candidate| candidate.as_ref())
                    .is_some_and(|candidate| path_ordinals_match(candidate, ordinals))
            })
            .collect::<Vec<_>>();
        return match matched.len() {
            0 => Err(anyhow::anyhow!(
                "No matching instance path: {path_label}; `rbx f SERVICE NAME` searches by name, `rbx tr SERVICE.PATH` lists children, `rbx pl` refreshes the store from Studio"
            )),
            1 => Ok(HighLevelTargetResolution::Found(matched[0])),
            _ => Ok(HighLevelTargetResolution::Ambiguous(matched)),
        };
    }

    match candidates.len() {
        0 => bail!(
            "No matching instance path: {path_label}{}; `rbx f SERVICE NAME` searches by name, `rbx tr SERVICE.PATH` lists children, `rbx pl` refreshes the store from Studio",
            closest_instance_hint(ctx, &path_label)
        ),
        1 => Ok(HighLevelTargetResolution::Found(candidates[0])),
        _ => Ok(HighLevelTargetResolution::Ambiguous(candidates)),
    }
}

fn high_level_resolve_simple_target(
    ctx: &HighLevelBytecodeContext,
    raw_target: &str,
) -> Result<HighLevelTargetResolution> {
    let name_candidates = high_level_match_name_candidates(ctx, raw_target);
    match name_candidates.len() {
        1 => return Ok(HighLevelTargetResolution::Found(name_candidates[0])),
        count if count > 1 => return Ok(HighLevelTargetResolution::Ambiguous(name_candidates)),
        _ => {}
    }

    let segments = high_level_path_segments(raw_target, &ctx.service)?;
    let direct_candidates = high_level_match_path_candidates(ctx, &segments);
    match direct_candidates.len() {
        0 => bail!(
            "No matching instance: {raw_target}{}; `rbx f SERVICE NAME` searches by name, `rbx tr SERVICE.PATH` lists children, `rbx pl` refreshes the store from Studio",
            closest_instance_hint(ctx, raw_target)
        ),
        1 => Ok(HighLevelTargetResolution::Found(direct_candidates[0])),
        _ => Ok(HighLevelTargetResolution::Ambiguous(direct_candidates)),
    }
}

fn closest_instance_hint(ctx: &HighLevelBytecodeContext, raw_target: &str) -> String {
    closest_instance_hint_for_instances(&ctx.document.instances, raw_target)
}

fn closest_instance_hint_for_instances(
    instances: &[SettingsBytecodeInstance],
    raw_target: &str,
) -> String {
    let needle = raw_target
        .rsplit('.')
        .next()
        .unwrap_or(raw_target)
        .trim()
        .to_ascii_lowercase();
    if needle.is_empty() {
        return String::new();
    }
    let mut scored: Vec<(usize, String)> = Vec::new();
    let mut seen = HashSet::new();
    for instance in instances {
        if instance.parent_index.is_none() || !seen.insert(instance.name.clone()) {
            continue;
        }
        let cand = instance.name.to_ascii_lowercase();
        let score = if cand.starts_with(&needle) || needle.starts_with(&cand) {
            0
        } else if cand.contains(&needle) || needle.contains(&cand) {
            1
        } else {
            let dist = small_edit_distance(&needle, &cand);
            if dist <= 2 {
                1 + dist
            } else {
                continue;
            }
        };
        scored.push((score, instance.name.clone()));
    }
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    scored.truncate(5);
    if scored.is_empty() {
        return String::new();
    }
    let names: Vec<&str> = scored.iter().map(|(_, name)| name.as_str()).collect();
    format!(" (closest: {})", names.join(", "))
}

fn small_edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.len().abs_diff(b.len()) > 2 {
        return 3;
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

#[derive(Clone, Copy)]
struct HighLevelTarget<'a> {
    index: Option<usize>,
    settings_id: Option<&'a str>,
    name: Option<&'a str>,
    class_name: Option<&'a str>,
    path: Option<&'a str>,
    ordinals: Option<&'a str>,
    positional: Option<&'a str>,
}

fn high_level_target<'a>(
    args: &'a HighLevelTargetArgs,
    positional: Option<&'a str>,
) -> HighLevelTarget<'a> {
    HighLevelTarget {
        index: args.index,
        settings_id: args.settings_id.as_deref(),
        name: args.name.as_deref(),
        class_name: args.class_name.as_deref(),
        path: args.path.as_deref(),
        ordinals: args.ords.as_deref(),
        positional,
    }
}

impl HighLevelTarget<'_> {
    fn has_selector(&self) -> bool {
        self.index.is_some()
            || self.settings_id.is_some_and(|value| !value.is_empty())
            || self.name.is_some_and(|value| !value.is_empty())
            || self.class_name.is_some_and(|value| !value.is_empty())
    }
}

fn high_level_target_resolution(
    ctx: &HighLevelBytecodeContext,
    target: HighLevelTarget<'_>,
) -> Result<HighLevelTargetResolution> {
    let has_selector = target.has_selector();
    let path = target.path.filter(|value| !value.trim().is_empty());
    let positional_target = target.positional.filter(|value| !value.trim().is_empty());

    if path.is_some() && positional_target.is_some() {
        bail!("Provide either --path or a positional target, not both");
    }

    if let Some(raw_target) = path.or(positional_target) {
        if has_selector {
            bail!("Path target cannot be combined with another selector");
        }
        let ordinals = high_level_path_ordinals(target.ordinals)?;
        if path.is_some()
            || !ordinals.is_empty()
            || raw_target.starts_with('[')
            || raw_target.ends_with(']')
            || raw_target.chars().any(|ch| matches!(ch, '/' | '\\' | '.'))
        {
            let segments = high_level_path_segments(raw_target, &ctx.service)?;
            let (segments, inline) = if raw_target.starts_with('[') {
                (segments, Vec::new())
            } else {
                split_inline_ordinals(segments)
            };
            if !inline.is_empty() && !ordinals.is_empty() {
                bail!("Give duplicate ordinals inline (Name[2]) or with --ords, not both");
            }
            let ordinals = if inline.is_empty() { ordinals } else { inline };
            return high_level_resolve_path_candidates(ctx, &segments, &ordinals);
        }
        return high_level_resolve_simple_target(ctx, raw_target);
    }

    if target
        .ordinals
        .is_some_and(|value| !value.trim().is_empty())
    {
        bail!("--ords requires --path or a positional target");
    }

    if !has_selector {
        return editor_service_root_index(&ctx.document, &ctx.service)
            .map(HighLevelTargetResolution::Found)
            .ok_or_else(|| anyhow::anyhow!("No service root in settings bytecode"));
    }

    if let Some(index) = target.index {
        if index < ctx.document.instances.len() {
            return Ok(HighLevelTargetResolution::Found(index));
        }
        bail!("No matching instance index {index}");
    }

    if let Some(settings_id) = target.settings_id.filter(|value| !value.is_empty()) {
        return ctx
            .document
            .instances
            .iter()
            .position(|instance| instance.settings_id == settings_id)
            .map(HighLevelTargetResolution::Found)
            .ok_or_else(|| anyhow::anyhow!("No matching instance"));
    }

    if let Some(name) = target.name.filter(|value| !value.is_empty()) {
        return high_level_candidate_resolution(high_level_match_name_candidates(ctx, name));
    }

    if let Some(class_name) = target.class_name.filter(|value| !value.is_empty()) {
        return high_level_candidate_resolution(high_level_match_class_candidates(ctx, class_name));
    }

    bail!("Provide a target, --path, --index, --settings-id, --name, or --class-name");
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

fn high_level_response(ctx: HighLevelBytecodeContext, mode: OutputMode) -> Map<String, Value> {
    let mut response = Map::new();
    insert_top_field(
        &mut response,
        mode,
        "settingsFile",
        json!(ctx.settings_file),
    );
    insert_top_field(&mut response, mode, "service", Value::String(ctx.service));
    response
}

/// What `rbx f` was asked: the search with every condition, and what it
/// prints or counts of a match.
struct Find {
    search: Search,
    count_by: Option<Field>,
    /// The properties and attributes named by `--fields`.
    shown: Vec<Field>,
    /// The subtree searched, as a path.
    scope: Option<String>,
    /// The word after the service, and the search without it: beside other
    /// conditions a word that is a path is where to search.
    word: Option<(String, Search)>,
    all_services: bool,
}

pub(super) fn find_command(mut args: FindArgs) -> Result<()> {
    let known = |name: &str| {
        project_knows_service(&args.project.project_root, &args.project.src_root, name)
    };
    let place = |word: &str| {
        split_leading_service(word, known)
            .map(|(service, _)| (service, Some(word.to_string())))
            .or_else(|| known(word).then(|| (word.to_string(), None)))
    };
    let mut services = std::mem::take(&mut args.service);
    let mut scope = args.path.take().filter(|path| !path.trim().is_empty());
    let mut words = Vec::new();
    match args.query_or_service.take() {
        Some(first) if services.is_empty() => {
            if first == "*" {
                services.push(first);
            } else if let Some((service, below)) = place(&first) {
                services.push(service);
                scope = scope.or(below);
            } else if first.contains(',') && first.split(',').all(|name| known(name.trim())) {
                services.extend(first.split(',').map(str::to_string));
            } else {
                words.push(first);
            }
        }
        first => words.extend(first),
    }
    words.extend(args.query.take());
    if services.is_empty()
        && let Some((service, below)) = scope.as_deref().and_then(place)
    {
        services.push(service);
        scope = below;
    }
    let mut text = Some(words.join(" ")).filter(|text| !text.trim().is_empty());
    if args.matching.is_some() && scope.is_none() {
        scope = text.take();
    }
    args.all_services |= services == ["*"] || services.is_empty();
    if args.all_services {
        services = saved_services(&args.project)?;
    }
    let all_services = args.all_services || services.len() > 1;

    let given = |value: &Option<String>| value.clone().filter(|value| !value.is_empty());
    let conditions = || -> Result<Vec<Test>> {
        let mut tests = Vec::new();
        if let Some(query) = &args.matching {
            tests.push(where_test(query)?);
        }
        tests.extend(
            given(&args.name)
                .map(|name| Test::named(&name))
                .transpose()?,
        );
        tests.extend(given(&args.class_name).map(|class| Test::kind(&class)));
        tests.extend(given(&args.tag).map(|tag| Test::tagged(&tag)));
        for property in &args.properties {
            tests.push(Test::compared(property, FieldScope::Property)?);
        }
        for attribute in &args.attributes {
            tests.push(Test::compared(attribute, FieldScope::Attribute)?);
        }
        tests.extend(
            (args.contains.as_deref())
                .map(Test::containing)
                .transpose()?,
        );
        Ok(tests)
    };
    let count_by = (args.count_by.as_deref())
        .map(|field| Field::new(field, FieldScope::Any))
        .transpose()?;
    let mut tests = conditions()?;
    let filtered = !tests.is_empty() || count_by.is_some();
    if text.is_none() && !filtered && scope.is_none() && args.parent_settings_id.is_none() {
        let service = services.first().map_or("SERVICE", String::as_str);
        bail!(
            "Say what to find: rbx f {service} NAME or rbx f {service} -c CLASS; rbx tr {service} shows its tree"
        );
    }
    tests.extend(text.as_deref().map(Test::query).transpose()?.flatten());
    let word = match text {
        Some(text) if filtered && scope.is_none() && !all_services => {
            Some((text, Search::new(conditions()?)))
        }
        _ => None,
    };
    let mut find = Find {
        search: Search::new(tests),
        count_by,
        shown: shown_fields(&args.fields)?,
        scope,
        word,
        all_services,
    };
    let mut counts = BTreeMap::new();
    let mut rows = Vec::new();
    for service in &services {
        if all_services && !args.all && args.limit > 0 && rows.len() >= args.limit {
            break;
        }
        find_service(&args, &mut find, service.trim(), &mut counts, &mut rows)?;
    }
    if all_services && (args.all || args.limit == 0 || rows.len() < args.limit) {
        find.search.check(!rows.is_empty() || !counts.is_empty())?;
    }
    if let Some(field) = &find.count_by {
        if let Some(missing) = field.missing().filter(|_| counts.is_empty()) {
            bail!("{missing}");
        }
        print_json_output(&json!(counts), args.pretty)?;
    } else if all_services {
        print_json_output(&Value::Array(rows), args.pretty)?;
    }
    note_missing_fields(&find.shown);
    Ok(())
}

/// The services the project has a store of.
fn saved_services(project: &ProjectSourceArgs) -> Result<Vec<String>> {
    let (root, src) = configured_project_layout(&project.project_root, &project.src_root)?;
    let services = crate::project::storage::service_directories(&absolutize_under(&root, &src))?
        .iter()
        .filter(|dir| service_settings_path(dir).is_file())
        .map(|dir| {
            let name = dir.file_name().and_then(|name| name.to_str());
            name.map(str::to_owned).context("Invalid service name")
        })
        .collect::<Result<Vec<_>>>()?;
    if services.is_empty() && config::try_load_project(None, Some(&root))?.is_none() {
        return Err(no_project_error(&root));
    }
    Ok(services)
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

/// Reads of the shown instances at `indices` which of `fields` they have.
fn read_shown_fields(ctx: &HighLevelBytecodeContext, fields: &[Field], indices: &[usize]) {
    for field in fields {
        let mut shown = indices.iter();
        shown.any(|index| field.value(&ctx.instance(*index)).is_some());
    }
}

fn note_missing_fields(fields: &[Field]) {
    for missing in fields.iter().filter_map(Field::missing) {
        eprintln!("{missing}");
    }
}

/// The instances at `indices` that `search` matches, in rising order, each
/// given to `found` while it holds the values the search and `counted` read;
/// `found` ends the search with false.
fn search_rows(
    document: &mut SettingsBytecode,
    rows: Option<&RowReader>,
    paths: search::PathParts<'_>,
    indices: &[usize],
    (search, counted): (&Search, Option<&Field>),
    mut found: impl FnMut(&StoreInstance<'_>) -> bool,
) -> Result<()> {
    let names = search.reads(document, counted);
    let reads = names
        .as_ref()
        .map(|names| |name: &str| names.contains(&name.to_ascii_lowercase()));
    visit_rows(document, rows, indices, reads, |document, index| {
        let instance = StoreInstance {
            document,
            index,
            paths,
            folded_names: None,
        };
        !search.matches(&instance) || found(&instance)
    })
}

fn find_service(
    args: &FindArgs,
    find: &mut Find,
    service: &str,
    counts: &mut BTreeMap<String, usize>,
    rows: &mut Vec<Value>,
) -> Result<()> {
    let mut ctx = high_level_context(&args.project.project_root, &args.project.src_root, service)?;
    let mode = OutputMode::parse(&args.output)?;
    let requested = args.fields.join(",");
    // A record of values alone does not say whose they are.
    let fields = match text_form_prints_fields(&requested, TextForm::Paths) {
        true => parse_requested_fields(Some(&format!("lookup,{requested}"))),
        false => parse_requested_fields(Some(&requested)),
    };
    if let Some((word, without_it)) = find.word.take() {
        let (segments, _) = split_inline_ordinals(high_level_path_segments(&word, service)?);
        if !high_level_match_path_candidates(&ctx, &segments).is_empty() {
            eprintln!("searched in {}", segments.join("."));
            find.scope = Some(word);
            find.search = without_it;
        }
    }

    let scope_parent = args
        .parent_settings_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if find.scope.is_some() && scope_parent.is_some() {
        bail!("Scope the search with --path or -I, not both");
    }
    let root = match (find.scope.as_deref(), scope_parent) {
        (Some(path), _) => {
            let target = HighLevelTarget {
                index: None,
                settings_id: None,
                name: None,
                class_name: None,
                path: Some(path),
                ordinals: args.ords.as_deref(),
                positional: None,
            };
            let resolved = match high_level_target_resolution(&ctx, target) {
                Err(_) if find.all_services => return Ok(()),
                resolved => resolved?,
            };
            match resolved {
                HighLevelTargetResolution::Found(root) => Some(root),
                HighLevelTargetResolution::Ambiguous(indices) => {
                    return high_level_print_ambiguity(&mut ctx, mode, &indices, args.pretty);
                }
            }
        }
        (None, Some(raw)) => Some(query::resolve_document_id_or_target(&ctx.document, raw)?),
        (None, None) => None,
    };
    let scope = root.map(|root| {
        high_level_visible_tree(
            &ctx.children_by_parent,
            root,
            usize::MAX,
            usize::MAX,
            |_| true,
        )
    });
    let scoped = (0..ctx.document.instances.len())
        .filter(|index| scope.as_ref().is_none_or(|scope| scope.contains(index)))
        .collect::<Vec<_>>();
    let limit = if args.all { 0 } else { args.limit };
    let mut match_indices = Vec::new();
    let mut counted = false;
    search_rows(
        &mut ctx.document,
        ctx.rows.as_ref(),
        (&ctx.path_segments_by_index, &ctx.path_ordinals_by_index),
        &scoped,
        (&find.search, find.count_by.as_ref()),
        |instance| {
            if let Some(field) = &find.count_by {
                counted = true;
                if let Some(value) = field.value(instance) {
                    let text = match &*value {
                        Value::String(text) => text.clone(),
                        value => value_text::value_text(value, value_text::Place::Line),
                    };
                    *counts.entry(text).or_default() += 1;
                }
                return true;
            }
            match_indices.push(instance.index);
            limit == 0 || rows.len() + match_indices.len() < limit
        },
    )?;
    if !find.all_services && (limit == 0 || match_indices.len() < limit) {
        find.search.check(counted || !match_indices.is_empty())?;
    }

    if find.count_by.is_some() || (find.all_services && match_indices.is_empty()) {
        return Ok(());
    }
    // The text lines show a match's path and class alone.
    if requested != FIND_DEFAULT_FIELDS {
        ctx.fill(&match_indices)?;
        read_shown_fields(&ctx, &find.shown, &match_indices);
    }
    let projection = ctx.projection(mode, fields.as_ref());
    if !find.all_services
        && let Some(row_fields) = tree_text::row_fields(
            &projection,
            &requested,
            FIND_DEFAULT_FIELDS,
            TextForm::Paths,
            &match_indices,
        )
        && let Some(text) = tree_text::match_lines(
            &ctx.document,
            &ctx.path_segments_by_index,
            &ctx.path_ordinals_by_index,
            &match_indices,
            limit,
            &row_fields,
        )
    {
        println!("{text}");
        return Ok(());
    }
    ctx.fill(&match_indices)?;
    let projection = ctx.projection(mode, fields.as_ref());
    let matches = match_indices
        .into_iter()
        .map(|index| projection.node(index, false))
        .collect::<Vec<_>>();

    if find.all_services {
        rows.extend(matches);
        return Ok(());
    }
    if mode.uses_short_keys() {
        return print_json_output(&Value::Array(matches), args.pretty);
    }

    let mut response = high_level_response(ctx, mode);
    insert_top_field(&mut response, mode, "matches", Value::Array(matches));
    print_json_output(&Value::Object(response), args.pretty)
}

pub(super) fn tree_command(args: TreeArgs) -> Result<()> {
    let HighLevelSelection {
        service,
        value: positional,
    } = high_level_service_and_value(
        &args.project,
        args.target.service.as_deref(),
        args.target.service_or_target.as_deref(),
        args.target.target.as_deref(),
        "tree",
    )?;
    let mut ctx = high_level_context(&args.project.project_root, &args.project.src_root, &service)?;
    let mode = OutputMode::parse(&args.output)?;
    let requested = args.fields.join(",");
    let fields = parse_requested_fields(Some(&requested));
    let root_index = match high_level_target_resolution(
        &ctx,
        high_level_target(&args.target, positional.as_deref()),
    )? {
        HighLevelTargetResolution::Found(index) => index,
        HighLevelTargetResolution::Ambiguous(indices) => {
            return high_level_print_ambiguity(&mut ctx, mode, &indices, args.pretty);
        }
    };
    let of_ui = fields.as_ref().is_some_and(|fields| fields.contains("ui"));
    let visible_indices = high_level_visible_tree(
        &ctx.children_by_parent,
        root_index,
        args.depth,
        args.limit.unwrap_or(usize::MAX),
        |index| !of_ui || ctx.document.instances[index].class_name != "ViewportFrame",
    );
    let node_indices = (0..ctx.document.instances.len())
        .filter(|index| visible_indices.contains(index))
        .collect::<Vec<_>>();
    // The text tree shows names, classes and children alone.
    if requested != TREE_DEFAULT_FIELDS {
        ctx.fill(&node_indices)?;
        let shown = shown_fields(&args.fields)?;
        read_shown_fields(&ctx, &shown, &node_indices);
        note_missing_fields(&shown);
    }
    let projection = ctx.projection(mode, fields.as_ref());
    if let Some(row_fields) = tree_text::row_fields(
        &projection,
        &requested,
        TREE_DEFAULT_FIELDS,
        TextForm::Tree,
        &node_indices,
    ) {
        println!(
            "{}",
            tree_text::text_tree(
                &ctx.document,
                &ctx.children_by_parent,
                root_index,
                &visible_indices,
                &row_fields,
            )
        );
        if args.limit == Some(node_indices.len()) {
            println!("{}", tree_text::limit_note(node_indices.len()));
        }
        return Ok(());
    }
    ctx.fill(&node_indices)?;
    let projection = ctx.projection(mode, fields.as_ref());
    let nodes = node_indices
        .into_iter()
        .map(|index| projection.search_node(index, &visible_indices))
        .collect::<Vec<_>>();
    if mode.uses_short_keys() {
        return print_json_output(&Value::Array(nodes), args.pretty);
    }

    let root_ids = ctx
        .document
        .instances
        .get(root_index)
        .map(|instance| vec![Value::String(instance.settings_id.clone())])
        .unwrap_or_default();

    let mut response = high_level_response(ctx, mode);
    insert_top_field(&mut response, mode, "rootIds", Value::Array(root_ids));
    insert_top_field(&mut response, mode, "nodes", Value::Array(nodes));
    print_json_output(&Value::Object(response), args.pretty)
}

pub(crate) fn stored_ui_command(args: UiArgs) -> Result<()> {
    let in_starter_gui = args.target.first().is_some_and(|target| {
        let service = target.split(['.', '/', '\\']).next().unwrap_or_default();
        !project_knows_service(&args.project.project_root, &args.project.src_root, service)
    });
    let mut words = args.target.into_iter();
    tree_command(TreeArgs {
        target: HighLevelTargetArgs {
            service: in_starter_gui.then(|| "StarterGui".to_string()),
            service_or_target: words.next(),
            target: words.next(),
            ..HighLevelTargetArgs::default()
        },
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
    if let Some(depth) = args.depth {
        if !args.more_targets.is_empty() {
            bail!(
                "rbx in shows the instances it is given and takes no --depth; rbx tr SERVICE TARGET --depth N shows the levels below one"
            );
        }
        // The levels below an instance are what `tr` shows, so that is run.
        eprintln!("rbx in takes no --depth; this is rbx tr with --depth {depth} instead");
        return tree_command(TreeArgs {
            target: args.target,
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
    let HighLevelSelection {
        service,
        value: positional,
    } = high_level_service_and_value(
        &args.project,
        args.target.service.as_deref(),
        args.target.service_or_target.as_deref(),
        args.target.target.as_deref(),
        "inspect",
    )?;
    let mut ctx = high_level_context(&args.project.project_root, &args.project.src_root, &service)?;
    let mode = OutputMode::parse(&args.output)?;
    let requested = args.fields.join(",");
    let fields = parse_requested_fields(Some(&requested));
    // The first target may carry flag selectors; the extra positionals are
    // names or dotted paths in the same store, resolved on the same decode.
    let mut inspected = Vec::new();
    let mut targets = vec![high_level_target(&args.target, positional.as_deref())];
    targets.extend(args.more_targets.iter().map(|target| HighLevelTarget {
        index: None,
        settings_id: None,
        name: None,
        class_name: None,
        path: None,
        ordinals: None,
        positional: Some(target.as_str()),
    }));
    // Siblings that share a name are shown by their first, with a line
    // saying how to pick another: asking for one of them is no failure.
    let mut same_named = Vec::new();
    for target in targets {
        match high_level_target_resolution(&ctx, target)? {
            HighLevelTargetResolution::Found(index) => inspected.push(index),
            HighLevelTargetResolution::Ambiguous(indices) => {
                if !mode.uses_short_keys()
                    || high_level_shared_ambiguity(&ctx, &indices).is_none()
                    || indices.len() > HIGH_LEVEL_AMBIGUITY_LIMIT
                {
                    return high_level_print_ambiguity(&mut ctx, mode, &indices, args.pretty);
                }
                inspected.push(indices[0]);
                same_named.push(indices);
            }
        }
    }
    ctx.fill(&inspected)?;
    let shown = shown_fields(&args.fields)?;
    read_shown_fields(&ctx, &shown, &inspected);
    note_missing_fields(&shown);
    let projection = ctx.projection(mode, fields.as_ref());
    if let Some(text) = tree_text::inspect_text(&projection, &requested, &inspected) {
        println!("{text}");
        for indices in &same_named {
            let name = &ctx.document.instances[indices[0]].name;
            let others = match indices.len() {
                2 => format!("{name}[2] is the other"),
                count => format!("{name}[2] to {name}[{count}] are the others"),
            };
            println!(
                "{name}: the first of {} with this name is shown; {others}",
                indices.len()
            );
        }
        return Ok(());
    }
    if let Some(indices) = same_named.first() {
        return high_level_print_ambiguity(&mut ctx, mode, indices, args.pretty);
    }
    let projection = ctx.projection(mode, fields.as_ref());
    let mut nodes = inspected
        .into_iter()
        .map(|index| projection.node(index, true))
        .collect::<Vec<_>>();
    if args.more_targets.is_empty() {
        return print_json_output(&nodes.remove(0), args.pretty);
    }
    print_json_output(&Value::Array(nodes), args.pretty)
}

/// `bg Lighting Ambient` names a property of the service where no instance of
/// it goes by that word.
pub(super) fn bytecode_get_property(mut args: BytecodeGetPropertyArgs) -> Result<()> {
    let service = args.input.service_or_file.as_deref().unwrap_or_default();
    let word = args.selector.target.as_deref().unwrap_or_default();
    let Some((property, _)) = reflected_property_default(service, word) else {
        return read_properties(args);
    };
    match read_properties(args.clone()) {
        Err(error) if !error.is::<ReportedFailure>() => {
            args.selector.target = None;
            args.property.insert(0, property);
            read_properties(args)
        }
        read => read,
    }
}

fn read_properties(mut args: BytecodeGetPropertyArgs) -> Result<()> {
    if let Some(inspect) = stored_properties_request(&args) {
        return inspect_command(inspect);
    }
    if let Some(property) = adopt_positional_target(&mut args.input, None, &mut args.selector) {
        // The store file took the first positional; the word that was parsed
        // as the target is really the first property name.
        args.property_after_target.insert(0, property);
    }
    let properties = get_property_names(&mut args)?;
    let projected_service = project_service_input(
        args.input.settings_file.as_deref(),
        args.input.service_or_file.as_deref(),
        None,
    );
    let (settings_file, service_hint) = resolve_bytecode_cli_settings_file(
        args.input.settings_file.as_deref(),
        args.input.service_or_file.as_deref(),
        None,
    )?;
    let direct = read_bytecode_document_if_present(&settings_file, &service_hint)?;
    let use_project = projected_service.is_some()
        && direct.as_ref().is_none_or(|(document, service, _)| {
            resolve_bytecode_selector_or_service_root(
                document,
                service,
                &args.selector,
                "No matching instance",
            )
            .is_err()
        });
    let (mut document, service, mut rows, source_paths, canonical_settings_ids) = if use_project {
        let service = projected_service.context("Project service is missing")?;
        let context = high_level_context(Path::new("."), Path::new("src"), service)?;
        (
            context.document,
            context.service,
            context.rows,
            Some(context.source_paths_by_index),
            Some(context.canonical_settings_ids_by_index),
        )
    } else {
        let (document, service, rows) =
            direct.ok_or_else(|| missing_service_store_error(&settings_file))?;
        (document, service, rows, None, None)
    };
    let scope = parse_property_scope(&args.scope)?;
    let index = resolve_bytecode_selector_or_service_root(
        &document,
        &service,
        &args.selector,
        "No matching instance",
    )?
    .index;
    fill_rows(&mut document, rows.as_mut(), &[index])?;
    let (path_segments, path_ordinals) = build_editor_instance_path_parts(&document, &service);
    let mut values = Map::new();
    let mut missing = Vec::new();
    for property in &properties {
        let value = stored_property_value(
            &document,
            &service,
            &settings_file,
            index,
            property,
            scope,
            source_paths.as_deref(),
            canonical_settings_ids.as_deref().unwrap_or(&[]),
            (&path_segments, &path_ordinals),
        );
        match value {
            Ok(value) => {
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

type EditorPathParts<'a> = (&'a [Option<Vec<String>>], &'a [Option<Vec<usize>>]);

#[allow(clippy::too_many_arguments)]
fn stored_property_value(
    document: &SettingsBytecode,
    service: &str,
    settings_file: &Path,
    index: usize,
    property: &str,
    scope: PropertyScope,
    source_paths: Option<&[Option<PathBuf>]>,
    canonical_settings_ids: &[Option<String>],
    (path_segments, path_ordinals): EditorPathParts<'_>,
) -> Result<Value> {
    if property.eq_ignore_ascii_case("source")
        && is_lua_source_class(&document.instances[index].class_name)
    {
        let direct_source_paths;
        let source_paths = if let Some(source_paths) = source_paths {
            source_paths
        } else {
            let service_directory = crate::project::storage::source_directory(settings_file);
            let service_dir = service_directory.as_path();
            direct_source_paths =
                build_editor_source_paths_by_index(document, service, service_dir);
            &direct_source_paths
        };
        if let Some(Some(path)) = source_paths.get(index)
            && path.exists()
        {
            let source = fs::read_to_string(path)
                .with_context(|| format!("Failed to read source mirror {}", path.display()))?;
            return Ok(json!(source));
        }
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
        stabilize_reference_output(
            document,
            path_segments,
            path_ordinals,
            canonical_settings_ids,
            &mut record,
        );
        return record.remove("value").context("Property output is missing");
    }
    bail!(
        "{}",
        property_not_found_message(
            &document.instances[index],
            service,
            property,
            scope,
            path_segments[index].as_deref().unwrap_or_default(),
            path_ordinals[index].as_deref()
        )
    )
}

const PROPERTY_CANDIDATE_LIMIT: usize = 5;

fn property_not_found_message(
    instance: &SettingsBytecodeInstance,
    service: &str,
    property: &str,
    scope: PropertyScope,
    segments: &[String],
    ordinals: Option<&[usize]>,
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
    let path = match explorer::compact_path_string(segments, ordinals) {
        Some(path) if segments.first().is_some_and(|s| s == service) => format!("'{path}'"),
        Some(path) => format!("{service} '{path}'"),
        None => format!(
            "{service} --path '{}' --ords '{}'",
            json!(segments),
            json!(ordinals.unwrap_or_default())
        ),
    };
    message.push_str(&format!(" (rbx in {path} -F {fields} lists all)"));
    message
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
    let mut seen = HashSet::new();
    let mut ranked = Vec::new();
    for name in names {
        let lower = name.to_ascii_lowercase();
        if !seen.insert(lower.clone()) {
            continue;
        }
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

pub(crate) fn edit_distance(left: &str, right: &str) -> usize {
    let left = left.chars().collect::<Vec<_>>();
    let right = right.chars().collect::<Vec<_>>();
    let mut previous = (0..=right.len()).collect::<Vec<_>>();
    let mut current = vec![0; right.len() + 1];
    for (row, left_char) in left.iter().enumerate() {
        current[0] = row + 1;
        for (column, right_char) in right.iter().enumerate() {
            let substitution = previous[column] + usize::from(left_char != right_char);
            current[column + 1] = substitution
                .min(previous[column + 1] + 1)
                .min(current[column] + 1);
        }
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

/// A `bg SERVICE [TARGET]` call that names no property, as the
/// `in SERVICE TARGET -F props` call that lists the stored ones. A store file
/// (`-f`) still needs a property.
pub(crate) fn stored_properties_request(args: &BytecodeGetPropertyArgs) -> Option<InspectArgs> {
    let selector = &args.selector;
    let names_property = !args.property.is_empty() || !args.property_after_target.is_empty();
    let service = args.input.service_or_file.as_deref()?;
    if names_property
        || args.input.settings_file.is_some()
        || bytecode_input_looks_like_settings_file(service)
        || selects_by_option(selector) && selector.target.is_some()
    {
        return None;
    }
    Some(InspectArgs {
        target: HighLevelTargetArgs {
            service_or_target: Some(service.to_string()),
            target: selector.target.clone(),
            service: None,
            settings_id: selector.settings_id.clone(),
            index: selector.index,
            name: selector.name.clone(),
            class_name: selector.class_name.clone(),
            path: selector.path_segments_json.clone(),
            ords: (selector.path_ordinals_json != "[]")
                .then(|| selector.path_ordinals_json.clone()),
        },
        more_targets: Vec::new(),
        project: ProjectSourceArgs::current(),
        output: "compact".to_string(),
        fields: vec!["props".to_string()],
        depth: None,
        pretty: args.pretty,
    })
}

/// The property names a `bg` call asks for, from `-p` flags and the words
/// after the target, in the order given and without repeats.
pub(crate) fn get_property_names(args: &mut BytecodeGetPropertyArgs) -> Result<Vec<String>> {
    let mut properties = Vec::new();
    for property in args
        .property
        .drain(..)
        .chain(args.property_after_target.drain(..))
    {
        if !properties.contains(&property) {
            properties.push(property);
        }
    }
    // With a flag selector (-i, -x, -n, -c, --path) the first positional word
    // is a property name, not a target.
    let flagged = selects_by_option(&args.selector);
    let selector = &mut args.selector;
    if flagged
        && let Some(property) = selector.target.take()
        && !properties.contains(&property)
    {
        properties.insert(0, property);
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
    if override_packages {
        return Ok(LinkEnforcement::default());
    }
    let _span = crate::app::profile::span("package links read");
    match config::try_load_project(None, settings_file.parent())? {
        Some(loaded) => build_loaded_project_link_enforcement(&loaded, false),
        None => Ok(LinkEnforcement::default()),
    }
}

/// Refuses a store edit at or inside a read-only link target, as the
/// projected commands and pushes do. An edit that puts an instance under a
/// parent (an add, a copy, a move) passes that parent.
pub(crate) fn reject_read_only_link_edit(
    links: &LinkEnforcement,
    document: &SettingsBytecode,
    service: &str,
    index: usize,
) -> Result<()> {
    if !links.is_active() {
        return Ok(());
    }
    let path = &instance_paths(document, service, &[index])[0];
    check_link_path(links, service, path, false)
}

/// Refuses an edit of the instance at `path` when it is at or inside a
/// read-only link target; with `subtree`, for an edit that removes, renames
/// or moves it, also when it holds one: each of them changes what the link's
/// path leads to.
pub(crate) fn check_link_path(
    links: &LinkEnforcement,
    service: &str,
    path: &EditorInstancePath,
    subtree: bool,
) -> Result<()> {
    let (names, ordinals) = (&path.path_segments, &path.path_ordinals);
    match subtree {
        true => links.reject_read_only_package_subtree(service, names, ordinals),
        false => links.reject_read_only_package_path(service, names, ordinals),
    }
}

/// Where the instances at `rows` stand, in the order of `rows`.
pub(crate) fn instance_paths(
    document: &SettingsBytecode,
    service: &str,
    rows: &[usize],
) -> Vec<EditorInstancePath> {
    let paths = build_editor_instance_paths_for_indices(document, service, rows);
    let named = |row: &usize| EditorInstancePath {
        path_segments: vec![document.instances[*row].name.clone()],
        path_ordinals: vec![1],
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
    fn settle(&self, instance: &mut SettingsBytecodeInstance) {
        let spelled = |name: &String, other: &String| name.eq_ignore_ascii_case(other);
        instance.properties.retain(|name, _| {
            !(self.logical && *name != self.name && spelled(name, &self.name)
                || self.replaces.iter().any(|old| spelled(name, old))
                || self.also.iter().any(|(also, _)| spelled(name, also)))
        });
        let kept = self.also.iter().filter(|(_, value)| !value.is_null());
        instance.properties.extend(kept.cloned());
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
/// one.
fn stored_property_edit(
    document: &mut SettingsBytecode,
    index: usize,
    property: &str,
    value: &mut Value,
    scope: PropertyScope,
) -> Result<(String, bool)> {
    let form = stored_property_form(document, index, property, value, scope)?;
    form.settle(&mut document.instances[index]);
    Ok((form.name, form.requested_differs))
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
        PropertyScope::Auto => document.instances[index].attributes.contains_key(&name),
        PropertyScope::Metadata | PropertyScope::Property => false,
    };
    if sets_attribute && !value.is_null() {
        ensure_settable_attribute_name(&name)?;
        let current = document.instances[index].attributes.get(&name);
        let given = std::mem::take(value);
        *value = crate::rbx::encode::typed_store_attribute_value(&name, current, given)?;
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
    if let Some(query) = args.where_query.take() {
        return bytecode_set_property_where(args, &query);
    }
    let (mut result, studio) = set_property_outcome(args.clone())?;
    let single_store_only = result
        .get("changedPaths")
        .and_then(Value::as_array)
        .is_some_and(|paths| paths.len() == 1);
    let previous_path = if args.push && single_store_only {
        studio.single_rename_path().cloned()
    } else {
        None
    };
    if args.push && previous_path.is_none() && !studio.is_empty() {
        result["studioApplied"] = studio.apply_in_studio()?;
    }
    finish_set_property(args, result, previous_path)
}

/// The assignments of a `bs` call, each a property name and its value: one
/// `-p NAME` with a value flag, or `-p NAME=VALUE` for each property. The flag
/// says the values came inline.
fn parse_set_assignments(args: &BytecodeSetPropertyArgs) -> Result<(Vec<(String, Value)>, bool)> {
    let attribute = parse_property_scope(&args.scope)? == PropertyScope::Attribute;
    if !args.property.iter().any(|name| name.contains('=')) {
        let [name] = args.property.as_slice() else {
            bail!("Give one -p NAME with a value flag, or -p NAME=VALUE for each property");
        };
        let value = parse_cli_value(
            attribute,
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
    let assignments = args
        .property
        .iter()
        .map(|assignment| {
            let (name, value) = assignment
                .split_once('=')
                .with_context(|| format!("-p {assignment} needs NAME=VALUE"))?;
            let value = crate::rbx::encode::given_value(value, attribute)?;
            Ok((name.to_string(), value))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((assignments, true))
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
            assignment
                .split_once('=')
                .map_or(assignment.as_str(), |(name, _)| name)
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
    combined
}

/// Pushes the edited instance when asked, with its read-back, and prints.
fn finish_set_property(
    args: BytecodeSetPropertyArgs,
    mut result: Value,
    previous_path: Option<EditorInstancePath>,
) -> Result<()> {
    if args.push {
        if result.get("settingsId").is_none() {
            let (settings_file, service_hint) = resolve_bytecode_cli_settings_file(
                args.input.settings_file.as_deref(),
                args.input.service_or_file.as_deref(),
                None,
            )?;
            // The instance is found by where it stands; no value is read.
            let (document, _) = read_store(&settings_file)?;
            let service = bytecode_service_name(&document, &settings_file, &service_hint);
            let resolved = resolve_bytecode_selector_or_service_root(
                &document,
                &service,
                &args.selector,
                "No matching instance",
            )?;
            result["settingsId"] = json!(document.instances[resolved.index].settings_id);
        }
        let names = result
            .get("set")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .or_else(|| {
                result
                    .get("property")
                    .and_then(Value::as_str)
                    .map(|name| vec![name.to_string()])
            })
            .unwrap_or_default();
        let attribute_scope = args.scope.eq_ignore_ascii_case("attribute");
        let moved = result.get("moved").is_some();
        let (properties, attributes) = if attribute_scope {
            (Vec::new(), names)
        } else {
            (read_back_names(names, moved), Vec::new())
        };
        crate::bytecode::edit::push_stored_instance_reading(
            &mut result,
            &properties,
            &attributes,
            match moved {
                true => crate::bytecode::edit::PushedScope::Subtree,
                false => crate::bytecode::edit::PushedScope::Instance,
            },
            args.slow_import,
            previous_path,
        )?;
    }
    crate::automation::requires::note_broken(&mut result);
    print_json_output(&result, args.pretty)
}

/// The properties a read-back compares after an edit of `names`: the place
/// a Model got (`moved`) is its WorldPivot.
fn read_back_names(mut names: Vec<String>, moved: bool) -> Vec<String> {
    for name in names.iter_mut().filter(|_| moved) {
        if edit::names_place(name) {
            *name = "WorldPivot".to_string();
        }
    }
    names
}

const WHERE_READ_BACK_LIMIT: usize = 64;

/// The instances of one store a `--where` edit changed, as its push sends
/// them.
struct PushedMatches<'a> {
    settings_file: &'a Path,
    service: &'a str,
    ids: &'a [String],
    scope: crate::bytecode::edit::PushedScope,
    slow_import: bool,
}

impl PushedMatches<'_> {
    /// Pushes them together, after what `studio` renames and moves first, and
    /// reads their named values back.
    fn push(
        &self,
        result: &mut Value,
        studio: add_batch::StudioPrep,
        properties: &[String],
        attributes: &[String],
    ) -> Result<()> {
        if !studio.is_empty() {
            result["studioApplied"] = studio.apply_in_studio()?;
        }
        result["push"] = crate::bytecode::edit::push_stored_instances(
            crate::bytecode::edit::stored_instances_push(
                self.settings_file.to_path_buf(),
                self.ids.to_vec(),
                self.scope,
            ),
            self.slow_import,
        )?;
        if result["push"]["pushed"] == false {
            return Ok(());
        }
        let (mut stored, mut stored_rows) = SettingsBytecode::read_by_rows(self.settings_file)?;
        let edited = self.ids.iter().collect::<HashSet<_>>();
        let indices = (0..stored.instances.len())
            .filter(|index| edited.contains(&stored.instances[*index].settings_id))
            .collect::<Vec<_>>();
        let paths = instance_paths(&stored, self.service, &indices);
        if paths.len() > WHERE_READ_BACK_LIMIT {
            result["studioLimit"] = json!(WHERE_READ_BACK_LIMIT);
        }
        let read = &paths[..paths.len().min(WHERE_READ_BACK_LIMIT)];
        fill_rows(&mut stored, stored_rows.as_mut(), &indices[..read.len()])?;
        let Ok(studio) =
            crate::bytecode::edit::read_back_many_from_studio(read, properties, attributes)
        else {
            return Ok(());
        };
        let rows = studio.as_array().cloned().unwrap_or_default();
        let mut verified = Some(rows.len() == read.len());
        for ((row, path), index) in rows.iter().zip(read).zip(indices) {
            match crate::bytecode::edit::read_back_verifies(
                row,
                &path.path_segments,
                &stored.instances[index],
                properties,
                attributes,
            ) {
                Some(true) => {}
                Some(false) => verified = Some(false),
                None => {
                    if verified == Some(true) {
                        verified = None;
                    }
                }
            }
        }
        if let Some(verified) = verified {
            result["verified"] = json!(verified);
            if let Some(push) = result.get_mut("push").and_then(Value::as_object_mut) {
                push.remove("verified");
            }
        }
        result["studio"] = studio;
        Ok(())
    }
}

/// `bs --where`: the assignments apply to every instance under the selected
/// target (the whole service without one) that matches the query; `--push`
/// sends the matches together and `studio` reads them back.
fn bytecode_set_property_where(mut args: BytecodeSetPropertyArgs, query: &str) -> Result<()> {
    adopt_single_positional_target(&mut args.input, None, &mut args.selector)?;
    let (settings_file, service_hint) = resolve_bytecode_cli_settings_file(
        args.input.settings_file.as_deref(),
        args.input.service_or_file.as_deref(),
        None,
    )?;
    let (mut document, rows) = read_existing_service_store(&settings_file)?;
    let service = bytecode_service_name(&document, &settings_file, &service_hint);
    let scope = resolve_bytecode_selector_or_service_root(
        &document,
        &service,
        &args.selector,
        "No matching instance",
    )?;
    let matched = where_matches(&mut document, rows, &service, scope.index, query)?;
    let (instances, truncated) = listed_paths(&instance_paths(&document, &service, &matched));
    let ids = matched
        .iter()
        .map(|&index| document.instances[index].settings_id.clone())
        .collect::<Vec<_>>();
    let push = args.push;
    let (assignments, inline_values) = parse_set_assignments(&args)?;
    let edits = (ids.iter())
        .map(|id| (Edited::Id(id), assignments.as_slice()))
        .collect::<Vec<_>>();
    let (outcomes, studio) = set_store_properties(&args, &edits)?;
    // One write covers every match, so the first match's outcome names the
    // properties set and every changed path.
    let outcome = assignments_result(outcomes[0].clone(), &args.property, inline_values);
    let set_names = outcome
        .get("set")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .or_else(|| {
            outcome
                .get("property")
                .and_then(Value::as_str)
                .map(|name| vec![name.to_string()])
        })
        .unwrap_or_default();
    let changed_paths = outcome.get("changedPaths").cloned().unwrap_or_default();
    let mut result = json!({
        "ok": true,
        "where": query,
        "scope": listed_paths(&instance_paths(&document, &service, &[scope.index])).0[0],
        "matched": ids.len(),
        "instances": instances,
        "set": set_names,
        "changedPaths": changed_paths,
        "settingsFile": settings_file,
    });
    if truncated {
        result["truncated"] = json!(true);
    }
    let moved = (outcomes.iter())
        .filter_map(|set| {
            set.iter()
                .find_map(|outcome| outcome.get("moved")?.as_u64())
        })
        .reduce(|sum, count| sum + count);
    if let Some(moved) = moved {
        result["moved"] = json!(moved);
    }
    if push {
        let (properties, attributes) = if args.scope.eq_ignore_ascii_case("attribute") {
            (Vec::new(), set_names)
        } else {
            (read_back_names(set_names, moved.is_some()), Vec::new())
        };
        let matches = PushedMatches {
            settings_file: &settings_file,
            service: &service,
            ids: &ids,
            scope: match moved {
                Some(_) => crate::bytecode::edit::PushedScope::Subtree,
                None => crate::bytecode::edit::PushedScope::Instance,
            },
            slow_import: args.slow_import,
        };
        matches.push(&mut result, studio, &properties, &attributes)?;
    }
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
    let (mut document, rows) = read_existing_service_store(&settings_file)?;
    let service = bytecode_service_name(&document, &settings_file, "");
    let selector = BytecodeInstanceSelectorArgs::by_settings_id(scope_settings_id);
    let scope = resolve_bytecode_selector_or_service_root(
        &document,
        &service,
        &selector,
        "No matching instance",
    )?;
    let matched = where_matches(&mut document, rows, &service, scope.index, query)?;
    let (scope, _) = listed_paths(&instance_paths(&document, &service, &[scope.index]));
    let renamed = |index: &usize| {
        let name = &document.instances[*index].name;
        let to = name.replace(from, to);
        (to != *name).then_some((*index, to))
    };
    let (rows, names): (Vec<_>, Vec<_>) = matched.iter().filter_map(renamed).unzip();
    if rows.is_empty() {
        bail!(
            "No instance under {} matching '{query}' has '{from}' in its name",
            scope[0].as_str().unwrap_or(&service)
        );
    }
    let paths = instance_paths(&document, &service, &rows);
    let links = store_link_enforcement(&settings_file, override_packages)?;
    let mut refusals = Refusals::default();
    for (row, path) in rows.iter().zip(&paths) {
        if let Err(error) = check_link_path(&links, &service, path, true) {
            refusals.add(*row, "", &error);
        }
    }
    refusals.check()?;
    let ids = (rows.iter())
        .map(|&row| document.instances[row].settings_id.clone())
        .collect::<Vec<_>>();
    let named = (names.iter())
        .map(|name| [("Name".to_string(), json!(name))])
        .collect::<Vec<_>>();
    let edits = (ids.iter().zip(&named))
        .map(|(id, name)| (Edited::Id(id), name.as_slice()))
        .collect::<Vec<_>>();
    let (outcomes, studio) = set_store_properties(
        &BytecodeSetPropertyArgs {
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
            // Every rename was checked against the read-only links above.
            override_packages: true,
            push: false,
            pretty: false,
        },
        &edits,
    )?;
    // One write covers every rename, so each outcome lists every changed path.
    let changed_paths = outcomes
        .first()
        .and_then(|outcome| outcome.first())
        .and_then(|outcome| outcome.get("changedPaths"))
        .cloned()
        .unwrap_or_default();
    let lines = listed(&names.iter().zip(&paths).collect::<Vec<_>>());
    let truncated = lines.len() > LISTED;
    let renamed = (lines.into_iter().take(LISTED))
        .map(|line| json!({ "from": line.path, "to": names[line.items[0]] }))
        .collect::<Vec<_>>();
    let mut result = json!({
        "ok": true,
        "where": query,
        "scope": scope[0],
        "matched": matched.len(),
        "renamed": renamed,
        "set": ["Name"],
        "changedPaths": changed_paths,
        "settingsFile": settings_file,
    });
    if truncated {
        result["truncated"] = json!(true);
    }
    if push {
        let matches = PushedMatches {
            settings_file: &settings_file,
            service: &service,
            ids: &ids,
            scope: crate::bytecode::edit::PushedScope::Subtree,
            slow_import: false,
        };
        matches.push(&mut result, studio, &["Name".to_string()], &[])?;
    }
    crate::automation::requires::note_broken(&mut result);
    print_json_output(&result, false)
}

/// Properties Studio derives rather than saves become the saved property:
/// a part of a CFrame (`cframe_of_part`) folds into it, and Lighting's
/// ClockTime becomes TimeOfDay.
fn fold_derived_property(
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
    let saved = if let Some(cframe) = edit::cframe_of_part(&instance.class_name, property) {
        *value = edit::cframe_with_part(instance.properties.get(cframe), property, value)?;
        cframe
    } else if instance.class_name == "Lighting" && property.eq_ignore_ascii_case("clocktime") {
        *value = edit::time_of_day_from_hours(value)?;
        "TimeOfDay"
    } else {
        return Ok(());
    };
    instance
        .properties
        .retain(|name, _| !name.eq_ignore_ascii_case(property));
    *property = saved.to_string();
    Ok(())
}

fn names_property(instance: &SettingsBytecodeInstance, name: &str, scope: PropertyScope) -> bool {
    match scope {
        PropertyScope::Property => true,
        PropertyScope::Auto => {
            (instance.attributes.keys()).all(|held| !held.eq_ignore_ascii_case(name))
        }
        PropertyScope::Metadata | PropertyScope::Attribute => false,
    }
}

fn where_test(query: &str) -> Result<Test> {
    Test::query(query)?.with_context(|| format!("--where needs a query: {}", search::FORMS))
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
    let search = Search::new(vec![where_test(query)?]);
    let (segments, ordinals) = build_editor_instance_path_parts(document, service);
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
        (&segments, &ordinals),
        &scoped,
        (&search, None),
        |instance| {
            matched.push(instance.index);
            true
        },
    )?;
    search.check(!matched.is_empty())?;
    if matched.is_empty() {
        let scope = segments[scope_index].as_ref().map(|names| names.join("."));
        bail!(
            "No instance under {} matches '{query}'",
            scope.as_deref().unwrap_or(service)
        );
    }
    Ok(matched)
}

/// A `bs` edit as its result: one `-p NAME` with a value flag, or several
/// `-p NAME=VALUE`, applied to the selected instance.
pub(crate) fn bytecode_set_property_result(args: BytecodeSetPropertyArgs) -> Result<Value> {
    set_property_outcome(args).map(|(result, _)| result)
}

/// `bytecode_set_property_result` with what a push has to rename and move
/// in the open place first.
pub(crate) fn set_property_outcome(
    mut args: BytecodeSetPropertyArgs,
) -> Result<(Value, add_batch::StudioPrep)> {
    adopt_single_positional_target(&mut args.input, None, &mut args.selector)?;
    let (assignments, inline_values) = parse_set_assignments(&args)?;
    let (mut outcomes, studio) = set_store_properties(
        &args,
        &[(Edited::Selected(&args.selector), assignments.as_slice())],
    )?;
    let result = assignments_result(outcomes.swap_remove(0), &args.property, inline_values);
    Ok((result, studio))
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
    if let Some(src_root) = crate::project::storage::source_directory(settings_file).parent() {
        for service_dir in crate::project::storage::service_directories(src_root)? {
            let path = service_settings_path(&service_dir);
            if path.is_file() {
                files.push(path);
            }
        }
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

/// Applies to each edited instance of one store its assignments and returns
/// one result per instance and assignment. The instances are resolved before
/// anything changes and the files are written once, after every assignment
/// was accepted; a refusal names all that is wrong and leaves them untouched.
///
/// The second value is what the edit renamed and moved, taken from the store
/// as it was under the edit's lock. A push pairs the store with Studio by
/// path, so it applies that to the open place first; otherwise it would
/// create a copy at the new path and leave the original.
fn set_store_properties(
    args: &BytecodeSetPropertyArgs,
    edits: &[(Edited<'_>, &[(String, Value)])],
) -> Result<(Vec<Vec<Value>>, add_batch::StudioPrep)> {
    let assigned = || edits.iter().flat_map(|(_, assignments)| assignments.iter());
    if assigned().any(|(property, _)| property.eq_ignore_ascii_case("classname")) {
        bail!("ClassName is read-only");
    }
    let (settings_file, service_hint) = resolve_bytecode_cli_settings_file(
        args.input.settings_file.as_deref(),
        args.input.service_or_file.as_deref(),
        None,
    )?;
    let scope = parse_property_scope(&args.scope)?;
    let structural = assigned().any(|(property, _)| is_structural_property(property, scope));
    let locked_stores = if structural {
        project_store_files(&settings_file)?
    } else {
        BTreeSet::from([settings_file.clone()])
    };
    let locks = lock_existing_service_stores(locked_stores.iter().map(PathBuf::as_path))?;
    // An edit that may change a script path reads the store by its instances,
    // each script with what its path depends on; any other edit keeps the
    // columns of a store of an older version. Either way the edited instances
    // take their values.
    let paths_change = structural
        || assigned().any(|(property, _)| {
            property_affects_source_path(scope, property) || property.eq_ignore_ascii_case("source")
        });
    let (mut document, mut stored) = if paths_change {
        read_store_for_structure(&settings_file)?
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
            Edited::Selected(selector) => resolve_bytecode_selector_or_service_root(
                &document,
                &service,
                selector,
                "No matching instance",
            )
            .map(|resolved| resolved.index),
        })
        .collect::<Result<Vec<_>>>()?;
    let materialized = crate::app::profile::span("edited rows read");
    let placed = (indices.iter().zip(edits))
        .filter(|(index, (_, assignments))| {
            let instance = &document.instances[**index];
            (assignments.iter()).any(|(name, _)| edit::places_container(instance, name))
        })
        .map(|(index, _)| *index)
        .collect::<Vec<_>>();
    let mut rows = indices.clone();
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
        sources: Vec::new(),
        store_edited: false,
    };
    let assigning = crate::app::profile::span("property assignments");
    let mut applied = Vec::with_capacity(indices.len());
    let mut refusals = Refusals::default();
    let linked = match links.is_active() {
        true => instance_paths(&edit.document, &service, &indices),
        false => Vec::new(),
    };
    for (position, (index, (_, assignments))) in indices.into_iter().zip(edits).enumerate() {
        let owned = reject_owned_instance(&edit.document, index).and_then(|()| {
            let path = linked.get(position);
            path.map_or(Ok(()), |path| {
                check_link_path(&links, &service, path, false)
            })
        });
        if let Err(error) = owned {
            refusals.add(position, "", &error);
            continue;
        }
        let mut outcomes = Vec::with_capacity(assignments.len());
        for (property, value) in *assignments {
            match edit.apply(index, property.clone(), value.clone()) {
                Ok(outcome) => outcomes.push(outcome),
                Err(error) => refusals.add(position, "", &error),
            }
        }
        applied.push(outcomes);
    }
    refusals.check()?;
    drop(assigning);
    let finished = edit.finish(applied);
    release_settings_file_locks(locks);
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
    /// The children of each instance, kept until an assignment moves one.
    children: Option<Vec<Vec<usize>>>,
    /// The script sources to write, by instance index.
    sources: Vec<(usize, String)>,
    store_edited: bool,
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
}

impl StorePropertyEdit<'_> {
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
        let path = &instance_paths(&self.document, self.service, &[index])[0];
        check_link_path(self.links, self.service, path, subtree)
    }

    fn apply(
        &mut self,
        index: usize,
        mut property: String,
        mut value: Value,
    ) -> Result<AppliedAssignment> {
        let structural = is_structural_property(&property, self.scope);
        let instance = &self.document.instances[index];
        if edit::places_container(instance, &property)
            && names_property(instance, &property, self.scope)
        {
            self.check_links(index, true)?;
            let rows = self.subtree(index);
            let moved = edit::move_container(&mut self.document, &rows, &property, value)?;
            self.store_edited = true;
            return Ok(AppliedAssignment {
                index,
                stored: Some(property.clone()),
                requested: property,
                requested_differs: false,
                structural: false,
                moved: Some(moved),
            });
        }
        let (document, scope) = (&mut self.document, self.scope);
        fold_derived_property(document, index, &mut property, &mut value, scope)?;
        let (stored, requested_differs) =
            stored_property_edit(document, index, &property, &mut value, scope)?;
        let own = (self.settings_file, &self.document);
        let unresolved = self.references.qualify(&mut value, own.0, own.1)?;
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
        if property.eq_ignore_ascii_case("source")
            && matches!(self.scope, PropertyScope::Auto | PropertyScope::Property)
        {
            let source = value.as_str().context("Source must be a string")?;
            let class_name = &self.document.instances[index].class_name;
            if script_file_names(class_name).is_none() {
                bail!("{class_name} is not a Lua source container");
            }
            self.sources.push((index, source.to_string()));
            return Ok(AppliedAssignment {
                index,
                requested: property,
                stored: None,
                requested_differs: false,
                structural: false,
                moved: None,
            });
        }
        if structural {
            self.check_links(index, true)?;
            let subtree = self.subtree(index);
            self.moved.extend(subtree);
        }
        if self.before.is_none() && property_affects_source_path(self.scope, &stored) {
            let _span = crate::app::profile::span("edit before kept");
            let source_paths =
                build_editor_source_paths_by_index(&self.document, self.service, &self.service_dir);
            self.before = Some((self.document.clone(), source_paths));
        }
        instance_api::set_instance_property(&mut self.document, index, &stored, value, self.scope)?;
        if structural && stored != "Name" {
            self.children = None;
        }
        if structural
            && stored == "Parent"
            && let Some(parent) = self.document.instances[index].parent_index
        {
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
        })
    }

    /// Writes the store, the script files and the references to renamed and
    /// moved instances in one step, then gives each assignment its result.
    fn finish(
        mut self,
        mut applied: Vec<Vec<AppliedAssignment>>,
    ) -> Result<(Vec<Vec<Value>>, add_batch::StudioPrep)> {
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
                &SourcePathsBefore::capture(before_document, source_paths_before),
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
            let own_service = crate::project::storage::store_service_name(self.settings_file)
                .context("Service settings path has no service name")?;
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
                references::follow_edited_references(&edited, &mut documents);
            changed_services.extend(canonicalize_settings_references_for_move(
                &mut documents,
                self.service,
                &self.moved,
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
        if self.store_edited || followed {
            let _span = crate::app::profile::span("edited store encode");
            let document = &self.document;
            let encoded = match self.by_instances {
                true => self.stored.encode_restructured(document)?,
                false => self.stored.encode(document)?,
            };
            writes.insert(self.settings_file.to_path_buf(), encoded);
        }
        let preparing = crate::app::profile::span("studio prep");
        let mut studio = add_batch::StudioPrep::default();
        if let Some((before_document, _)) = &self.before {
            studio.add_store(before_document, &self.document, self.service);
        }
        drop(preparing);
        let folders = FolderSpellings::respell(&writes, &removals, &[]);
        let changed_paths = folders.changed_paths(&writes, &removals);
        studio.write_files(&folders, writes, &removals)?;
        let structural = (applied.iter().flatten())
            .filter(|assignment| assignment.structural)
            .map(|assignment| assignment.index)
            .collect::<Vec<_>>();
        let paths =
            build_editor_instance_paths_for_indices(&self.document, self.service, &structural);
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
            ..
        } = self;
        rayon::spawn(move || drop((document, stored, before)));
        Ok((results, studio))
    }
}

pub(super) fn bytecode_apply_property_batch(args: BytecodeApplyPropertyBatchArgs) -> Result<()> {
    let loaded = load_structural_project(None, &args.project_root)?;
    let link_enforcement = build_loaded_project_link_enforcement(&loaded, args.override_packages)?;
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
                let canonical = config::staged_path_to_project_source(stage_loaded, relative)?
                    .context("Could not resolve the projected source owner")?;
                let canonical_relative = canonical.strip_prefix(&stage.project_root)?;
                *source_path = loaded.root.join(canonical_relative);
            }
        }
        stage.finish_projection(true)?;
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
            document_instance_index_by_path_unique(
                &state.document,
                &entry.path_segments,
                &entry.path_ordinals,
            )?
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
    let mut moved_indices = HashMap::<String, HashSet<usize>>::new();
    for (service, roots) in roots_by_service {
        let document = &documents
            .get(&service)
            .context("Property batch service disappeared")?
            .document;
        let children = settings_children_by_parent(document);
        let indices = moved_indices.entry(service).or_default();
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
    let mut changed_services =
        references::follow_edited_references(&edited, &mut reference_documents);
    changed_services.extend(canonicalize_settings_references_for_moves(
        &mut reference_documents,
        &moved_indices,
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
            let mut source_paths_after =
                build_editor_source_paths_by_index(&state.document, service, service_dir);
            if let Some(source_paths_before) = state.source_paths_before.as_ref() {
                preserve_source_extensions_by_index(source_paths_before, &mut source_paths_after);
                collect_source_path_moves(
                    source_paths_before,
                    &source_paths_after,
                    &mut writes,
                    &mut removals,
                )?;
            }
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
        property_batch_file_mutations(&documents, &allowed_entries)?;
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
    adopt_single_positional_target(&mut args.input, args.service.as_deref(), &mut args.selector)?;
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
        .then(|| lock_existing_service_store(&settings_file))
        .transpose()?;
    let direct = read_bytecode_document_if_present(&settings_file, &service_hint)?;
    let use_project = project_service.is_some()
        && direct.as_ref().is_none_or(|(document, service, _)| {
            resolve_bytecode_selector(document, service, &args.selector, "No matching instance")
                .is_err()
        });
    let (document, inferred_service, source_paths, path_segments) = if use_project {
        let service = project_service.context("Project service is missing")?;
        let context = high_level_context(Path::new("."), Path::new("src"), service)?;
        (
            context.document,
            context.service,
            Some(context.source_paths_by_index),
            Some(context.path_segments_by_index),
        )
    } else {
        let (document, service, _) =
            direct.ok_or_else(|| missing_service_store_error(&settings_file))?;
        (document, service, None, None)
    };
    let resolved = resolve_bytecode_selector(
        &document,
        &inferred_service,
        &args.selector,
        "No matching instance",
    )?;
    let index = resolved.index;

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
    let service = if inferred_service.trim().is_empty() {
        resolved
            .path_segments
            .as_ref()
            .and_then(|segments| segments.first().cloned())
            .ok_or_else(|| anyhow::anyhow!("Could not infer service for source path"))?
    } else {
        inferred_service
    };
    let links = store_link_enforcement(&settings_file, args.override_packages)?;
    reject_read_only_link_edit(&links, &document, &service, index)?;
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
        let path_segments = path_segments
            .as_ref()
            .and_then(|paths| paths.get(index))
            .and_then(Option::as_ref)
            .context("Could not resolve projected instance path")?;
        if let Some(loaded) = config::try_load_project(None, Some(Path::new(".")))? {
            config::resolve_project_write_segments(&loaded, path_segments)?;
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
    let changed = read_file_if_present(path)
        .with_context(|| format!("Failed to read {}", path.display()))?
        .is_none_or(|current| current != source.as_bytes());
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

fn collect_source_path_moves(
    before: &[Option<PathBuf>],
    after: &[Option<PathBuf>],
    writes: &mut BTreeMap<PathBuf, Vec<u8>>,
    removals: &mut Vec<PathBuf>,
) -> Result<()> {
    collect_source_path_move_pairs(
        before
            .iter()
            .zip(after)
            .filter_map(|(from, to)| Some((from.as_deref()?, to.as_deref()?))),
        writes,
        removals,
    )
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

fn preserve_source_extensions_by_index(before: &[Option<PathBuf>], after: &mut [Option<PathBuf>]) {
    for (from, to) in before.iter().zip(after) {
        let (Some(from), Some(to)) = (from, to) else {
            continue;
        };
        preserve_source_path_extension(from, to);
    }
}

/// The script file and the folder each instance of a store had before an
/// edit, by settings id.
pub(crate) struct SourcePathsBefore {
    pub(super) files: HashMap<String, PathBuf>,
    folders: HashMap<String, PathBuf>,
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
        }
    }

    /// Plans the moves of the files that are no scripts of the store along
    /// with the folders they are in, `moved` from the settings id of its
    /// instance to its new place. One whose name is taken there stays.
    pub(crate) fn collect_other_file_moves<'a>(
        &self,
        moved: impl IntoIterator<Item = (&'a str, &'a Path)>,
        writes: &mut BTreeMap<PathBuf, Vec<u8>>,
        removals: &mut Vec<PathBuf>,
    ) -> Result<()> {
        let moved = (moved.into_iter())
            .filter_map(|(id, to)| Some((self.folders.get(id)?, to)))
            .filter(|(from, to)| exact_path_key(from) != exact_path_key(to))
            .collect::<Vec<_>>();
        if moved.is_empty() {
            return Ok(());
        }
        let scripts = (self.files.values()).map(|path| path_key(path));
        let scripts = scripts.collect::<HashSet<_>>();
        let folders = (self.folders.values()).map(|path| path_key(path));
        let folders = folders.collect::<HashSet<_>>();
        let mut pairs = Vec::new();
        for (from, to) in moved {
            let within = walkdir::WalkDir::new(from).min_depth(1).into_iter();
            for entry in within.filter_entry(|entry| !folders.contains(&path_key(entry.path()))) {
                let Ok(entry) = entry else { continue };
                let place = to.join(entry.path().strip_prefix(from)?);
                if !entry.file_type().is_dir()
                    && !scripts.contains(&path_key(entry.path()))
                    && (path_key(entry.path()) == path_key(&place) || !place.exists())
                {
                    pairs.push((entry.into_path(), place));
                }
            }
        }
        let pairs = pairs
            .iter()
            .map(|(from, to)| (from.as_path(), to.as_path()));
        collect_source_path_move_pairs(pairs, writes, removals)
    }
}

/// The folder of each instance below the service that holds scripts, by the
/// `paths` of those.
pub(crate) fn source_folders_by_index<'a>(
    document: &SettingsBytecode,
    paths: &'a [Option<PathBuf>],
) -> HashMap<usize, &'a Path> {
    let instances = &document.instances;
    let mut holds = vec![false; instances.len()];
    for parent in instances
        .iter()
        .filter_map(|instance| instance.parent_index)
    {
        holds[parent] = true;
    }
    let mut folders = HashMap::new();
    for (index, path) in paths.iter().enumerate() {
        let mut folder = path.as_deref().and_then(Path::parent);
        let mut at = if holds[index] {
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
    for (instance, to) in after_document.instances.iter().zip(&mut after) {
        if let Some(to) = to
            && let Some(from) = before.files.get(&instance.settings_id)
        {
            preserve_source_path_extension(from, to);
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
        Ok(())
    }

    /// `written`, the outcome of writing the edit's files, with the folders
    /// that took its spelling renamed back where it failed.
    fn applied(&self, written: Result<()>) -> Result<()> {
        let Err(error) = written else {
            return Ok(());
        };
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
        fs::rename(to, from)
    } else {
        Ok(())
    };
    let Err(error) = moved else {
        return write_bytes_if_changed(from, original);
    };
    fs::write(from, original).with_context(|| format!("Failed to write {}", from.display()))?;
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
        .iter()
        .map(|path| read_file_if_present(path))
        .collect::<io::Result<Vec<_>>>()?;
    let kept = kept_removals(writes, &paths, &originals);
    let removed = removals
        .iter()
        .map(|path| exact_path_key(path))
        .filter(|key| !kept.contains(key))
        .collect::<HashSet<_>>();
    // A script another path receives as it is only moves.
    let received = (paths.iter().zip(&originals))
        .filter(|(_, original)| original.is_none())
        .filter_map(|(path, _)| writes.get(path).map(Vec::as_slice))
        .collect::<HashSet<_>>();
    let replaced = paths.iter().zip(&originals).filter_map(|(path, original)| {
        let (before, after) = (original.as_deref()?, writes.get(path).map(Vec::as_slice));
        let changes = after.is_some()
            || removed.contains(&exact_path_key(path)) && !received.contains(before);
        changes.then_some((path.as_path(), before, after))
    });
    let recased = case_moves
        .iter()
        .map(|(_, to, original)| (to.as_path(), original.as_slice(), Some(&*writes[*to])));
    let history = keep_scripts(replaced.chain(recased))?;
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
    let apply = (|| -> Result<()> {
        for (index, (from, to, _)) in case_moves.iter().enumerate() {
            let renamed = from.file_name() != to.file_name();
            if renamed {
                fs::rename(from, to).with_context(|| {
                    format!("Failed to move {} to {}", from.display(), to.display())
                })?;
            }
            started.push((index, renamed));
            write_bytes_if_changed(to, &writes[*to])?;
        }
        for (path, bytes) in writes {
            if case_paths.contains(&exact_path_key(path)) {
                continue;
            }
            if let Some(parent) = path.parent() {
                let mut missing = Vec::new();
                let mut current = parent;
                while !current.exists() {
                    missing.push(current.to_path_buf());
                    current = current
                        .parent()
                        .context("Source path has no existing ancestor")?;
                }
                fs::create_dir_all(parent)?;
                missing.reverse();
                created_directories.extend(missing);
            }
            write_bytes_if_changed(path, bytes)?;
        }
        for path in removals {
            let key = exact_path_key(path);
            if case_paths.contains(&key) || kept.contains(&key) {
                continue;
            }
            if path.is_file() {
                set_path_readonly(path, false)?;
                fs::remove_file(path)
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
        Ok(())
    })();
    let Err(error) = apply else {
        return Ok(());
    };
    history.into_iter().for_each(SyncHistory::withdraw);
    let mut rollback_errors = Vec::new();
    for (path, original) in paths.iter().zip(originals).rev() {
        let restore = if let Some(original) = original {
            if let Some(parent) = path.parent()
                && let Err(create_error) = fs::create_dir_all(parent)
            {
                rollback_errors.push(format!("{}: {create_error}", parent.display()));
                continue;
            }
            write_bytes_if_changed(path, &original)
        } else if path.is_file() {
            fs::remove_file(path).map_err(anyhow::Error::from)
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
        match fs::remove_dir(&directory) {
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
        Err(error)
    } else {
        Err(error).context(format!(
            "Filesystem rollback was incomplete: {}",
            rollback_errors.join("; ")
        ))
    }
}

pub(super) struct SettingsFileLock {
    path: PathBuf,
    token: String,
}

impl Drop for SettingsFileLock {
    fn drop(&mut self) {
        let still_ours =
            fs::read_to_string(&self.path).is_ok_and(|content| content.trim() == self.token);
        if still_ours {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Releases `locks` all at once: each is a file of its own to delete, and
/// a delete waits on the disk.
pub(super) fn release_settings_file_locks(locks: Vec<SettingsFileLock>) {
    use rayon::prelude::*;
    let _span = crate::app::profile::span("store locks released");
    locks.into_par_iter().for_each(drop);
}

/// Pulls a missing service store from Studio before a command reads or edits
/// it, so the first `bs`, `tr`, `in` or batch op on a service goes on instead
/// of stopping at "pull from Studio". Only a daemon that is already running is
/// asked; any failure leaves the usual missing-store error to the caller.
pub(crate) fn pull_missing_service_store(settings_file: &Path) {
    if settings_file.exists() || !crate::daemon::can_ask_daemon(false) {
        return;
    }
    let Some(service) =
        crate::project::storage::store_service_name(settings_file).filter(|name| !name.is_empty())
    else {
        return;
    };
    let mut project_root = PathBuf::from(".");
    let mut src_dir = PathBuf::from("src");
    if crate::project::layout::ensure_explicit_project_root(&project_root).is_err()
        || crate::project::layout::apply_configured_project_layout(&mut project_root, &mut src_dir)
            .is_err()
    {
        return;
    }
    let parameters = json!({
        "srcDir": src_dir,
        "services": service,
        "bridgeWaitSeconds": 1.0,
        "exportAllProperties": false,
    });
    match crate::daemon::daemon_control_request(
        crate::automation::op::PULL,
        Some(&project_root),
        parameters,
        false,
    ) {
        Ok(result) if settings_file.exists() => {
            let kept = result["keptFileCount"]
                .as_u64()
                .map_or_else(String::new, |kept| {
                    format!(" and kept {kept} local file(s) it has not synced")
                });
            eprintln!("[renium] {service} had no store; pulled it from Studio first{kept}");
        }
        Ok(_) => {}
        Err(error) => {
            eprintln!("[renium] {service} has no store and the pull from Studio failed: {error:#}");
        }
    }
}

pub(super) fn missing_service_store_error(settings_file: &Path) -> anyhow::Error {
    let service =
        crate::project::storage::store_service_name(settings_file).filter(|name| !name.is_empty());
    match service {
        Some(name) if !crate::rbx::model::is_service_class(&name) => anyhow::anyhow!(
            "The project has no service {name}; `rbx f {name}` finds an instance by that name"
        ),
        Some(service) => anyhow::anyhow!(
            "No synced Renium store for service '{service}' at {}.\n       \
             Check the service name, pull from Studio, or create it by adding an instance:\n         \
             rbx ba {service} --name <Name> --class-name <Class>",
            settings_file.display()
        ),
        None => anyhow::anyhow!(
            "No Renium settings store at {}. Pass a synced service name or a .renium file.",
            settings_file.display()
        ),
    }
}

pub(super) fn ensure_service_store_exists(settings_file: &Path, service_hint: &str) -> Result<()> {
    pull_missing_service_store(settings_file);
    if settings_file.exists() {
        return Ok(());
    }
    let mut document = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: Vec::new(),
    };
    let service = Some(service_hint.trim().to_string())
        .filter(|service| !service.is_empty())
        .or_else(|| crate::project::storage::store_service_name(settings_file))
        .unwrap_or_default();
    if !service.is_empty() {
        document.instances.push(SettingsBytecodeInstance::new(
            "editor:0".to_string(),
            service.clone(),
            service,
            None,
        ));
    }
    document
        .write_file(settings_file)
        .with_context(|| format!("Failed to create {}", settings_file.display()))
}

/// Reads a store for a query that answers for all of it (`read_whole_store`),
/// pulling it first when the project does not have it yet.
fn read_existing_service_store(
    settings_file: &Path,
) -> Result<(SettingsBytecode, Option<RowReader>)> {
    pull_missing_service_store(settings_file);
    if !settings_file.exists() {
        return Err(missing_service_store_error(settings_file));
    }
    read_whole_store(settings_file)
}

pub(super) fn lock_existing_service_store(settings_file: &Path) -> Result<SettingsFileLock> {
    pull_missing_service_store(settings_file);
    if !settings_file.exists() {
        return Err(missing_service_store_error(settings_file));
    }
    acquire_settings_file_lock(settings_file)
}

/// `lock_existing_service_store` for several stores at once, locked in the
/// order `acquire_settings_file_locks` gives them.
pub(super) fn lock_existing_service_stores<'a>(
    settings_files: impl IntoIterator<Item = &'a Path>,
) -> Result<Vec<SettingsFileLock>> {
    let _span = crate::app::profile::span("store locks");
    let settings_files = settings_files.into_iter().collect::<Vec<_>>();
    for settings_file in &settings_files {
        pull_missing_service_store(settings_file);
        if !settings_file.exists() {
            return Err(missing_service_store_error(settings_file));
        }
    }
    acquire_settings_file_locks(settings_files)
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

/// The lock file of the store at `settings_file`.
fn settings_lock_path(settings_file: &Path) -> PathBuf {
    PathBuf::from(format!("{}.lock", settings_file.display()))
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
    if let Some(parent) = settings_file.parent()
        && !parent.exists()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create {}", parent.display()))?;
    }
    let lock_path = settings_lock_path(settings_file);
    for attempt in 0..240 {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(mut file) => {
                let token = format!("{} {}", std::process::id(), current_millis());
                let _ = writeln!(file, "{token}");
                return Ok(SettingsFileLock {
                    path: lock_path,
                    token,
                });
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if attempt > 10 {
                    let owner_alive = fs::read_to_string(&lock_path)
                        .ok()
                        .and_then(|content| {
                            content
                                .split_whitespace()
                                .next()
                                .and_then(|pid| pid.parse::<u32>().ok())
                        })
                        .is_some_and(is_process_alive);
                    if !owner_alive {
                        let _ = fs::remove_file(&lock_path);
                    }
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("Failed to lock {}", settings_file.display()));
            }
        }
    }
    bail!(
        "Timed out waiting for settings file lock: {}",
        settings_file.display()
    )
}

#[cfg(test)]
mod case_move_tests {
    use super::*;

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
        fs::remove_dir_all(root).unwrap();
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
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod content_successor_tests {
    use super::*;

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
        let (name, differs) = stored_property_edit(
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

    fn locked(stores: &[PathBuf]) -> Vec<String> {
        let locks = acquire_settings_file_locks(stores.iter().map(PathBuf::as_path)).unwrap();
        let name = |lock: &SettingsFileLock| lock.path.file_name().map(|name| name.to_owned());
        let names = locks.iter().filter_map(name);
        names
            .map(|name| name.to_string_lossy().to_lowercase())
            .collect()
    }

    /// Stores are locked in one order however a command spells them.
    #[test]
    fn stores_are_locked_in_one_order_in_any_spelling() {
        let root = crate::tests::support::temp_dir("store-lock-order");
        let first = locked(&[root.join("ä.renium"), root.join("Ö.renium")]);
        let second = locked(&[root.join("Ä.renium"), root.join("ö.renium")]);
        assert_eq!(first, ["ä.renium.lock", "ö.renium.lock"]);
        assert_eq!(second, first);
        fs::remove_dir_all(root).unwrap();
    }
}
