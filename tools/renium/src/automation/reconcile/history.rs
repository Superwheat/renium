use super::*;

use crate::app::timing::current_millis;
use crate::project::sourcemap::generate_project_sourcemap_at;

/// File-backed undo for a sync, independent of Studio's change-history service.
/// The pre-state comes from reconciliation's existing capture; never recapture it.
pub(crate) struct SyncHistory {
    directory: PathBuf,
    record: SyncHistoryRecord,
    mutation_started: Option<Arc<std::sync::atomic::AtomicBool>>,
}

/// Undo data for project files a Studio export replaced: the backups the
/// publish kept are the state before, the project as published the state
/// after. A pull that changed nothing leaves no entry.
pub(crate) fn record_published_files(
    root: &Path,
    source: &Path,
    published: &crate::snapshot::export::PublishedProjectChanges,
) -> Result<Option<String>> {
    Ok(record_published_files_with_snapshot(root, source, published)?.0)
}

#[cfg(any(windows, target_os = "macos"))]
type RecordedPullResult = (Option<String>, Option<ProjectSnapshot>);

#[cfg(not(any(windows, target_os = "macos")))]
type RecordedPullResult = (Option<String>, Option<()>);

pub(crate) fn record_published_files_with_snapshot(
    root: &Path,
    source: &Path,
    published: &crate::snapshot::export::PublishedProjectChanges,
) -> Result<RecordedPullResult> {
    let Some(backups) = published.previous.as_ref() else {
        return Ok((None, None));
    };
    let scopes = published
        .changed_roots
        .iter()
        .filter(|path| !derived_project_path(path))
        .cloned()
        .collect::<HashSet<_>>();
    if scopes.is_empty() {
        return Ok((None, None));
    }
    let roots = scopes.iter().cloned().collect::<Vec<_>>();
    let before = capture_snapshot(backups.root(), &roots)?;
    let after = capture_snapshot(root, &roots)?;
    ensure_published_state(published, &after)?;
    let mut history = SyncHistory::begin(root, source, &before, &scopes)?;
    history.record.operation = "pull".into();
    let id = history.commit(&after, &ProjectSnapshot::default())?;
    #[cfg(any(windows, target_os = "macos"))]
    {
        let covered = ScopeSet::new(&roots);
        let covers_all = published
            .publish_paths
            .iter()
            .filter(|path| !derived_project_path(path))
            .all(|path| covered.contains(path));
        Ok((Some(id), covers_all.then_some(after)))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Ok((Some(id), None))
    }
}

/// The after-state the entry blesses must be what the publish wrote. A save
/// that landed in between is the editor's newer work; an entry built on it
/// would let the undo replace that work with the backup.
pub(crate) fn ensure_published_state(
    published: &crate::snapshot::export::PublishedProjectChanges,
    after: &ProjectSnapshot,
) -> Result<()> {
    use crate::snapshot::export::PublishEntryState;
    let items: Vec<_> = published
        .expected
        .iter()
        .filter(|(path, _)| !derived_project_path(path))
        .collect();
    items.par_iter().try_for_each(|(path, expected)| {
        let matches = match (expected, after.entries.get(*path)) {
            (None, None) => true,
            (Some(PublishEntryState::Directory), Some(SnapshotEntry::Directory)) => true,
            (Some(PublishEntryState::File { sha256, .. }), Some(SnapshotEntry::File(bytes))) => {
                *sha256 == format!("{:x}", Sha256::digest(bytes))
            }
            (Some(PublishEntryState::Symlink(_)), Some(SnapshotEntry::Symlink { .. })) => true,
            _ => false,
        };
        if !matches {
            bail!(
                "{} changed after the pull wrote it; no undo entry covers the newer content",
                path.display()
            );
        }
        Ok(())
    })
}

#[derive(Serialize, Deserialize)]
struct SyncHistoryRecord {
    version: u8,
    committed_at: u64,
    source: PathBuf,
    scopes: Vec<PathBuf>,
    before: StoredSnapshot,
    expected: Option<[u8; 32]>,
    reverted: bool,
    #[serde(default)]
    separate_stores: bool,
    #[serde(default)]
    operation: String,
}

impl SyncHistory {
    pub(super) fn begin_push(
        root: &Path,
        source: &Path,
        before: &ProjectSnapshot,
        paths: &HashSet<PathBuf>,
        args: &mut PushEditorChangesArgs,
    ) -> Result<Self> {
        let mut history = Self::begin(root, source, before, paths)?;
        let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        history.record.operation = "push".into();
        history.mutation_started = Some(Arc::clone(&started));
        args.mutation_started = Some(started);
        Ok(history)
    }

    pub(super) fn discard_uncommitted(&self) -> Result<()> {
        anyhow::ensure!(
            self.record.committed_at == 0,
            "Cannot discard committed sync history"
        );
        fs::remove_dir_all(&self.directory).with_context(|| {
            format!(
                "Could not remove uncommitted history {}",
                self.directory.display()
            )
        })
    }
    pub(super) fn id(&self) -> Result<String> {
        Ok(self
            .directory
            .file_name()
            .context("History has no ID")?
            .to_string_lossy()
            .into_owned())
    }
    #[cfg(any(windows, target_os = "macos"))]
    pub(super) fn open(directory: PathBuf) -> Result<Self> {
        let record = rmp_serde::from_slice(&fs::read(directory.join("sync.rmp"))?)?;
        Ok(Self {
            directory,
            record,
            mutation_started: None,
        })
    }

    pub(crate) fn begin(
        root: &Path,
        source: &Path,
        before: &ProjectSnapshot,
        paths: &HashSet<PathBuf>,
    ) -> Result<Self> {
        let _span = crate::app::profile::span("sync history begin");
        let source = absolutize_under(root, source)
            .strip_prefix(root)?
            .to_path_buf();
        let mut scopes = Vec::<PathBuf>::new();
        for path in paths.iter().collect::<BTreeSet<_>>() {
            if !derived_project_path(path)
                && scopes.last().is_none_or(|scope| !path.starts_with(scope))
            {
                scopes.push(path.clone());
            }
        }
        validate_paths(root, &scopes)?;
        let directory = create_unique_directory(
            &root.join(".renium/editor-history/sync"),
            &format!("{}-", current_millis()),
        )?;
        let mut cleanup = OnDrop::new(|| {
            let _ = fs::remove_dir_all(&directory);
        });
        let before = StoredSnapshot::write_at(
            &directory.join("packs"),
            before
                .entries
                .iter()
                .filter(|(path, _)| selected(path, &scopes)),
        )?;
        let history = Self {
            directory: directory.clone(),
            mutation_started: None,
            record: SyncHistoryRecord {
                version: 1,
                committed_at: 0,
                source,
                scopes,
                before,
                expected: None,
                reverted: false,
                separate_stores: true,
                operation: "sync".into(),
            },
        };
        history.save()?;
        cleanup.disarm();
        Ok(history)
    }

    pub(crate) fn commit(
        &mut self,
        after: &ProjectSnapshot,
        generated: &ProjectSnapshot,
    ) -> Result<String> {
        let _span = crate::app::profile::span("sync history commit");
        // A verified native import can settle generated file state after the
        // Studio commit. Refresh its expected state without adding another undo.
        self.record.expected = Some(snapshot_digest(after, generated, &self.record.scopes));
        self.record.committed_at = u64::try_from(
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)?
                .as_nanos(),
        )?;
        self.save().with_context(|| format!(
            "Studio changes were applied, but undo history could not be finalized; recovery data remains in {}",
            self.directory.display(),
        ))?;
        self.id()
    }

    fn save(&self) -> Result<()> {
        atomic_write_file(
            &self.directory.join("sync.rmp"),
            &rmp_serde::to_vec(&self.record)?,
        )
    }
}

impl Drop for SyncHistory {
    fn drop(&mut self) {
        if self.record.committed_at == 0
            && self
                .mutation_started
                .as_ref()
                .is_some_and(|started| !started.load(std::sync::atomic::Ordering::Acquire))
            && let Err(error) = self.discard_uncommitted()
        {
            log_global(2, format_args!("[renium] {error:#}"));
        }
    }
}

fn selected(path: &Path, scopes: &[PathBuf]) -> bool {
    scopes
        .partition_point(|scope| scope.as_path() <= path)
        .checked_sub(1)
        .is_some_and(|index| path.starts_with(&scopes[index]))
}

fn snapshot_digest(
    snapshot: &ProjectSnapshot,
    generated: &ProjectSnapshot,
    scopes: &[PathBuf],
) -> [u8; 32] {
    // Hash borrowed file bytes directly, not a second encoded/copy of the place.
    let mut entries = snapshot
        .entries
        .iter()
        .filter(|(path, _)| selected(path, scopes))
        .collect::<BTreeMap<_, _>>();
    entries.extend(
        generated
            .entries
            .iter()
            .filter(|(path, _)| selected(path, scopes)),
    );
    let mut hash = Sha256::new();
    let mut bytes = |value: &[u8]| {
        hash.update((value.len() as u64).to_le_bytes());
        hash.update(value);
    };
    for (path, entry) in entries {
        bytes(&(path.components().count() as u64).to_le_bytes());
        for component in path.components() {
            bytes(component.as_os_str().to_string_lossy().as_bytes());
        }
        match entry {
            SnapshotEntry::Directory => bytes(b"directory"),
            SnapshotEntry::File(value) => {
                bytes(b"file");
                bytes(value);
            }
            SnapshotEntry::Symlink { target, directory } => {
                bytes(if *directory {
                    b"directory-link"
                } else {
                    b"file-link"
                });
                bytes(target.to_string_lossy().as_bytes());
            }
        }
    }
    hash.finalize().into()
}

fn validate_paths(root: &Path, paths: &[PathBuf]) -> Result<()> {
    for path in paths {
        if path.as_os_str().is_empty()
            || derived_project_path(path)
            || path
                .components()
                .any(|component| !matches!(component, Component::Normal(_)))
        {
            bail!("Invalid sync history path: {}", path.display());
        }
        // A saved symlink itself can be restored; never traverse an ancestor link.
        let mut ancestor = root.to_path_buf();
        for part in path.components().take(path.components().count() - 1) {
            ancestor.push(part);
            match fs::symlink_metadata(&ancestor) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    bail!(
                        "Sync history path crosses a symbolic link: {}",
                        ancestor.display()
                    );
                }
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
                _ => {}
            }
        }
    }
    Ok(())
}

#[derive(Debug)]
pub(crate) struct RevertedSync {
    pub(crate) id: String,
    pub(crate) paths: Vec<PathBuf>,
}

/// Every committed sync entry under the project, newest first.
fn committed_sync_entries(root: &Path) -> Result<Vec<(PathBuf, SyncHistoryRecord)>> {
    let history_root = root.join(".renium/editor-history/sync");
    let entries = match fs::read_dir(&history_root) {
        Ok(entries) => entries.collect::<std::result::Result<Vec<_>, _>>()?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Failed to read {}", history_root.display()));
        }
    };
    let mut records = Vec::new();
    for entry in entries {
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let record_path = entry.path().join("sync.rmp");
        if !record_path.is_file() {
            continue;
        }
        let record: SyncHistoryRecord = rmp_serde::from_slice(&fs::read(record_path)?)?;
        if record.expected.is_some() {
            records.push((entry.path(), record));
        }
    }
    records.sort_by_key(|(_, record)| std::cmp::Reverse(record.committed_at));
    Ok(records)
}

fn sync_entry_directory(root: &Path, source: &Path, id: &str) -> Result<PathBuf> {
    let history_root = root.join(".renium/editor-history/sync");
    if id == "latest" {
        if !history_root.is_dir() {
            bail!("No sync history found");
        }
        let source = absolutize_under(root, source)
            .strip_prefix(root)?
            .to_path_buf();
        return committed_sync_entries(root)?
            .into_iter()
            .find(|(_, record)| record.source == source && !record.reverted)
            .map(|(directory, _)| directory)
            .context("No completed sync history found for this source root");
    }
    if id.is_empty()
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        bail!("Invalid sync history ID");
    }
    Ok(history_root.join(id))
}

/// One project file as a sync entry saved it before that sync.
#[derive(Debug)]
pub(crate) struct SyncEntryFile {
    pub(crate) id: String,
    pub(crate) path: PathBuf,
    pub(crate) bytes: Vec<u8>,
}

fn sync_entry_file_bytes(
    root: &Path,
    directory: &Path,
    record: &SyncHistoryRecord,
    relative: &Path,
) -> Result<Option<Vec<u8>>> {
    if !record.before.contains(relative) {
        return Ok(None);
    }
    validate_paths(root, &[relative.to_path_buf()])?;
    let before = record
        .before
        .load_at(&directory.join("packs"), |path| path == relative)?;
    match before.entries.get(relative) {
        Some(SnapshotEntry::File(bytes)) => Ok(Some(bytes.clone())),
        Some(_) => bail!(
            "{} is a directory or link in sync history entry {}",
            relative.display(),
            directory.file_name().unwrap_or_default().to_string_lossy()
        ),
        None => Ok(None),
    }
}

fn entry_id(directory: &Path) -> String {
    directory
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// The saved content of `relative` (project-relative) in the sync entry `id`
/// (`latest` picks the newest completed entry for `source`).
pub(crate) fn sync_entry_file(
    root: &Path,
    source: &Path,
    id: &str,
    relative: &Path,
) -> Result<SyncEntryFile> {
    let directory = sync_entry_directory(root, source, id)?;
    let record: SyncHistoryRecord = rmp_serde::from_slice(
        &fs::read(directory.join("sync.rmp"))
            .with_context(|| format!("No sync history entry {id}"))?,
    )?;
    if record.version != 1 {
        bail!("Sync history is unsupported");
    }
    let bytes = sync_entry_file_bytes(root, &directory, &record, relative)?.with_context(|| {
        format!(
            "Sync history entry {} does not hold {}",
            entry_id(&directory),
            relative.display()
        )
    })?;
    Ok(SyncEntryFile {
        id: entry_id(&directory),
        path: relative.to_path_buf(),
        bytes,
    })
}

/// The newest completed sync entry that saved `relative`, from any source
/// root, with the content it held before that sync.
pub(crate) fn newest_sync_entry_holding(
    root: &Path,
    relative: &Path,
) -> Result<Option<SyncEntryFile>> {
    for (directory, record) in committed_sync_entries(root)? {
        if record.version != 1 {
            continue;
        }
        if let Some(bytes) = sync_entry_file_bytes(root, &directory, &record, relative)? {
            return Ok(Some(SyncEntryFile {
                id: entry_id(&directory),
                path: relative.to_path_buf(),
                bytes,
            }));
        }
    }
    Ok(None)
}

/// Writes one file back as its sync entry saved it, and gives the entry that
/// holds what stood there: `rbx rev --sync` of that undoes this.
pub(crate) fn restore_file(root: &Path, source: &Path, file: &SyncEntryFile) -> Result<String> {
    let scopes = vec![file.path.clone()];
    let before = capture_snapshot(root, &scopes)?;
    let mut history = SyncHistory::begin(root, source, &before, &scopes.iter().cloned().collect())?;
    history.record.operation = "restore".into();
    let target = root.join(&file.path);
    if let Some(folder) = target.parent() {
        fs::create_dir_all(folder)?;
    }
    atomic_write_file(&target, &file.bytes)?;
    history.commit(
        &capture_snapshot(root, &scopes)?,
        &ProjectSnapshot::default(),
    )
}

pub(crate) fn revert_sync(root: &Path, source: &Path, id: &str) -> Result<RevertedSync> {
    let directory = sync_entry_directory(root, source, id)?;
    let record_path = directory.join("sync.rmp");
    if !record_path.is_file() {
        bail!(
            "No sync history entry {id}; pass the historyId a push printed, or `latest` for the most recent sync"
        );
    }
    let history = SyncHistory {
        record: rmp_serde::from_slice(&fs::read(&record_path)?)?,
        mutation_started: None,
        directory,
    };
    let id = entry_id(&history.directory);
    let resolved = absolutize_under(root, source);
    let stage = ExportProjectStage::create(root, resolved.strip_prefix(root)?, &sync_services())?;
    let scopes = stage_undo(root, source, &stage, &history)?;
    finish_undo(root, stage, vec![history])?;
    Ok(RevertedSync {
        id,
        paths: scopes.into_iter().map(|path| root.join(path)).collect(),
    })
}

fn history_range(
    root: &Path,
    relative: &Path,
    id: Option<&str>,
) -> Result<Vec<(PathBuf, SyncHistoryRecord)>> {
    let mut records = committed_sync_entries(root)?;
    records.retain(|(_, r)| r.source == relative && (id.is_none() || !r.reverted));
    if let Some(id) = id {
        let at = records
            .iter()
            .position(|(dir, _)| id == "latest" || entry_id(dir) == id)
            .context("No unreverted entry here. Run `rbx rev --list`")?;
        records.truncate(at + 1);
    }
    Ok(records)
}

pub(crate) fn history_command(
    root: &Path,
    source: &Path,
    id: Option<&str>,
    apply: bool,
    limit: usize,
) -> Result<Value> {
    let resolved = absolutize_under(root, source);
    let relative = resolved.strip_prefix(root)?;
    let mut records = history_range(root, relative, id)?;
    let total = records.len();
    if id.is_none() {
        records.truncate(limit);
    }
    let mut chain = Vec::new();
    let mut rows = Vec::new();
    for (directory, record) in records {
        let scripts = record
            .before
            .script_paths()
            .into_iter()
            .chain(record.scopes.iter().filter(|p| is_source_path(p)))
            .collect::<BTreeSet<_>>();
        let services = record
            .scopes
            .iter()
            .filter_map(|path| {
                path.strip_prefix(relative)
                    .ok()
                    .and_then(|p| p.iter().next()?.to_str().map(str::to_string))
                    .or_else(|| {
                        crate::project::storage::service_for_store(&resolved, &root.join(path))
                    })
            })
            .collect::<BTreeSet<_>>();
        let mut row = json!({"id":entry_id(&directory),"time":crate::app::report::utc_stamp(std::time::UNIX_EPOCH + std::time::Duration::from_nanos(record.committed_at)),"operation":if record.operation.is_empty(){"sync"}else{&record.operation},"scopes":record.scopes,"services":services,"scripts":scripts,"reverted":record.reverted});
        if id.is_some() {
            let snapshot = record
                .before
                .load_at(&directory.join("packs"), |p| !is_source_path(p))?;
            row["instancesBefore"] = json!(
                snapshot
                    .entries
                    .values()
                    .filter_map(|entry| {
                        let SnapshotEntry::File(bytes) = entry else {
                            return None;
                        };
                        decode_settings_bytecode(bytes)
                            .ok()
                            .map(|d| d.instances.len())
                    })
                    .sum::<usize>()
            );
        }
        rows.push(row);
        chain.push(SyncHistory {
            directory,
            record,
            mutation_started: None,
        });
    }
    let mut output = json!({"ok":true,"entries":rows,"applied":false});
    if let Some(id) = id {
        let preview = chain.last().unwrap().directory.join("preview.rmp");
        let signature =
            |dir: &Path, record: &SyncHistoryRecord| (entry_id(dir), record.committed_at);
        let selected = chain
            .iter()
            .map(|h| signature(&h.directory, &h.record))
            .collect::<Vec<_>>();
        let encoded = rmp_serde::to_vec(&selected)?;
        if apply && fs::read(&preview).ok().as_ref() != Some(&encoded) {
            output["ok"] = json!(false);
            output["reason"] = json!("No matching preview for this chain. No files were changed.");
            output["next"] = json!(format!("rbx rev --preview {id}"));
            return Ok(output);
        }
        let stage = ExportProjectStage::create(root, relative, &sync_services())?;
        for entry in &chain {
            if let Err(error) = stage_undo(root, source, &stage, entry) {
                let blocked = entry_id(&entry.directory);
                if apply {
                    bail!("Cannot undo {blocked}: {error:#}. Run `rbx rev --preview {id}`");
                }
                output["ok"] = json!(false);
                output["blockedBy"] = json!(blocked);
                output["reason"] = json!(format!("{error:#}"));
                return Ok(output);
            }
        }
        if apply {
            let latest = history_range(root, relative, Some(id))?
                .iter()
                .map(|(dir, record)| signature(dir, record))
                .collect::<Vec<_>>();
            if latest != selected {
                output["ok"] = json!(false);
                output["reason"] =
                    json!("History changed during the check. No files were changed.");
                output["entries"] = json!(
                    latest
                        .iter()
                        .map(|(id, _)| json!({"id":id}))
                        .collect::<Vec<_>>()
                );
                output["next"] = json!(format!("rbx rev --preview {id}"));
                return Ok(output);
            }
            finish_undo(root, stage, chain)?;
            output["applied"] = json!(true);
        } else {
            atomic_write_file(&preview, &encoded)?;
        }
    } else {
        output["total"] = json!(total);
        if total > limit {
            output["next"] = json!(format!("rbx rev --list --limit {total}"));
        }
    }
    Ok(output)
}

fn stage_undo(
    root: &Path,
    source: &Path,
    stage: &ExportProjectStage,
    history: &SyncHistory,
) -> Result<Vec<PathBuf>> {
    if history.record.version != 1 || history.record.reverted {
        bail!("Sync history is unsupported or already reverted");
    }
    if absolutize_under(root, source).strip_prefix(root)? != history.record.source {
        bail!("Sync history belongs to a different source root");
    }
    let expected = history
        .record
        .expected
        .context("Sync outcome is unconfirmed; its recovery snapshot has been retained")?;
    validate_paths(root, &history.record.scopes)?;
    let mut before = history
        .record
        .before
        .load_at(&history.directory.join("packs"), |_| true)?;
    validate_paths(root, &before.entries.keys().cloned().collect::<Vec<_>>())?;
    if before
        .entries
        .keys()
        .any(|path| !selected(path, &history.record.scopes))
    {
        bail!("Sync history contains data outside its recorded scopes");
    }
    // Verify older undo records using their original path spelling, then restore
    // their bytes into the migrated layout. Never weaken the newer-edit guard.
    let mut scopes = history.record.scopes.clone();
    let mut migrated = BTreeMap::new();
    if !history.record.separate_stores {
        for (old, new) in crate::project::storage::legacy_store_paths(root)?
            .into_iter()
            .chain(before.entries.keys().filter_map(|old| {
                crate::project::storage::relocated_legacy_path(root, old)
                    .map(|new| (old.clone(), new))
            }))
        {
            if selected(&old, &history.record.scopes) {
                migrated.insert(old, new);
            }
        }
        scopes = scopes
            .into_iter()
            .map(|path| migrated.get(&path).cloned().unwrap_or(path))
            .collect();
        scopes.extend(migrated.values().cloned());
        scopes.sort();
        scopes.dedup();
    }
    validate_paths(root, &scopes)?;
    if scopes.iter().any(|path| {
        !stage
            .publish_paths()
            .iter()
            .any(|scope| path.starts_with(scope))
    }) {
        bail!("Project layout changed; sync history no longer belongs to the configured sources");
    }
    stage.wait_for_copy()?;
    let mut current = capture_snapshot(&stage.project_root, &scopes)?;
    for (old, new) in &migrated {
        if let Some(entry) = current.entries.remove(new)
            && current.entries.insert(old.clone(), entry).is_some()
        {
            bail!("Both legacy and migrated store paths exist; resolve them before undo");
        }
    }
    if snapshot_digest(
        &current,
        &ProjectSnapshot::default(),
        &history.record.scopes,
    ) != expected
    {
        bail!("Affected project files changed after this sync; undo would overwrite newer edits");
    }
    for (old, new) in migrated {
        if let Some(entry) = before.entries.remove(&old)
            && before.entries.insert(new, entry).is_some()
        {
            bail!("Sync history contains conflicting legacy and migrated stores");
        }
    }
    for path in &scopes {
        remove_path(&stage.project_root.join(path))?;
    }
    apply_snapshot_paths(
        &stage.project_root,
        &before.entries.keys().cloned().collect(),
        &before,
    )?;
    Ok(scopes)
}

fn finish_undo(root: &Path, stage: ExportProjectStage, mut chain: Vec<SyncHistory>) -> Result<()> {
    generate_project_sourcemap_at(
        &stage.project_root,
        &stage.project_root.join(&chain[0].record.source),
    )?;
    stage.publish(root, false)?;
    for history in &mut chain {
        history.record.reverted = true;
        history.save().context("Files were restored, but the sync history completion mark could not be saved. Check `rbx rev --list`")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::support::temp_dir;

    #[test]
    fn legacy_sync_undo_survives_store_migration_and_still_guards_newer_edits() -> Result<()> {
        for whole_service in [false, true] {
            let root = temp_dir("legacy-sync-undo");
            let _cleanup = OnDrop::new(|| {
                crate::project::storage::forget(&root);
                let _ = fs::remove_dir_all(&root);
            });
            let old = PathBuf::from("src/Workspace/__roblox_sync_settings.renium");
            let scopes = vec![if whole_service {
                PathBuf::from("src/Workspace")
            } else {
                old.clone()
            }];
            let mut document = SettingsBytecode {
                version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
                instances: vec![crate::settings::bytecode::SettingsBytecodeInstance::new(
                    "workspace".into(),
                    "Workspace".into(),
                    "Workspace".into(),
                    None,
                )],
            };
            document.write_file(&root.join(&old))?;
            let original = fs::read(root.join(&old))?;
            let before = capture_snapshot(&root, &scopes)?;
            let mut history = SyncHistory::begin(
                &root,
                Path::new("src"),
                &before,
                &scopes.iter().cloned().collect(),
            )?;
            history.record.separate_stores = false;
            document.instances[0]
                .attributes
                .insert("Revision".into(), json!(2));
            document.write_file(&root.join(&old))?;
            let after = capture_snapshot(&root, &scopes)?;
            let id = history.commit(&after, &ProjectSnapshot::default())?;
            fs::write(root.join("renium.project.jsonc"), br#"{"schemaVersion":1}"#)?;
            config::load_project(Some(&root.join("renium.project.jsonc")), None)?;
            let new = root.join("instances/Workspace.renium");
            let expected = fs::read(&new)?;
            document.instances[0]
                .attributes
                .insert("Revision".into(), json!(3));
            document.write_file(&new)?;
            assert!(
                revert_sync(&root, Path::new("src"), &id)
                    .unwrap_err()
                    .to_string()
                    .contains("newer edits")
            );
            fs::write(&new, expected)?;
            revert_sync(&root, Path::new("src"), &id)?;
            assert_eq!(fs::read(new)?, original);
            assert!(!root.join(old).exists());
        }
        Ok(())
    }

    fn snapshot(files: &[(&str, &[u8])]) -> ProjectSnapshot {
        ProjectSnapshot {
            entries: files
                .iter()
                .map(|(path, bytes)| (PathBuf::from(path), SnapshotEntry::File(bytes.to_vec())))
                .collect(),
        }
    }

    #[test]
    fn sync_history_restores_created_deleted_and_changed_files_without_touching_other_work() {
        let root = temp_dir("sync-history");
        let before = snapshot(&[
            ("src/Workspace/A.luau", b"return 1"),
            ("src/Workspace/Deleted.luau", b"return 2"),
        ]);
        let after = snapshot(&[
            ("src/Workspace/A.luau", b"return 3"),
            ("src/Workspace/New.luau", b"return 4"),
        ]);
        let paths = before
            .entries
            .keys()
            .chain(after.entries.keys())
            .cloned()
            .collect();
        let mut history = SyncHistory::begin(&root, Path::new("src"), &before, &paths).unwrap();
        let pending: SyncHistoryRecord =
            rmp_serde::from_slice(&fs::read(history.directory.join("sync.rmp")).unwrap()).unwrap();
        assert!(pending.expected.is_none());
        let id = history.commit(&after, &ProjectSnapshot::default()).unwrap();
        apply_snapshot_paths(&root, &paths, &after).unwrap();
        fs::write(root.join("src/Workspace/Other.luau"), b"return 'keep'").unwrap();
        let changed = revert_sync(&root, &root.join("src"), &id).unwrap();
        assert_eq!(changed.id, id);
        assert_eq!(changed.paths.len(), 3);
        assert_eq!(
            fs::read(root.join("src/Workspace/A.luau")).unwrap(),
            b"return 1"
        );
        assert_eq!(
            fs::read(root.join("src/Workspace/Deleted.luau")).unwrap(),
            b"return 2"
        );
        assert!(!root.join("src/Workspace/New.luau").exists());
        assert_eq!(
            fs::read(root.join("src/Workspace/Other.luau")).unwrap(),
            b"return 'keep'"
        );
        assert!(revert_sync(&root, Path::new("src"), &id).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn range_preview_checks_the_entire_chain_before_writing() -> Result<()> {
        let root = temp_dir("undo-range");
        let source = root.join("src");
        let file = "src/Workspace/A.luau";
        let paths = HashSet::from([PathBuf::from(file)]);
        let mut first = String::new();
        for (old, new) in [("1", "2"), ("2", "3")] {
            let before = snapshot(&[(file, old.as_bytes())]);
            let after = snapshot(&[(file, new.as_bytes())]);
            let id = SyncHistory::begin(&root, &source, &before, &paths)?
                .commit(&after, &ProjectSnapshot::default())?;
            if first.is_empty() {
                first = id;
            }
            apply_snapshot_paths(&root, &paths, &after)?;
        }
        let preview = history_command(&root, &source, Some(&first), false, 20)?;
        assert_eq!(preview["entries"].as_array().unwrap().len(), 2);
        assert_eq!(preview["entries"][0]["services"], json!(["Workspace"]));
        assert_eq!(preview["entries"][0]["instancesBefore"], 0);
        assert_eq!(fs::read(root.join(file))?, b"3");
        fs::write(root.join(file), "4")?;
        assert!(history_command(&root, &source, Some(&first), true, 20).is_err());
        assert_eq!(fs::read(root.join(file))?, b"4");
        fs::write(root.join(file), "3")?;
        let before = snapshot(&[(file, b"3")]);
        let after = snapshot(&[(file, b"4")]);
        SyncHistory::begin(&root, &source, &before, &paths)?
            .commit(&after, &ProjectSnapshot::default())?;
        apply_snapshot_paths(&root, &paths, &after)?;
        let listing = history_command(&root, &source, None, false, 1)?;
        assert_eq!(listing["entries"].as_array().unwrap().len(), 1);
        assert_eq!(listing["total"], 3);
        let refused = history_command(&root, &source, Some(&first), true, 20)?;
        assert_eq!(refused["ok"], false);
        assert_eq!(refused["entries"].as_array().unwrap().len(), 3);
        assert_eq!(fs::read(root.join(file))?, b"4");
        history_command(&root, &source, Some(&first), false, 20)?;
        history_command(&root, &source, Some(&first), true, 20)?;
        assert_eq!(fs::read(root.join(file))?, b"1");
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn one_file_comes_back_and_that_can_be_undone() -> Result<()> {
        let root = temp_dir("sync-one-file");
        let (path, other) = (
            PathBuf::from("src/Workspace/A.luau"),
            PathBuf::from("src/Workspace/B.luau"),
        );
        fs::create_dir_all(root.join("src/Workspace"))?;
        let write = |a: &str, b: &str| {
            fs::write(root.join(&path), a)?;
            fs::write(root.join(&other), b)
        };
        let read =
            || [&path, &other].map(|path| fs::read_to_string(root.join(path)).unwrap_or_default());
        write("mine", "mine")?;
        let scopes = vec![PathBuf::from("src/Workspace")];
        let before = capture_snapshot(&root, &scopes)?;
        let paths = scopes.iter().cloned().collect();
        let mut pull = SyncHistory::begin(&root, Path::new("src"), &before, &paths)?;
        write("Studio's", "Studio's")?;
        let after = capture_snapshot(&root, &scopes)?;
        let id = pull.commit(&after, &ProjectSnapshot::default())?;

        let file = sync_entry_file(&root, Path::new("src"), &id, &path)?;
        let undo = restore_file(&root, Path::new("src"), &file)?;
        assert_eq!(read(), ["mine", "Studio's"]);
        revert_sync(&root, Path::new("src"), &undo)?;
        assert_eq!(read(), ["Studio's", "Studio's"]);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn sync_history_restores_directory_file_type_changes_and_rejects_extra_descendants() {
        let root = temp_dir("sync-history-types");
        let scope = PathBuf::from("src/Workspace/Asset");
        let paths = HashSet::from([scope.clone()]);
        let file = snapshot(&[("src/Workspace/Asset", b"binary")]);
        let mut directory = snapshot(&[("src/Workspace/Asset/Child.luau", b"return 1")]);
        directory
            .entries
            .insert(scope.clone(), SnapshotEntry::Directory);
        SyncHistory::begin(&root, Path::new("src"), &file, &paths)
            .unwrap()
            .commit(&directory, &ProjectSnapshot::default())
            .unwrap();
        apply_snapshot_paths(
            &root,
            &directory.entries.keys().cloned().collect(),
            &directory,
        )
        .unwrap();
        fs::write(root.join(&scope).join("Extra"), b"new").unwrap();
        assert!(revert_sync(&root, Path::new("src"), "latest").is_err());
        fs::remove_file(root.join(&scope).join("Extra")).unwrap();
        revert_sync(&root, Path::new("src"), "latest").unwrap();
        assert_eq!(fs::read(root.join(&scope)).unwrap(), b"binary");
        SyncHistory::begin(&root, Path::new("src"), &directory, &paths)
            .unwrap()
            .commit(&file, &ProjectSnapshot::default())
            .unwrap();
        revert_sync(&root, Path::new("src"), "latest").unwrap();
        assert_eq!(
            fs::read(root.join(&scope).join("Child.luau")).unwrap(),
            b"return 1"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn sync_history_rejects_unsafe_paths_and_unconfirmed_outcomes() {
        let root = temp_dir("sync-history-safety");
        for path in [
            PathBuf::from("../outside"),
            PathBuf::from(".renium/state"),
            PathBuf::new(),
            root.join("outside"),
        ] {
            assert!(validate_paths(&root, &[path]).is_err());
        }
        let paths = HashSet::from([PathBuf::from("src/Workspace/A.luau")]);
        let before = snapshot(&[("src/Workspace/A.luau", b"return 1")]);
        let mut history = SyncHistory::begin(&root, Path::new("src"), &before, &paths).unwrap();
        let id = history.directory.file_name().unwrap().to_str().unwrap();
        assert!(
            revert_sync(&root, Path::new("src"), id)
                .unwrap_err()
                .to_string()
                .contains("unconfirmed")
        );
        assert!(revert_sync(&root, Path::new("src"), "../outside").is_err());
        let pack = fs::read_dir(history.directory.join("packs"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        fs::write(pack, b"corrupt").unwrap();
        let id = history
            .commit(&before, &ProjectSnapshot::default())
            .unwrap();
        assert!(
            revert_sync(&root, Path::new("src"), &id)
                .unwrap_err()
                .to_string()
                .contains("corrupted")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn sync_history_latest_is_scoped_to_its_source_and_skips_unconfirmed_records() {
        let root = temp_dir("sync-history-source");
        let mut ids = Vec::new();
        for source in ["src", "places/other/src"] {
            let path = format!("{source}/Workspace/A.luau");
            let paths = HashSet::from([PathBuf::from(&path)]);
            let before = snapshot(&[(&path, b"return 1")]);
            let after = snapshot(&[(&path, b"return 2")]);
            ids.push(
                SyncHistory::begin(&root, Path::new(source), &before, &paths)
                    .unwrap()
                    .commit(&after, &ProjectSnapshot::default())
                    .unwrap(),
            );
            apply_snapshot_paths(&root, &paths, &after).unwrap();
            // A later request with an unknown outcome must not hide this undo.
            SyncHistory::begin(&root, Path::new(source), &after, &paths).unwrap();
        }
        assert!(revert_sync(&root, Path::new("src"), &ids[1]).is_err());
        assert_eq!(
            revert_sync(&root, Path::new("src"), "latest").unwrap().id,
            ids[0]
        );
        assert_eq!(
            fs::read(root.join("places/other/src/Workspace/A.luau")).unwrap(),
            b"return 2"
        );
        assert_eq!(
            revert_sync(&root, Path::new("places/other/src"), "latest")
                .unwrap()
                .id,
            ids[1]
        );
        fs::remove_dir_all(root).unwrap();
    }
}
