use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::app::context;
use crate::app::output::{log_global, print_json_output, print_json_result};
use crate::app::timing::current_millis;
use crate::automation::reconcile::{SentEdit, history as sync_history, is_source_path};
use crate::automation::tools::script_there_or_removed;
use crate::bytecode::target::leading_service;
use crate::bytecode::{
    FolderSpellings, SourcePathsBefore, acquire_settings_file_lock, apply_file_mutations,
    collect_source_path_updates, same_file,
};
use crate::cli::{EditorRevertArgs, ProjectSourceArgs, PushEditorChangesArgs};
use crate::editor::document::document_instance_index_by_settings_id;
use crate::editor::paths::build_editor_source_paths_by_index;
use crate::editor::sync::push_editor_changes_result;
use crate::editor::types::{EditorChangeSet, EditorHistoryEntry, EditorRevertManifest};
use crate::project::config;
use crate::project::experience::project_path;
use crate::project::layout::apply_configured_project_layout;
use crate::project::sourcemap::path_to_sourcemap_relative;
use crate::project::storage;
use crate::rbx::encode::rbx_serialized_property_name_for_logical;
use crate::roblox::services::DEFAULT_SYNC_SERVICES;
use crate::settings::bytecode::{
    SettingsBytecode, encode_settings_bytecode, reindex_reference_indices,
};
use crate::settings::instance::{
    AddInstanceSpec, PropertyScope, add_instance, remove_instances_at_indices,
    set_instance_property,
};
use crate::settings::tree::settings_children_by_parent;
use crate::snapshot::export::is_store_path;
use crate::snapshot::refs::{settings_instance_path, stabilize_record_references};
use crate::studio::bridge::BridgeServer;
use crate::system::files::{
    absolutize_under, case_folded_path_key, create_unique_directory,
    ensure_existing_ancestor_inside, path_key, pretty_json_text, read_json_file,
    resolve_project_root_if_present, retry_denied, sanitize_ascii_identifier,
    service_settings_path, validate_filesystem_instance_name,
};

/// The newest items of small pushes the history keeps.
const KEPT_PUSHED_ITEMS: usize = 1_000;

pub(crate) struct EditorHistoryTransaction {
    stage_root: PathBuf,
    history_root: PathBuf,
    published: Vec<(PathBuf, PathBuf)>,
    active: bool,
}

impl EditorHistoryTransaction {
    fn create(project_root: &Path) -> Result<Self> {
        let renium_root = project_root.join(".renium");
        let stage_root = create_unique_directory(&renium_root, ".editor-history-stage-")?;
        Ok(Self {
            stage_root,
            history_root: renium_root.join("editor-history"),
            published: Vec::new(),
            active: true,
        })
    }

    pub(crate) fn publish(&mut self) -> Result<()> {
        fs::create_dir_all(&self.history_root)
            .with_context(|| format!("Failed to create {}", self.history_root.display()))?;
        let mut entries = fs::read_dir(&self.stage_root)
            .with_context(|| format!("Failed to read {}", self.stage_root.display()))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries {
            let source = entry.path();
            let destination = self.history_root.join(entry.file_name());
            if let Err(error) = retry_denied(|| fs::rename(&source, &destination)) {
                let rollback = self.rollback_published();
                if let Err(rollback_error) = rollback {
                    self.active = false;
                    bail!(
                        "Failed to publish editor history: {error}; rollback failed: {rollback_error}; recovery files remain in {}",
                        self.stage_root.display()
                    );
                }
                return Err(error).with_context(|| {
                    format!(
                        "Failed to publish editor history to {}",
                        destination.display()
                    )
                });
            }
            self.published.push((source, destination));
        }
        Ok(())
    }

    fn rollback_published(&mut self) -> Result<()> {
        for (source, destination) in self.published.iter().rev() {
            if destination.exists() {
                retry_denied(|| fs::rename(destination, source)).with_context(|| {
                    format!(
                        "Failed to restore pending editor history from {}",
                        destination.display()
                    )
                })?;
            }
        }
        self.published.clear();
        Ok(())
    }

    pub(crate) fn commit(mut self) {
        self.active = false;
        let _ = fs::remove_dir(&self.stage_root);
        sync_history::drop_oldest_entries(&self.history_root, KEPT_PUSHED_ITEMS, true);
    }
}

impl Drop for EditorHistoryTransaction {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        if let Err(error) = self.rollback_published() {
            eprintln!(
                "[renium] editor history rollback failed: {error:#}; recovery files remain in {}",
                self.stage_root.display()
            );
            self.active = false;
            return;
        }
        let _ = fs::remove_dir_all(&self.stage_root);
    }
}

#[derive(Deserialize)]
struct EditorHistorySourceBatch {
    rows: Vec<EditorHistorySourceRow>,
}

#[derive(Deserialize)]
struct EditorHistorySourceRow {
    index: usize,
    source: Option<String>,
    error: Option<String>,
}

fn fetch_editor_history_sources(
    bridge: &BridgeServer,
    entries: &[EditorHistoryEntry],
) -> (HashMap<usize, String>, HashMap<usize, String>) {
    let mut indexes_by_service = BTreeMap::<&str, Vec<usize>>::new();
    for (index, entry) in entries.iter().enumerate() {
        if entry.source_key.is_some() {
            indexes_by_service
                .entry(&entry.service)
                .or_default()
                .push(index);
        }
    }

    let mut sources = HashMap::new();
    let mut errors = HashMap::new();
    for (service, indexes) in indexes_by_service {
        for batch in indexes.chunks(64) {
            let selectors = batch
                .iter()
                .map(|index| {
                    let entry = &entries[*index];
                    json!({
                        "index": index,
                        "pathSegments": &entry.path_segments,
                        "pathOrdinals": &entry.path_ordinals,
                    })
                })
                .collect::<Vec<_>>();
            for index in batch {
                errors.insert(
                    *index,
                    "Studio did not return the script Source".to_string(),
                );
            }
            let response = bridge
                .call(
                    "getLiveSourceBatch",
                    json!({ "service": service, "selectors": selectors }),
                )
                .and_then(|value| {
                    serde_json::from_value::<EditorHistorySourceBatch>(value)
                        .context("Studio returned an invalid live source batch")
                });
            match response {
                Ok(response) => {
                    for row in response.rows {
                        if let Some(source) = row.source {
                            sources.insert(row.index, source);
                            errors.remove(&row.index);
                        } else if let Some(error) = row.error {
                            errors.insert(row.index, error);
                        }
                    }
                }
                Err(error) => {
                    let message = format!("{error:#}");
                    for index in batch {
                        errors.insert(*index, message.clone());
                    }
                }
            }
        }
    }
    (sources, errors)
}

pub(crate) fn save_editor_history_entries(
    bridge: &BridgeServer,
    project_root_arg: &Path,
    changes: &EditorChangeSet,
) -> Result<Option<EditorHistoryTransaction>> {
    if changes.history_entries.is_empty() {
        return Ok(None);
    }
    let project_root = resolve_project_root_if_present(project_root_arg)?;
    let (source_before_by_index, source_errors_by_index) =
        fetch_editor_history_sources(bridge, &changes.history_entries);
    write_editor_history_entries(
        &project_root,
        &changes.history_entries,
        &source_before_by_index,
        &source_errors_by_index,
    )
}

type HistoryFiles<'a> = Vec<(PathBuf, Cow<'a, [u8]>)>;

/// Writes the files of history entries. Each entry is a directory of its own
/// in the transaction's stage, which is published whole: the files are
/// written side by side and none of them replaces a file in place.
fn write_history_files(staged: &[(PathBuf, HistoryFiles<'_>)]) -> Result<()> {
    staged.par_iter().try_for_each(|(entry_dir, files)| {
        fs::create_dir_all(entry_dir)
            .with_context(|| format!("Failed to create {}", entry_dir.display()))?;
        files.iter().try_for_each(|(path, bytes)| {
            fs::write(path, bytes).with_context(|| format!("Failed to write {}", path.display()))
        })
    })
}

pub(crate) fn write_editor_history_entries(
    project_root: &Path,
    entries: &[EditorHistoryEntry],
    source_before_by_index: &HashMap<usize, String>,
    source_errors_by_index: &HashMap<usize, String>,
) -> Result<Option<EditorHistoryTransaction>> {
    let _span = crate::app::profile::span("editor history entries written");
    // The entries of a push share its stamp and order by their sequence.
    let created_unix_ms = current_millis();
    let mut transaction = None;
    let mut seen = HashSet::new();
    let mut staged = Vec::new();
    for (sequence, entry) in entries.iter().enumerate() {
        let identity = format!(
            "{}:{}:{}",
            entry.service,
            entry.settings_id.as_deref().unwrap_or(""),
            entry
                .source_path
                .as_ref()
                .map(|path| path_key(path))
                .unwrap_or_default()
        );
        if !seen.insert(identity) {
            continue;
        }

        let source_path = entry
            .source_path
            .as_ref()
            .map(|path| absolutize_under(project_root, path));
        let source_before = source_before_by_index.get(&sequence);
        let source_changed = source_before.is_some_and(|before| {
            source_path
                .as_ref()
                .and_then(|path| fs::read_to_string(path).ok())
                .as_ref()
                != Some(before)
        });
        if entry.settings_before.is_none() && !source_changed {
            if let Some(error) = source_errors_by_index
                .get(&sequence)
                .filter(|error| error.as_str() != "Script was not found")
            {
                log_global(
                    5,
                    format_args!(
                        "[renium] editor history skipped Source for {}: {}",
                        entry.path_segments.join("."),
                        error
                    ),
                );
            }
            continue;
        }

        let safe_name = sanitize_history_component(
            entry
                .settings_id
                .as_deref()
                .or_else(|| entry.path_segments.last().map(String::as_str))
                .unwrap_or("item"),
        );
        let transaction =
            transaction.get_or_insert(EditorHistoryTransaction::create(project_root)?);
        let entry_dir = transaction.stage_root.join(format!(
            "{created_unix_ms}-{sequence:06}-{}-{safe_name}",
            entry.service
        ));
        let mut files = HistoryFiles::with_capacity(3);

        let settings_backup = if let Some(bytes) = entry.settings_before.as_ref() {
            let file_name = "settings.renium";
            files.push((entry_dir.join(file_name), Cow::Borrowed(bytes.as_slice())));
            Some(file_name.to_string())
        } else {
            None
        };

        let source_backup = if source_changed {
            let file_name = "source.luau";
            let source = source_before.expect("changed Source has a previous value");
            files.push((entry_dir.join(file_name), Cow::Borrowed(source.as_bytes())));
            Some(file_name.to_string())
        } else {
            None
        };

        let source_path = source_path
            .as_ref()
            .map(|path| path_to_sourcemap_relative(project_root, path));
        let manifest = EditorRevertManifest {
            version: 1,
            created_unix_ms,
            service: entry.service.clone(),
            source_path,
            settings_id: entry.settings_id.clone(),
            path_segments: entry.path_segments.clone(),
            class_name: entry.class_name.clone(),
            settings_backup,
            source_backup,
        };
        let manifest = pretty_json_text(&manifest)?.into_bytes();
        files.push((entry_dir.join("manifest.json"), Cow::Owned(manifest)));
        staged.push((entry_dir, files));
    }
    write_history_files(&staged)?;
    Ok(transaction)
}

pub(crate) fn editor_revert(mut args: EditorRevertArgs) -> Result<()> {
    apply_configured_project_layout(&mut args.project_root, &mut args.src_dir)?;
    let project_root = resolve_project_root_if_present(&args.project_root)?;
    let src_root = absolutize_under(&project_root, &args.src_dir);
    let history_root = project_root.join(".renium").join("editor-history");
    if args.list {
        let limit = args.limit.map_or(20, |n| n.get());
        let result = sync_history::history_list(&project_root, &src_root, limit)?;
        return print_json_output(&result, false);
    }
    if let Some(id) = args.preview.as_ref().or(args.through.as_ref()) {
        let apply = args.through.is_some();
        let (mut result, paths) = sync_history::undo_through(&project_root, &src_root, id, apply)?;
        tell_studio(&mut result, args, project_root, paths)?;
        return print_json_output(&result, false);
    }
    let mut requested_path = (args.path.as_deref())
        .map(|path| requested_file(&project_root, &src_root, path))
        .transpose()?;
    let store = requested_path.clone().filter(|path| is_store_path(path));
    if let Some(store) = store.filter(|_| args.sync.is_none()) {
        let relative = project_relative_path(&project_root, &store)?;
        args.sync = Some(sync_history::newest_change_of(&project_root, &relative)?);
        requested_path = args.print.then_some(store);
    }
    let service = (args.service.as_deref())
        .filter(|_| requested_path.is_none() && args.settings_id.is_none());
    if args.sync.is_some() || service.is_some() {
        let id = args.sync.as_deref().unwrap_or("latest");
        if let Some(path) = requested_path.as_deref() {
            let relative = project_relative_path(&project_root, path)?;
            let file = sync_history::sync_entry_file(&project_root, &src_root, id, &relative)?;
            return revert_sync_entry_file(args, project_root, path, file);
        }
        let restored = match service {
            Some(service) => {
                validate_filesystem_instance_name(service, "service")?;
                let files = match config::try_load_project(None, Some(&project_root))? {
                    Some(loaded) => config::files_of_service(&loaded, service),
                    None => {
                        let folder = src_root.join(service);
                        vec![service_settings_path(&folder), folder]
                    }
                };
                sync_history::revert_service(&project_root, &src_root, (service, &files))?
            }
            None => sync_history::revert_sync(&project_root, &src_root, id)?,
        };
        let mut output = json!({
            "ok": true,
            "historyId": restored.id,
            "undone": restored.command,
            "changedPathCount": restored.paths.len(),
        });
        if let Some(replaced) = &restored.replaced {
            output["undo"] = json!(format!("rbx rev --sync {replaced}"));
        }
        let shown = |paths: &[PathBuf]| {
            let paths = paths.iter();
            let paths = paths.map(|path| path_to_sourcemap_relative(&project_root, path));
            json!(paths.collect::<Vec<_>>())
        };
        if !restored.kept_edits.is_empty() {
            output["laterEditsKept"] = shown(&restored.kept_edits);
        }
        if args.details {
            output["changedPaths"] = shown(&restored.paths);
        }
        tell_studio(&mut output, args, project_root, restored.paths)?;
        return print_json_result(&output, false);
    }
    if requested_path.is_none() && args.settings_id.is_none() {
        bail!(
            "Say what to take back: `--sync latest`, `--sync ID` from `rbx rev --list`, `--path FILE` or `--service NAME`"
        );
    }

    if let Some(id) = args.settings_id.as_deref()
        && requested_path.is_none()
    {
        let script = script_of_instance(&project_root, id)?;
        let relative = script
            .as_deref()
            .map(|script| project_relative_path(&project_root, script))
            .transpose()?;
        let change = sync_history::last_change_of_instance(&project_root, id, relative.as_deref())?;
        let pushed =
            find_newest_history_manifest(&project_root, &history_root, None, Some(id), None)?;
        if let Some(change) =
            change.filter(|change| pushed.is_none_or(|(pushed, _)| pushed <= change.committed_ms))
        {
            if let Some(before) = change.before {
                let item = KeptItem::of_change(&project_root, id, change.id, before);
                let (mut output, paths) = restore_kept_item(&project_root, &src_root, item)?;
                output["command"] = json!(change.command);
                name_the_undo(&mut output, &project_root);
                tell_studio(&mut output, args, project_root, paths)?;
                return print_json_result(&output, false);
            }
            requested_path = script;
        }
    }

    let newest_manifest = match requested_path
        .as_ref()
        .and_then(|path| history_manifest_from_request(&history_root, path))
    {
        Some(path) => Some(path),
        None => {
            let newest = find_newest_history_manifest(
                &project_root,
                &history_root,
                args.service.as_deref(),
                args.settings_id.as_deref(),
                requested_path.as_deref().map(path_key).as_deref(),
            )?;
            if let Some(path) = &requested_path {
                let relative = project_relative_path(&project_root, path)?;
                let pushed = newest.as_ref().map(|(time, _)| *time);
                let saved =
                    sync_history::text_before_last_change(&project_root, &relative, pushed)?;
                if let Some(file) = saved {
                    return revert_sync_entry_file(args, project_root, path, file);
                }
            }
            newest.map(|(_, path)| path)
        }
    };
    let manifest_path = newest_manifest.with_context(|| match &args.settings_id {
        Some(id) => format!(
            "No push kept the instance {id}; `rbx rev --service SERVICE` takes back the newest command that changed a service"
        ),
        None => "The history holds nothing for this file; `rbx rev --list` names the files it holds"
            .to_string(),
    })?;
    if args.print {
        let source = history_source_backup(&manifest_path)?;
        std::io::stdout()
            .write_all(&source)
            .context("Failed to write the saved file content")?;
        return Ok(());
    }
    let (mut output, changed_paths) =
        revert_history_manifest(&project_root, &src_root, &manifest_path)?;
    tell_studio(&mut output, args, project_root, changed_paths)?;
    print_json_result(&output, false)
}

/// The file of the script that has the id `settings_id` in one of the stores.
fn script_of_instance(project_root: &Path, settings_id: &str) -> Result<Option<PathBuf>> {
    for store in storage::store_files(project_root)? {
        let document = SettingsBytecode::read_structure_file(&store)?;
        if let Some(script) = script_of(&document, &store, settings_id) {
            return Ok(Some(script));
        }
    }
    Ok(None)
}

/// The file of the script `settings_id` of the `document` that the store at
/// `store` holds.
pub(crate) fn script_of(
    document: &SettingsBytecode,
    store: &Path,
    settings_id: &str,
) -> Option<PathBuf> {
    let index = document_instance_index_by_settings_id(document, settings_id)?;
    let mut services = document.instances.iter();
    let service = services.find(|instance| instance.parent_index.is_none())?;
    let folder = storage::source_directory(store);
    build_editor_source_paths_by_index(document, &service.name, &folder).swap_remove(index)
}

/// The file `path` names: one of the project or of its history, else a script
/// by any name `rbx sr` takes, of those the project has or had.
fn requested_file(project_root: &Path, src_root: &Path, path: &Path) -> Result<PathBuf> {
    let file = project_root.join(project_path(project_root, &path.to_string_lossy()));
    if file.exists() || is_store_path(path) {
        return Ok(file);
    }
    let removed = sync_history::removed_scripts(project_root)?;
    let removed = (removed.iter())
        .map(|path| project_root.join(path))
        .collect::<Vec<_>>();
    if removed.iter().any(|path| path_key(path) == path_key(&file)) {
        return Ok(file);
    }
    let typed = path.to_string_lossy();
    match script_there_or_removed(project_root, src_root, &typed, &removed) {
        Err(_) if is_source_path(path) => Ok(file),
        Err(error) => match leading_service(&typed, |name| DEFAULT_SYNC_SERVICES.contains(&name)) {
            Some(service) => bail!(
                "{error}. `rbx rev --service {service}` takes back the newest command that changed {service}, instances and scripts"
            ),
            None => Err(error),
        },
        script => script,
    }
}

fn add_studio_result(output: &mut Value, studio: Value) {
    output["ok"] = studio["ok"].clone();
    output["studio"] = studio;
}

fn project_relative_path(project_root: &Path, path: &Path) -> Result<PathBuf> {
    let relative = path.strip_prefix(project_root).with_context(|| {
        format!(
            "{} is outside the project {}",
            path.display(),
            project_root.display()
        )
    })?;
    Ok(relative
        .components()
        .filter(|component| !matches!(component, std::path::Component::CurDir))
        .collect())
}

fn revert_sync_entry_file(
    args: EditorRevertArgs,
    project_root: PathBuf,
    requested: &Path,
    file: sync_history::SyncEntryFile,
) -> Result<()> {
    if args.print {
        // A store is compressed bytecode; its text form is what a reader can
        // grep, the same rendering git diff shows through vc-textconv.
        if is_store_path(&file.path) {
            let text = |piece: String| print!("{piece}");
            return crate::project::version_control::store_text_of(&file.bytes, text).with_context(
                || format!("Could not decode the saved store {}", file.path.display()),
            );
        }
        std::io::stdout()
            .write_all(&file.bytes)
            .context("Failed to write the saved file content")?;
        return Ok(());
    }
    // A store and the scripts beside it belong together, so a store comes
    // back with its whole entry.
    if is_store_path(&file.path) {
        bail!(
            "{} comes back with the whole sync: `rbx rev --sync {}`; `--print` shows what it held",
            file.path.display(),
            file.id
        );
    }
    let target = project_root.join(&file.path);
    let mut output = json!({
        "ok": true,
        "restored": path_to_sourcemap_relative(&project_root, &target),
        "from": file.id,
        "command": file.command,
        "time": file.time,
    });
    if path_key(requested) != path_key(&target) {
        output["movedFrom"] = json!(path_to_sourcemap_relative(&project_root, requested));
    }
    apply_file_mutations(&BTreeMap::from([(target.clone(), file.bytes)]), &[])?;
    name_the_undo(&mut output, &project_root);
    if let Some(note) = file.note {
        output["note"] = json!(note);
    }
    tell_studio(&mut output, args, project_root, vec![target])?;
    print_json_result(&output, false)
}

/// Says how what this command replaced comes back.
fn name_the_undo(output: &mut Value, project_root: &Path) {
    if let Some(replaced) = context::running_entry(project_root)
        && let Some(id) = replaced.file_name()
    {
        output["undo"] = json!(format!("rbx rev --sync {}", id.to_string_lossy()));
    }
}

/// The saved file content of a history entry, without restoring anything.
fn history_source_backup(manifest_path: &Path) -> Result<Vec<u8>> {
    let manifest: EditorRevertManifest = read_json_file(manifest_path)?;
    let name = manifest
        .source_backup
        .as_deref()
        .context("This history entry has no saved file content")?;
    let manifest_dir = manifest_path
        .parent()
        .context("Editor revert manifest has no parent directory")?;
    let path = manifest_dir.join(name);
    ensure_existing_ancestor_inside(manifest_dir, &path, "source backup")?;
    fs::read(&path).with_context(|| format!("Failed to read source backup {}", path.display()))
}

fn history_manifest_from_request(history_root: &Path, requested: &Path) -> Option<PathBuf> {
    let candidate = if requested
        .file_name()
        .is_some_and(|name| name == "manifest.json")
    {
        requested.to_path_buf()
    } else {
        requested.join("manifest.json")
    };
    let inside_history = path_key(&candidate).starts_with(&format!("{}/", path_key(history_root)));
    (inside_history && candidate.is_file()).then_some(candidate)
}

/// The entries of small pushes and of the editor extension.
fn history_manifests(history_root: &Path) -> Result<Vec<(EditorRevertManifest, PathBuf)>> {
    if !history_root.exists() {
        return Ok(Vec::new());
    }
    fs::read_dir(history_root)?
        .map(|entry| Ok(entry?.path().join("manifest.json")))
        .filter(|path| path.as_ref().map_or(true, |path| path.is_file()))
        .map(|path| path.and_then(|path| Ok((read_json_file(&path)?, path))))
        .collect()
}

fn find_newest_history_manifest(
    project_root: &Path,
    history_root: &Path,
    service: Option<&str>,
    settings_id: Option<&str>,
    requested_path_key: Option<&str>,
) -> Result<Option<(u128, PathBuf)>> {
    let mut candidates = Vec::new();
    for (manifest, path) in history_manifests(history_root)? {
        if service.is_some_and(|service| manifest.service != service) {
            continue;
        }
        let settings_matches = settings_id
            .is_some_and(|settings_id| manifest.settings_id.as_deref() == Some(settings_id));
        let path_matches = requested_path_key.is_some_and(|requested| {
            manifest
                .source_path
                .as_ref()
                .map(|source_path| {
                    path_key(&absolutize_under(project_root, Path::new(source_path)))
                })
                .as_deref()
                == Some(requested)
        });
        if settings_matches || path_matches {
            candidates.push((manifest.created_unix_ms, path));
        }
    }
    Ok(newest_history_manifest(candidates))
}

/// The newest of the manifests a lookup found, each with its stamp: the one
/// with the latest stamp and, of the entries of one push that share it, the
/// one the push wrote last.
fn newest_history_manifest(candidates: Vec<(u128, PathBuf)>) -> Option<(u128, PathBuf)> {
    (candidates.into_iter()).max_by_key(|(created, path)| (*created, history_entry_sequence(path)))
}

/// Where a push put the entry of `manifest_path` among its entries: the
/// number after the stamp in the entry's directory name, which orders the
/// entries of one push that share a stamp.
fn history_entry_sequence(manifest_path: &Path) -> usize {
    (manifest_path.parent().and_then(Path::file_name))
        .and_then(|name| name.to_str()?.split('-').nth(1)?.parse().ok())
        .unwrap_or(0)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EditorRevertManifestExtras {
    property_name: Option<String>,
    property_scope: Option<String>,
    settings_file: Option<PathBuf>,
}

/// One instance as the history holds it.
struct KeptItem {
    history_id: String,
    service: String,
    settings_id: Option<String>,
    source_path: Option<String>,
    store_path: PathBuf,
    /// The store it was in, unless only its script changed.
    settings: Option<SettingsBytecode>,
    /// The one property that changed.
    property: Option<String>,
    source: Option<Vec<u8>>,
}

impl KeptItem {
    fn of_manifest(project_root: &Path, src_root: &Path, manifest_path: &Path) -> Result<Self> {
        let history_root = project_root.join(".renium/editor-history");
        ensure_existing_ancestor_inside(&history_root, manifest_path, "history manifest")?;
        let manifest: EditorRevertManifest = read_json_file(manifest_path)?;
        let extras: EditorRevertManifestExtras = read_json_file(manifest_path)?;
        validate_filesystem_instance_name(&manifest.service, "history service")?;
        let manifest_dir = manifest_path
            .parent()
            .context("Editor revert manifest has no parent directory")?;
        let history_id = manifest_dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if manifest.settings_backup.is_some() && manifest.settings_id.is_none() {
            bail!(
                "History entry {history_id} has a store backup but no settingsId, so it cannot be restored without replacing the whole {} store",
                manifest.service
            );
        }
        let scope = extras.property_scope.as_deref();
        if scope.is_some_and(|scope| !matches!(scope, "property" | "metadata")) {
            bail!("Unsupported history property scope; no files were restored");
        }
        let backup = |name: &Option<String>, what: &str| {
            let path = name.as_ref().map(|name| manifest_dir.join(name));
            let path = path.map(|path| {
                ensure_existing_ancestor_inside(manifest_dir, &path, what)?;
                Ok::<_, anyhow::Error>(path)
            });
            path.transpose()
        };
        let source = backup(&manifest.source_backup, "source backup")?.map(|path| {
            fs::read(&path)
                .with_context(|| format!("Failed to read source backup {}", path.display()))
        });
        let settings = backup(&manifest.settings_backup, "settings backup")?;
        let default_store = service_settings_path(&src_root.join(&manifest.service));
        let store_path = extras.settings_file.map_or_else(
            || default_store.clone(),
            |path| absolutize_under(project_root, &path),
        );
        let roots = source_roots(project_root, src_root)?;
        if !roots.iter().any(|root| store_path.starts_with(root)) && store_path != default_store {
            bail!(
                "History store is outside project sources: {}",
                store_path.display()
            );
        }
        Ok(Self {
            history_id,
            service: manifest.service,
            settings_id: manifest.settings_id,
            source_path: manifest.source_path,
            store_path,
            settings: (settings.as_deref())
                .map(SettingsBytecode::read_file)
                .transpose()?,
            property: extras.property_name,
            source: source.transpose()?,
        })
    }

    fn of_change(
        project_root: &Path,
        settings_id: &str,
        change: String,
        before: sync_history::InstanceBefore,
    ) -> Self {
        let (source_path, source) = before.script.unzip();
        Self {
            history_id: change,
            service: storage::store_service_name(&before.store).unwrap_or_default(),
            settings_id: Some(settings_id.to_string()),
            source_path: source_path.map(|path| path_to_sourcemap_relative(project_root, &path)),
            store_path: project_root.join(before.store),
            settings: Some(before.document),
            property: None,
            source: source.flatten(),
        }
    }
}

pub(crate) fn revert_history_manifest(
    project_root: &Path,
    src_root: &Path,
    manifest_path: &Path,
) -> Result<(Value, Vec<PathBuf>)> {
    let item = KeptItem::of_manifest(project_root, src_root, manifest_path)?;
    restore_kept_item(project_root, src_root, item)
}

fn source_roots(project_root: &Path, src_root: &Path) -> Result<Vec<PathBuf>> {
    let project_path = project_root.join(config::PROJECT_FILE_NAME);
    let loaded = project_path
        .is_file()
        .then(|| config::load_project(Some(&project_path), Some(project_root)))
        .transpose()?;
    let roots = loaded.as_ref().map(config::project_source_roots);
    Ok(roots
        .transpose()?
        .unwrap_or_else(|| vec![src_root.to_path_buf()]))
}

/// Puts `item` back. Its store and its script come in one transaction, as in
/// ordinary edits.
fn restore_kept_item(
    project_root: &Path,
    src_root: &Path,
    item: KeptItem,
) -> Result<(Value, Vec<PathBuf>)> {
    let store_path = item.store_path;
    let source_target = item
        .source_path
        .as_deref()
        .map(|source_path| absolutize_under(project_root, Path::new(source_path)));
    let mut writes = BTreeMap::new();
    let mut removals = Vec::new();
    ensure_existing_ancestor_inside(project_root, &store_path, "history store")?;
    let _lock = acquire_settings_file_lock(&store_path)?;
    let mut resolved_source = source_target.clone();
    let mut output = json!({
        "ok": true,
        "historyId": item.history_id,
        "service": item.service,
        "settingsId": item.settings_id,
        "sourcePath": item.source_path,
    });
    if let (Some(backup), Some(settings_id)) = (&item.settings, item.settings_id.as_deref()) {
        if !store_path.is_file() {
            bail!(
                "The {} store no longer exists at {}",
                item.service,
                store_path.display()
            );
        }
        let current = SettingsBytecode::read_file(&store_path)?;
        let (next, restored) = restore_history_item(
            &current,
            backup,
            settings_id,
            item.property.as_deref(),
            source_target.as_deref().is_some_and(Path::is_file),
        )?;
        let service_dir = storage::source_directory(&store_path);
        let before = build_editor_source_paths_by_index(&current, &item.service, &service_dir);
        let after = collect_source_path_updates(
            &SourcePathsBefore::of_edit((&current, &next), &service_dir, &before)?,
            &next,
            &item.service,
            &service_dir,
            &mut writes,
            &mut removals,
        )?;
        let current_paths = current
            .instances
            .iter()
            .zip(&before)
            .filter_map(|(instance, path)| {
                path.as_ref()
                    .map(|path| (instance.settings_id.as_str(), path))
            })
            .collect::<HashMap<_, _>>();
        let moving_from = next
            .instances
            .iter()
            .zip(&after)
            .filter_map(|(instance, to)| {
                let from = current_paths.get(instance.settings_id.as_str())?;
                (Some(*from) != to.as_ref()).then(|| (case_folded_path_key(from), *from))
            })
            .collect::<HashMap<_, _>>();
        let moving_away = |path: &Path| {
            (moving_from.get(&case_folded_path_key(path)))
                .is_some_and(|from| path_key(from) == path_key(path) || same_file(from, path))
        };
        for destination in writes.keys() {
            if destination.exists() && !moving_away(destination) {
                bail!(
                    "History source destination is occupied: {}",
                    destination.display()
                );
            }
        }
        if let Some(index) = document_instance_index_by_settings_id(&next, settings_id)
            && let Some(path) = after[index].as_ref()
        {
            resolved_source = Some(path.clone());
            if item.source.is_some()
                && path.is_file()
                && current_paths
                    .get(settings_id)
                    .is_none_or(|current| path_key(current) != path_key(path))
                && !moving_away(path)
            {
                bail!("History source destination is occupied: {}", path.display());
            }
        }
        output["store"] = json!(restored.label());
        if restored != HistoryStoreRestore::Unchanged {
            writes.insert(store_path.clone(), encode_settings_bytecode(&next)?);
        }
    } else if source_target.as_ref().is_some_and(|path| !path.exists())
        && let Some(settings_id) = item.settings_id.as_deref()
        && store_path.is_file()
    {
        // The script moved since: it comes back where it is now.
        let store = SettingsBytecode::read_file(&store_path)?;
        resolved_source = script_of(&store, &store_path, settings_id).or(resolved_source);
    }
    if let (Some(source), Some(to)) = (item.source, resolved_source) {
        ensure_existing_ancestor_inside(project_root, &to, "history source")?;
        let roots = source_roots(project_root, src_root)?;
        if !roots.iter().any(|root| to.starts_with(root)) {
            bail!(
                "History source is outside project sources: {}",
                to.display()
            );
        }
        writes.insert(to, source);
    }
    for path in writes.keys().chain(removals.iter()) {
        ensure_existing_ancestor_inside(project_root, path, "history destination")?;
    }
    let folders = FolderSpellings::respell(&writes, &removals, &[]);
    let changed_paths = folders.changed_paths(&writes, &removals);
    folders.apply(&writes, &removals)?;
    output["changedPaths"] = json!(
        changed_paths
            .iter()
            .map(|path| path_to_sourcemap_relative(project_root, path))
            .collect::<Vec<_>>()
    );
    Ok((output, changed_paths))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HistoryStoreRestore {
    Unchanged,
    PropertyRestored,
    InstanceRestored,
    SubtreeReinserted(usize),
    InstanceRemoved,
}

impl HistoryStoreRestore {
    fn label(self) -> String {
        match self {
            Self::Unchanged => "unchanged".to_string(),
            Self::PropertyRestored => "propertyRestored".to_string(),
            Self::InstanceRestored => "instanceRestored".to_string(),
            Self::SubtreeReinserted(count) => format!("reinserted:{count}"),
            Self::InstanceRemoved => "instanceRemoved".to_string(),
        }
    }
}

pub(crate) fn restore_history_item(
    current: &SettingsBytecode,
    backup: &SettingsBytecode,
    settings_id: &str,
    property_name: Option<&str>,
    source_file_exists: bool,
) -> Result<(SettingsBytecode, HistoryStoreRestore)> {
    let mut backup = backup.clone();
    let backup_ids = backup
        .instances
        .iter()
        .map(|instance| instance.settings_id.clone())
        .collect::<Vec<_>>();
    for instance in &mut backup.instances {
        stabilize_record_references(&mut instance.properties, &backup_ids);
        stabilize_record_references(&mut instance.attributes, &backup_ids);
    }
    let backup_index = document_instance_index_by_settings_id(&backup, settings_id);
    let current_index = document_instance_index_by_settings_id(current, settings_id);
    let mut next = current.clone();
    let outcome = match (backup_index, current_index) {
        (None, None) => HistoryStoreRestore::Unchanged,
        (None, Some(index)) => {
            let path = settings_instance_path(current, index);
            if let Some(property) = property_name {
                bail!(
                    "{path} was not in the history backup, so its {property} value cannot be restored"
                );
            }
            if source_file_exists {
                bail!(
                    "This history entry recorded creating {path} and its source file still exists; delete the file to undo the creation, or restore a later entry"
                );
            }
            if current
                .instances
                .iter()
                .any(|instance| instance.parent_index == Some(index))
            {
                bail!(
                    "{path} gained children after this history entry; remove them first so the restore stays limited to this item"
                );
            }
            remove_instances_at_indices(&mut next, &[index], false)?;
            HistoryStoreRestore::InstanceRemoved
        }
        (Some(backup_index), Some(index)) => {
            let recorded = &backup.instances[backup_index];
            let existing = &current.instances[index];
            if recorded.name != existing.name && recorded.class_name != existing.class_name {
                bail!(
                    "{settings_id} now identifies {} ({}) instead of {} ({}); refusing to restore over a different instance",
                    settings_instance_path(current, index),
                    existing.class_name,
                    settings_instance_path(&backup, backup_index),
                    recorded.class_name
                );
            }
            match property_name {
                Some(name) => {
                    restore_instance_property(&mut next, index, &backup, backup_index, name)?;
                }
                None => restore_instance_record(&mut next, index, &backup, backup_index)?,
            }
            if next == *current {
                HistoryStoreRestore::Unchanged
            } else if property_name.is_some() {
                HistoryStoreRestore::PropertyRestored
            } else {
                HistoryStoreRestore::InstanceRestored
            }
        }
        (Some(backup_index), None) => {
            if let Some(property) = property_name {
                bail!(
                    "{} no longer exists in the store; restore its deletion entry before its {property} value",
                    settings_instance_path(&backup, backup_index)
                );
            }
            let count = reinsert_backup_subtree(&mut next, &backup, backup_index)?;
            HistoryStoreRestore::SubtreeReinserted(count)
        }
    };
    Ok((next, outcome))
}

fn restore_instance_parent(
    document: &mut SettingsBytecode,
    index: usize,
    backup: &SettingsBytecode,
    backup_index: usize,
) -> Result<()> {
    let Some(backup_parent) = backup.instances[backup_index].parent_index else {
        if document.instances[index].parent_index.is_some() {
            bail!(
                "{} was the service root in the history backup; refusing to move it back",
                settings_instance_path(document, index)
            );
        }
        return Ok(());
    };
    let parent_id = &backup.instances[backup_parent].settings_id;
    let Some(parent_index) = document_instance_index_by_settings_id(document, parent_id) else {
        bail!(
            "The parent of {} ({}) no longer exists; restore it first",
            settings_instance_path(document, index),
            settings_instance_path(backup, backup_parent)
        );
    };
    if document.instances[index].parent_index != Some(parent_index) {
        set_instance_property(
            document,
            index,
            "Parent",
            Value::String(parent_id.clone()),
            PropertyScope::Metadata,
        )?;
    }
    Ok(())
}

fn restore_instance_record(
    document: &mut SettingsBytecode,
    index: usize,
    backup: &SettingsBytecode,
    backup_index: usize,
) -> Result<()> {
    restore_instance_parent(document, index, backup, backup_index)?;
    let recorded = &backup.instances[backup_index];
    let instance = &mut document.instances[index];
    instance.name.clone_from(&recorded.name);
    instance.class_name.clone_from(&recorded.class_name);
    instance.properties.clone_from(&recorded.properties);
    instance.attributes.clone_from(&recorded.attributes);
    let indices = settings_indices_by_id(document);
    let instance = &mut document.instances[index];
    reindex_reference_indices(&mut instance.properties, &indices);
    reindex_reference_indices(&mut instance.attributes, &indices);
    Ok(())
}

fn restore_instance_property(
    document: &mut SettingsBytecode,
    index: usize,
    backup: &SettingsBytecode,
    backup_index: usize,
    name: &str,
) -> Result<()> {
    let recorded = &backup.instances[backup_index];
    match name {
        "Name" => document.instances[index].name.clone_from(&recorded.name),
        "ClassName" => document.instances[index]
            .class_name
            .clone_from(&recorded.class_name),
        "Parent" => restore_instance_parent(document, index, backup, backup_index)?,
        _ => {
            // The properties panel exposes these logical names; backups contain
            // their saved fields, without applying the live setter conversions.
            let serialized = match name {
                "WorldPivot" | "Origin"
                    if matches!(recorded.class_name.as_str(), "Model" | "Workspace") =>
                {
                    Some("WorldPivotData")
                }
                "Enabled" if matches!(recorded.class_name.as_str(), "Script" | "LocalScript") => {
                    Some("Disabled")
                }
                _ => rbx_reflection_database::get().ok().and_then(|db| {
                    rbx_serialized_property_name_for_logical(db, &recorded.class_name, name)
                }),
            };
            let matches = |key: &str| {
                key.eq_ignore_ascii_case(name)
                    || serialized.is_some_and(|serialized| key.eq_ignore_ascii_case(serialized))
            };
            let mut record = Map::new();
            if let Some((key, value)) = recorded.properties.iter().find(|(key, _)| matches(key)) {
                record.insert(key.clone(), value.clone());
            }
            let indices = settings_indices_by_id(document);
            reindex_reference_indices(&mut record, &indices);
            let properties = &mut document.instances[index].properties;
            properties.retain(|key, _| !matches(key));
            properties.append(&mut record);
        }
    }
    Ok(())
}

fn reinsert_backup_subtree(
    document: &mut SettingsBytecode,
    backup: &SettingsBytecode,
    backup_index: usize,
) -> Result<usize> {
    let children = settings_children_by_parent(backup);
    let mut order = vec![backup_index];
    let mut visited = HashSet::from([backup_index]);
    let mut cursor = 0;
    while cursor < order.len() {
        for child in &children[order[cursor]] {
            if visited.insert(*child) {
                order.push(*child);
            }
        }
        cursor += 1;
    }

    let target_path = settings_instance_path(backup, backup_index);
    let Some(backup_parent) = backup.instances[backup_index].parent_index else {
        bail!("Cannot restore the service root {target_path} from history");
    };
    let parent_id = &backup.instances[backup_parent].settings_id;
    let Some(parent_index) = document_instance_index_by_settings_id(document, parent_id) else {
        bail!(
            "The parent of {target_path} ({}) no longer exists; restore it first",
            settings_instance_path(backup, backup_parent)
        );
    };
    for index in &order {
        let id = &backup.instances[*index].settings_id;
        if let Some(existing) = document_instance_index_by_settings_id(document, id) {
            bail!(
                "{id} already exists in the store as {}; restoring {target_path} would duplicate it",
                settings_instance_path(document, existing)
            );
        }
    }
    let name = &backup.instances[backup_index].name;
    if document
        .instances
        .iter()
        .any(|instance| instance.parent_index == Some(parent_index) && instance.name == *name)
    {
        bail!(
            "An instance named {name} already exists under {}; restoring {target_path} would create a duplicate",
            settings_instance_path(document, parent_index)
        );
    }

    let mut inserted = HashMap::new();
    for index in &order {
        let recorded = &backup.instances[*index];
        let parent = if *index == backup_index {
            parent_index
        } else {
            let backup_parent = recorded
                .parent_index
                .context("history backup descendant has no parent")?;
            *inserted
                .get(&backup_parent)
                .context("history backup descendant was visited before its parent")?
        };
        let added = add_instance(
            document,
            AddInstanceSpec {
                settings_id: Some(recorded.settings_id.clone()),
                name: recorded.name.clone(),
                class_name: recorded.class_name.clone(),
                parent_index: Some(parent),
                properties: recorded.properties.clone(),
                attributes: recorded.attributes.clone(),
            },
        )?;
        inserted.insert(*index, added.index);
    }

    let indices = settings_indices_by_id(document);
    let inserted_indices = inserted.values().copied().collect::<HashSet<_>>();
    for index in &inserted_indices {
        let instance = &mut document.instances[*index];
        reindex_reference_indices(&mut instance.properties, &indices);
        reindex_reference_indices(&mut instance.attributes, &indices);
    }

    // Other instances keep their present reference values. An empty reference
    // does not prove deletion cleared it; it may be a later deliberate edit.
    Ok(order.len())
}

fn settings_indices_by_id(document: &SettingsBytecode) -> HashMap<String, usize> {
    document
        .instances
        .iter()
        .enumerate()
        .map(|(index, instance)| (instance.settings_id.clone(), index))
        .collect()
}

/// Sends the restored files to Studio where asked to, and says otherwise what
/// does.
fn tell_studio(
    output: &mut Value,
    args: EditorRevertArgs,
    project_root: PathBuf,
    changed_paths: Vec<PathBuf>,
) -> Result<()> {
    if !args.apply_studio && !changed_paths.is_empty() {
        output["next"] = json!("rbx ps");
    }
    if let Some(studio) = apply_reverted_paths(args, project_root, &changed_paths)? {
        add_studio_result(output, studio);
    }
    Ok(())
}

/// Has Studio take what the command did to the files at `changed_paths`.
/// It goes the way of a plain push, so what Studio changed there since stays:
/// it is merged, or a conflict.
fn apply_reverted_paths(
    args: EditorRevertArgs,
    project_root: PathBuf,
    changed_paths: &[PathBuf],
) -> Result<Option<Value>> {
    let Some(first) = changed_paths.first().filter(|_| args.apply_studio) else {
        return Ok(None);
    };
    let project = ProjectSourceArgs {
        project_root,
        src_root: args.src_dir,
    };
    let mut push = PushEditorChangesArgs::new(project, args.bridge);
    let edit = SentEdit::of(first, &[]).context(RETRY)?;
    let lost = edit.lost_own_values(&push.project.project_root);
    push.sent_edit = Some(edit.merging());
    push.slow_import = args.slow_import;
    push.yes = true;
    let mut studio = push_editor_changes_result(push).context(RETRY)?;
    if let Some(answer) = studio.as_object_mut().filter(|_| !lost.is_empty()) {
        let names = Vec::from_iter(lost).join(", ");
        let note = format!(
            "Nothing tells whether Studio held other values than the files before the command under {names}; it has those of the files now."
        );
        crate::automation::reconcile::add_note(answer, note);
    }
    Ok(Some(studio))
}

const RETRY: &str =
    "The files are back, but Studio may not have all of it yet; `rbx ps` sends the rest";

fn sanitize_history_component(value: &str) -> String {
    let out = sanitize_ascii_identifier(value);
    if out.is_empty() {
        "item".to_string()
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;

    use serde_json::{Map, Value, json};

    use super::*;
    use crate::settings::bytecode::SettingsBytecodeInstance;
    use crate::system::files::{create_unique_directory, service_settings_path};

    #[test]
    fn the_history_of_a_push_waits_for_a_program_that_reads_it() {
        let root = crate::tests::support::temp_dir("history-held");
        fs::create_dir_all(root.join(".renium")).unwrap();
        let mut history = EditorHistoryTransaction::create(&root).unwrap();
        let entry = history.stage_root.join("entry");
        fs::create_dir(&entry).unwrap();
        fs::write(entry.join("entry.json"), "{}").unwrap();
        let held = fs::File::open(entry.join("entry.json")).unwrap();
        let reader = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            drop(held);
        });
        let published = history.publish();
        reader.join().unwrap();
        history.commit();
        let kept = root.join(".renium/editor-history/entry/entry.json");
        assert!(published.is_ok() && kept.is_file(), "{published:?}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_revert_studio_did_not_take_fails_with_what_the_push_answered() {
        for studio in [
            json!({ "ok": false, "conflicts": ["src/A.luau"], "next": "rbx pl" }),
            json!({ "ok": true, "verified": true }),
        ] {
            let mut output = json!({ "ok": true });
            add_studio_result(&mut output, studio.clone());
            assert_eq!(output, json!({ "ok": studio["ok"], "studio": studio }));
        }
    }

    fn instance(
        settings_id: &str,
        name: &str,
        class_name: &str,
        parent_index: Option<usize>,
        properties: &[(&str, Value)],
    ) -> SettingsBytecodeInstance {
        let mut instance = SettingsBytecodeInstance::new(
            settings_id.to_string(),
            name.to_string(),
            class_name.to_string(),
            parent_index,
        );
        instance.properties = properties
            .iter()
            .map(|(name, value)| ((*name).to_string(), value.clone()))
            .collect::<Map<_, _>>();
        instance
    }

    fn document(instances: Vec<SettingsBytecodeInstance>) -> SettingsBytecode {
        SettingsBytecode {
            version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
            instances,
        }
    }

    fn by_id<'a>(
        document: &'a SettingsBytecode,
        settings_id: &str,
    ) -> &'a SettingsBytecodeInstance {
        document
            .instances
            .iter()
            .find(|instance| instance.settings_id == settings_id)
            .unwrap_or_else(|| panic!("{settings_id} should exist"))
    }

    struct HistoryProject {
        root: PathBuf,
        src_root: PathBuf,
        store: PathBuf,
    }

    impl HistoryProject {
        fn new(current: &SettingsBytecode) -> Self {
            let root = create_unique_directory(&std::env::temp_dir(), "renium-history-test-")
                .expect("temp project");
            let src_root = root.join("src");
            let store = service_settings_path(&src_root.join("Workspace"));
            current.write_file(&store).expect("write current store");
            Self {
                root,
                src_root,
                store,
            }
        }

        fn write_entry(
            &self,
            id: &str,
            backup: Option<&SettingsBytecode>,
            source: Option<(&str, &str)>,
            manifest_extra: &[(&str, Value)],
        ) -> PathBuf {
            let entry_dir = self.root.join(".renium").join("editor-history").join(id);
            fs::create_dir_all(&entry_dir).expect("entry dir");
            let mut manifest = json!({
                "version": 1,
                "createdUnixMs": 1,
                "service": "Workspace",
                "settingsId": "a",
                "pathSegments": ["Workspace", "A"],
                "className": "Script",
            });
            if let Some(backup) = backup {
                backup
                    .write_file(&entry_dir.join("settings.renium"))
                    .expect("write backup");
                manifest["settingsBackup"] = json!("settings.renium");
            }
            if let Some((relative_path, content)) = source {
                fs::write(entry_dir.join("source.luau"), content).expect("write source backup");
                manifest["sourceBackup"] = json!("source.luau");
                manifest["sourcePath"] = json!(relative_path);
            }
            for (key, value) in manifest_extra {
                manifest[*key] = value.clone();
            }
            let manifest_path = entry_dir.join("manifest.json");
            fs::write(
                &manifest_path,
                serde_json::to_string_pretty(&manifest).expect("manifest json"),
            )
            .expect("write manifest");
            manifest_path
        }

        fn read_store(&self) -> SettingsBytecode {
            SettingsBytecode::read_file(&self.store).expect("read store")
        }

        fn leftover_files(&self) -> Vec<String> {
            fs::read_dir(self.store.parent().expect("store parent"))
                .expect("read store dir")
                .map(|entry| {
                    entry
                        .expect("dir entry")
                        .file_name()
                        .to_string_lossy()
                        .into_owned()
                })
                .filter(|name| name.ends_with(".renium-tmp") || name.ends_with(".lock"))
                .collect()
        }
    }

    impl Drop for HistoryProject {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn deleted_script_fixture() -> (SettingsBytecode, SettingsBytecode) {
        let backup = document(vec![
            instance("root", "Workspace", "Workspace", None, &[]),
            instance("a", "A", "Script", Some(0), &[("Disabled", json!(true))]),
            instance("b", "B", "Part", Some(0), &[("Transparency", json!(0.0))]),
        ]);
        let current = document(vec![
            instance("root", "Workspace", "Workspace", None, &[]),
            instance("b", "B", "Part", Some(0), &[("Transparency", json!(0.5))]),
            instance("c", "C", "Folder", Some(0), &[]),
        ]);
        (backup, current)
    }

    #[test]
    fn missing_source_backup_does_not_partially_restore_the_store() {
        let (backup, current) = deleted_script_fixture();
        let project = HistoryProject::new(&current);
        let manifest = project.write_entry(
            "missing-source",
            Some(&backup),
            Some(("src/Workspace/A.server.luau", "return 1")),
            &[],
        );
        fs::remove_file(manifest.parent().unwrap().join("source.luau")).unwrap();
        assert!(revert_history_manifest(&project.root, &project.src_root, &manifest).is_err());
        assert_eq!(
            project.read_store(),
            current,
            "failed restores must not commit their store first"
        );
    }

    #[test]
    fn script_rename_refuses_to_overwrite_an_unrelated_file() {
        let (backup, _) = deleted_script_fixture();
        let mut current = backup.clone();
        current.instances[1].name = "Renamed".into();
        let project = HistoryProject::new(&current);
        let from = project.src_root.join("Workspace/Renamed.server.luau");
        let to = project.src_root.join("Workspace/A.server.luau");
        fs::write(&from, "latest source").unwrap();
        fs::write(&to, "unrelated source").unwrap();
        let manifest = project.write_entry(
            "collision",
            Some(&backup),
            None,
            &[("propertyName", json!("Name"))],
        );
        assert!(revert_history_manifest(&project.root, &project.src_root, &manifest).is_err());
        assert_eq!(project.read_store(), current);
        assert_eq!(fs::read_to_string(from).unwrap(), "latest source");
        assert_eq!(fs::read_to_string(to).unwrap(), "unrelated source");
    }

    #[test]
    fn mounted_history_restores_the_owned_store_and_script_path() {
        let (backup, _) = deleted_script_fixture();
        let mut current = backup.clone();
        current.instances[1].name = "Renamed".into();
        let project = HistoryProject::new(&current);
        let config_path = project.root.join(config::PROJECT_FILE_NAME);
        fs::write(
            &config_path,
            r#"{"name":"history","sourceRoot":"src","tree":{"Workspace":{"$path":"code/server"}}}"#,
        )
        .unwrap();
        fs::create_dir_all(project.root.join("code/server")).unwrap();
        let loaded = config::load_project(Some(&config_path), Some(&project.root)).unwrap();
        let store = service_settings_path(&loaded.root.join("code/server"));
        current.write_file(&store).unwrap();
        fs::write(
            project.root.join("code/server/Renamed.server.luau"),
            "latest source",
        )
        .unwrap();
        let manifest = project.write_entry(
            "mounted",
            Some(&backup),
            None,
            &[
                ("propertyName", json!("Name")),
                ("settingsFile", json!(store)),
            ],
        );
        revert_history_manifest(&project.root, &project.src_root, &manifest).unwrap();
        assert_eq!(
            SettingsBytecode::read_file(&store).unwrap().instances[1].name,
            "A"
        );
        assert_eq!(
            fs::read_to_string(project.root.join("code/server/A.server.luau")).unwrap(),
            "latest source"
        );
        assert!(
            !project
                .root
                .join("code/server/Renamed.server.luau")
                .exists()
        );
        storage::forget(&project.root);
    }

    #[test]
    fn restoring_a_deleted_script_keeps_unrelated_newer_store_edits() {
        let (backup, current) = deleted_script_fixture();
        let project = HistoryProject::new(&current);
        let source_path = project.src_root.join("Workspace").join("A.server.luau");
        let manifest_path = project.write_entry(
            "1-0-Workspace-a",
            Some(&backup),
            Some(("src/Workspace/A.server.luau", "print('restored')\n")),
            &[],
        );

        let (output, changed_paths) =
            revert_history_manifest(&project.root, &project.src_root, &manifest_path)
                .expect("revert succeeds");

        let restored = project.read_store();
        assert_eq!(
            by_id(&restored, "b").properties.get("Transparency"),
            Some(&json!(0.5)),
            "B's newer edit must survive restoring A"
        );
        assert_eq!(
            by_id(&restored, "c").class_name,
            "Folder",
            "C added later must survive"
        );
        let a = by_id(&restored, "a");
        assert_eq!(a.class_name, "Script");
        assert_eq!(a.parent_index, Some(0));
        assert_eq!(a.properties.get("Disabled"), Some(&json!(true)));
        assert_eq!(
            fs::read_to_string(&source_path).expect("source restored"),
            "print('restored')\n"
        );
        assert_eq!(
            changed_paths.into_iter().collect::<HashSet<_>>(),
            HashSet::from([project.store.clone(), source_path])
        );
        assert_eq!(output["ok"], json!(true));
        assert!(
            project.leftover_files().is_empty(),
            "no temp or lock files may remain next to the store: {:?}",
            project.leftover_files()
        );
    }

    fn reference(settings_id: &str, index: usize) -> Value {
        json!({ "_type": "Ref", "instanceIndex": index + 1, "settingsId": settings_id })
    }

    #[test]
    fn reinserting_a_deleted_subtree_remaps_its_references_and_preserves_other_instances() {
        let backup = document(vec![
            instance("root", "Workspace", "Workspace", None, &[]),
            instance(
                "holder",
                "Holder",
                "ObjectValue",
                Some(0),
                &[("Value", reference("a", 2))],
            ),
            instance(
                "a",
                "A",
                "Folder",
                Some(0),
                &[("Link", reference("holder", 1))],
            ),
            instance(
                "child",
                "Child",
                "Script",
                Some(2),
                &[("Owner", reference("a", 2))],
            ),
            instance("b", "B", "Part", Some(0), &[]),
        ]);
        let current = document(vec![
            instance("root", "Workspace", "Workspace", None, &[]),
            instance(
                "holder",
                "Holder",
                "ObjectValue",
                Some(0),
                &[("Value", json!({ "_type": "Ref" }))],
            ),
            instance("b", "B", "Part", Some(0), &[("Anchored", json!(true))]),
            instance("later", "Later", "Part", Some(0), &[]),
        ]);

        let (restored, outcome) =
            restore_history_item(&current, &backup, "a", None, false).expect("restore");

        assert_eq!(outcome, HistoryStoreRestore::SubtreeReinserted(2));
        let a_index = restored
            .instances
            .iter()
            .position(|instance| instance.settings_id == "a")
            .expect("a restored");
        let child = by_id(&restored, "child");
        assert_eq!(child.parent_index, Some(a_index));
        assert_eq!(
            child.properties.get("Owner"),
            Some(&reference("a", a_index))
        );
        assert_eq!(
            by_id(&restored, "a").properties.get("Link"),
            Some(&reference("holder", 1))
        );
        assert_eq!(
            by_id(&restored, "holder").properties.get("Value"),
            Some(&json!({"_type":"Ref"}))
        );
        assert_eq!(
            by_id(&restored, "b").properties.get("Anchored"),
            Some(&json!(true))
        );
        assert_eq!(by_id(&restored, "later").name, "Later");
        assert_eq!(restored.instances.len(), 6);
    }

    #[test]
    fn ambiguous_restores_are_refused_without_touching_the_store() {
        let backup = document(vec![
            instance("root", "Workspace", "Workspace", None, &[]),
            instance("folder", "Folder", "Folder", Some(0), &[]),
            instance("a", "A", "Script", Some(1), &[]),
        ]);

        let parent_gone = document(vec![instance("root", "Workspace", "Workspace", None, &[])]);
        let error = restore_history_item(&parent_gone, &backup, "a", None, false)
            .expect_err("missing parent");
        assert!(error.to_string().contains("no longer exists"), "{error:#}");

        let duplicate_name = document(vec![
            instance("root", "Workspace", "Workspace", None, &[]),
            instance("folder", "Folder", "Folder", Some(0), &[]),
            instance("a2", "A", "Script", Some(1), &[]),
        ]);
        let error = restore_history_item(&duplicate_name, &backup, "a", None, false)
            .expect_err("duplicate name");
        assert!(
            error.to_string().contains("already exists under"),
            "{error:#}"
        );

        let reused_id = document(vec![
            instance("root", "Workspace", "Workspace", None, &[]),
            instance("folder", "Folder", "Folder", Some(0), &[]),
            instance("a", "Lamp", "PointLight", Some(1), &[]),
        ]);
        let error = restore_history_item(&reused_id, &backup, "a", None, false)
            .expect_err("reused settings id");
        assert!(
            error.to_string().contains("different instance"),
            "{error:#}"
        );

        let error = restore_history_item(&parent_gone, &backup, "a", Some("Disabled"), false)
            .expect_err("property restore on a deleted instance");
        assert!(
            error.to_string().contains("restore its deletion entry"),
            "{error:#}"
        );

        let root_only = document(vec![instance("root", "Workspace", "Workspace", None, &[])]);
        let (restored, outcome) = restore_history_item(&root_only, &backup, "missing", None, false)
            .expect("unknown id is a no-op");
        assert_eq!(outcome, HistoryStoreRestore::Unchanged);
        assert_eq!(restored, root_only);
    }

    /// The entries of one push keep the order they were collected in by the
    /// names of their directories as text, and the newest entry of an
    /// instance is the last one written. Entries that share a store each
    /// write it, and undoing an entry from its file does what undoing it from
    /// the shared store does.
    #[test]
    fn the_entries_of_a_push_keep_their_order_and_their_stores() {
        let root = create_unique_directory(&std::env::temp_dir(), "renium-history-order-").unwrap();
        let service = "ServerScriptService";
        let stores = (1..=3)
            .map(|count| {
                let mut instances = vec![instance("root", service, service, None, &[])];
                instances.extend((0..count).map(|at| {
                    let id = format!("editor:{at}");
                    instance(&id, &format!("S{at}"), "Script", Some(0), &[])
                }));
                document(instances)
            })
            .collect::<Vec<_>>();
        let encoded = (stores.iter())
            .map(|store| Arc::new(encode_settings_bytecode(store).unwrap()))
            .collect::<Vec<_>>();
        let id = |at: usize| format!("editor:{}", at % 3);
        let entries = (0..40)
            .map(|at| EditorHistoryEntry {
                service: service.to_string(),
                source_path: Some(PathBuf::from(format!("S{at}.server.luau"))),
                settings_id: Some(id(at)),
                path_segments: vec![service.to_string(), format!("S{}", at % 3)],
                path_ordinals: vec![1, 1],
                class_name: "Script".to_string(),
                source_key: None,
                settings_before: Some(Arc::clone(&encoded[at * 3 / 40])),
            })
            .collect::<Vec<_>>();
        let transaction =
            write_editor_history_entries(&root, &entries, &HashMap::new(), &HashMap::new())
                .unwrap()
                .unwrap();
        let mut dirs = (fs::read_dir(&transaction.stage_root).unwrap())
            .map(|entry| entry.unwrap().path())
            .collect::<Vec<_>>();
        dirs.sort();
        assert_eq!(dirs.len(), entries.len());
        let sequence_widths = (dirs.iter())
            .map(|dir| {
                dir.file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .split('-')
                    .nth(1)
                    .unwrap()
                    .len()
            })
            .collect::<HashSet<_>>();
        assert_eq!(sequence_widths.len(), 1);
        let current = document(vec![instance("root", service, service, None, &[])]);
        for (at, dir) in dirs.iter().enumerate() {
            let manifest = dir.join("manifest.json");
            assert_eq!(history_entry_sequence(&manifest), at);
            let manifest = read_json_file::<EditorRevertManifest>(&manifest).unwrap();
            assert_eq!(manifest.settings_id, Some(id(at)));
            let backup = SettingsBytecode::read_file(&dir.join("settings.renium")).unwrap();
            assert_eq!(
                restore_history_item(&current, &backup, &id(at), None, false).unwrap(),
                restore_history_item(&current, &stores[at * 3 / 40], &id(at), None, false).unwrap(),
            );
        }
        let newest = |settings_id: &str| {
            let path = find_newest_history_manifest(
                &root,
                &transaction.stage_root,
                Some(service),
                Some(settings_id),
                None,
            );
            path.unwrap().unwrap().1
        };
        for at in 37..40 {
            assert_eq!(history_entry_sequence(&newest(id(at).as_str())), at);
        }
        drop(transaction);
        let _ = fs::remove_dir_all(&root);
    }

    /// The newest of entries that share a stamp is the one its push wrote
    /// last, in whichever order a lookup finds them, also in the names entries
    /// had before their sequences were padded: as text, `-10-` comes before
    /// `-9-`.
    #[test]
    fn the_newest_of_entries_that_share_a_stamp_is_the_last_written() {
        let entry = |sequence: usize| {
            let dir = format!("1700000000000-{sequence}-Workspace-editor_old");
            (1_700_000_000_000, Path::new(&dir).join("manifest.json"))
        };
        for sequences in [[9, 10], [10, 9]] {
            let newest = newest_history_manifest(sequences.map(entry).to_vec()).unwrap();
            assert_eq!(history_entry_sequence(&newest.1), 10);
        }
    }

    #[test]
    fn missing_store_is_refused_instead_of_recreated_from_the_backup() {
        let (backup, current) = deleted_script_fixture();
        let project = HistoryProject::new(&current);
        let manifest_path = project.write_entry("1-0-Workspace-a", Some(&backup), None, &[]);
        fs::remove_file(&project.store).expect("remove store");

        let error = revert_history_manifest(&project.root, &project.src_root, &manifest_path)
            .expect_err("missing store must be refused");

        assert!(error.to_string().contains("no longer exists"), "{error:#}");
        assert!(!project.store.exists());
    }

    /// Undoing a rename in another letter case moves the file back under its
    /// old spelling, also where the file system takes both for one file. The
    /// letter is outside ASCII: `path_key` folds ASCII on Windows, and only a
    /// name it keeps apart has the disk asked whether the two are one file. A
    /// file system that keeps case apart finds the old spelling free and asks
    /// nothing.
    #[test]
    fn restoring_a_script_name_in_another_case_moves_its_file() {
        let (mut backup, _) = deleted_script_fixture();
        backup.instances[1].name = "Ä".into();
        let mut current = backup.clone();
        current.instances[1].name = "ä".into();
        let project = HistoryProject::new(&current);
        let folder = project.src_root.join("Workspace");
        fs::write(folder.join("ä.server.luau"), "return 'latest source'").unwrap();
        let manifest = project.write_entry(
            "case",
            Some(&backup),
            None,
            &[("propertyName", json!("Name"))],
        );
        revert_history_manifest(&project.root, &project.src_root, &manifest).unwrap();
        let names = (fs::read_dir(&folder).unwrap())
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".luau"))
            .collect::<Vec<_>>();
        assert_eq!(names, ["Ä.server.luau"]);
        assert_eq!(
            fs::read_to_string(folder.join("Ä.server.luau")).unwrap(),
            "return 'latest source'"
        );
    }

    #[test]
    fn property_entry_restores_only_that_property() {
        let backup = document(vec![
            instance("root", "Workspace", "Workspace", None, &[]),
            instance(
                "a",
                "A",
                "Part",
                Some(0),
                &[("Transparency", json!(0.0)), ("Anchored", json!(false))],
            ),
        ]);
        let current = document(vec![
            instance("root", "Workspace", "Workspace", None, &[]),
            instance(
                "a",
                "A",
                "Part",
                Some(0),
                &[
                    ("Transparency", json!(0.75)),
                    ("Anchored", json!(true)),
                    ("CanCollide", json!(false)),
                ],
            ),
        ]);

        let (restored, outcome) =
            restore_history_item(&current, &backup, "a", Some("Transparency"), false)
                .expect("restore");

        assert_eq!(outcome, HistoryStoreRestore::PropertyRestored);
        let a = by_id(&restored, "a");
        assert_eq!(a.properties.get("Transparency"), Some(&json!(0.0)));
        assert_eq!(a.properties.get("Anchored"), Some(&json!(true)));
        assert_eq!(a.properties.get("CanCollide"), Some(&json!(false)));

        let (restored, outcome) =
            restore_history_item(&current, &backup, "a", Some("CanCollide"), false)
                .expect("restore removes a property that was absent before");
        assert_eq!(outcome, HistoryStoreRestore::PropertyRestored);
        assert_eq!(by_id(&restored, "a").properties.get("CanCollide"), None);

        let (restored, outcome) =
            restore_history_item(&current, &backup, "a", Some("Name"), false).expect("restore");
        assert_eq!(outcome, HistoryStoreRestore::Unchanged);
        assert_eq!(restored, current);
    }

    #[test]
    fn whole_item_restore_keeps_children_added_later() {
        let backup = document(vec![
            instance("root", "Workspace", "Workspace", None, &[]),
            instance(
                "a",
                "A",
                "Script",
                Some(0),
                &[("RunContext", json!("Server"))],
            ),
            instance("b", "B", "Part", Some(0), &[]),
        ]);
        let current = document(vec![
            instance("root", "Workspace", "Workspace", None, &[]),
            instance("a", "A", "Folder", Some(0), &[]),
            instance("b", "B", "Part", Some(0), &[("Anchored", json!(true))]),
            instance("inner", "Inner", "ModuleScript", Some(1), &[]),
        ]);

        let (restored, outcome) =
            restore_history_item(&current, &backup, "a", None, false).expect("restore");

        assert_eq!(outcome, HistoryStoreRestore::InstanceRestored);
        assert_eq!(by_id(&restored, "a").class_name, "Script");
        assert_eq!(
            by_id(&restored, "a").properties.get("RunContext"),
            Some(&json!("Server"))
        );
        assert_eq!(by_id(&restored, "inner").parent_index, Some(1));
        assert_eq!(
            by_id(&restored, "b").properties.get("Anchored"),
            Some(&json!(true))
        );
    }

    #[test]
    fn created_entry_removes_the_instance_only_when_it_is_safe() {
        let backup = document(vec![
            instance("root", "Workspace", "Workspace", None, &[]),
            instance("b", "B", "Part", Some(0), &[]),
        ]);
        let current = document(vec![
            instance("root", "Workspace", "Workspace", None, &[]),
            instance("b", "B", "Part", Some(0), &[("Anchored", json!(true))]),
            instance("a", "A", "Script", Some(0), &[]),
        ]);

        let (restored, outcome) =
            restore_history_item(&current, &backup, "a", None, false).expect("restore");
        assert_eq!(outcome, HistoryStoreRestore::InstanceRemoved);
        assert!(
            restored
                .instances
                .iter()
                .all(|instance| instance.settings_id != "a")
        );
        assert_eq!(
            by_id(&restored, "b").properties.get("Anchored"),
            Some(&json!(true))
        );

        let error = restore_history_item(&current, &backup, "a", None, true)
            .expect_err("existing source file must be refused");
        assert!(
            error.to_string().contains("source file still exists"),
            "{error:#}"
        );

        let mut with_child = current.clone();
        with_child
            .instances
            .push(instance("child", "Child", "Folder", Some(2), &[]));
        let error = restore_history_item(&with_child, &backup, "a", None, false)
            .expect_err("children added later must be refused");
        assert!(error.to_string().contains("gained children"), "{error:#}");

        let error = restore_history_item(&current, &backup, "a", Some("Anchored"), false)
            .expect_err("property restore needs the instance in the backup");
        assert!(
            error.to_string().contains("was not in the history backup"),
            "{error:#}"
        );
    }

    #[test]
    fn restoring_a_property_resolves_its_serialized_name() {
        let (mut backup, _) = deleted_script_fixture();
        backup.instances[1].class_name = "Model".into();
        let initial = json!({"_type":"CFrame", "components":[1,2,3,1,0,0,0,1,0,0,0,1]});
        let changed = json!({"_type":"CFrame", "components":[4,5,6,1,0,0,0,1,0,0,0,1]});
        backup.instances[1]
            .properties
            .insert("WorldPivotData".into(), initial.clone());
        let mut current = backup.clone();
        current.instances[1]
            .properties
            .insert("WorldPivotData".into(), changed);
        let (restored, _) =
            restore_history_item(&current, &backup, "a", Some("WorldPivot"), false).unwrap();
        assert_eq!(by_id(&restored, "a").properties["WorldPivotData"], initial);
    }

    #[test]
    fn restoring_enabled_uses_the_saved_disabled_field() {
        let (backup, _) = deleted_script_fixture();
        let mut current = backup.clone();
        current.instances[1]
            .properties
            .insert("Disabled".into(), json!(false));
        let (restored, _) =
            restore_history_item(&current, &backup, "a", Some("Enabled"), false).unwrap();
        assert_eq!(by_id(&restored, "a").properties["Disabled"], json!(true));
    }
}
