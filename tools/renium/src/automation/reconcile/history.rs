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
    Ok(record_published_files_with_snapshot(root, source, published, false)?.0)
}

/// Keeps the script texts a command is about to overwrite or delete, so that
/// `rbx rev` lists them and brings them back. Every command that writes
/// scripts passes them here first: each file, what it holds and what it will
/// hold, if anything.
pub(crate) fn keep_scripts<'a>(
    changes: impl IntoIterator<Item = (&'a Path, &'a [u8], Option<&'a [u8]>)>,
) -> Result<Vec<SyncHistory>> {
    let mut projects = BTreeMap::<_, [ProjectSnapshot; 2]>::new();
    for (path, before, after) in changes {
        if is_source_path(path)
            && after != Some(before)
            && let Some((root, source, path)) = crate::project::storage::project_of(path)
        {
            let [old, new] = projects.entry((root, source)).or_default();
            if let Some(after) = after {
                let after = SnapshotEntry::File(after.to_vec());
                new.entries.insert(path.clone(), after);
            }
            old.entries
                .insert(path, SnapshotEntry::File(before.to_vec()));
        }
    }
    projects
        .into_iter()
        .map(|((root, source), [before, after])| {
            let paths = before.entries.keys().cloned().collect();
            let mut entry = SyncHistory::prepare(&root, &source, &before, &paths)?;
            entry.settle(&after, &ProjectSnapshot::default())?;
            entry.save()?;
            Ok(entry)
        })
        .collect::<Result<_>>()
        .context("No file was changed: the history could not keep the scripts")
}

#[cfg(any(windows, target_os = "macos"))]
type RecordedPullResult = (Option<String>, Option<ProjectSnapshot>);

#[cfg(not(any(windows, target_os = "macos")))]
type RecordedPullResult = (Option<String>, Option<()>);

pub(crate) fn record_published_files_with_snapshot(
    root: &Path,
    source: &Path,
    published: &crate::snapshot::export::PublishedProjectChanges,
    undoes: bool,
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
    history.record.reverted = undoes;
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
    /// Undone, or itself made by an undo: `latest` passes over it.
    reverted: bool,
    #[serde(default)]
    separate_stores: bool,
    /// The command that changed the files; `ps` changed Studio, and `before`
    /// is what Studio held.
    #[serde(default)]
    operation: String,
    /// What the files held afterwards, without their bytes.
    #[serde(default)]
    after: StoredSnapshot,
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
        history.record.operation = "ps".into();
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

    /// Takes back an entry whose files were not changed after all.
    pub(crate) fn withdraw(self) {
        let _ = fs::remove_dir_all(&self.directory);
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
        let history = Self::prepare(root, source, before, paths)?;
        let ready = validate_paths(root, &history.record.scopes).and_then(|()| history.save());
        if let Err(error) = ready {
            history.withdraw();
            return Err(error);
        }
        Ok(history)
    }

    fn prepare(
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
        cleanup.disarm();
        drop(cleanup);
        Ok(Self {
            directory,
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
                operation: crate::app::context::running_command(),
                after: StoredSnapshot::default(),
            },
        })
    }

    pub(crate) fn commit(
        &mut self,
        after: &ProjectSnapshot,
        generated: &ProjectSnapshot,
    ) -> Result<String> {
        self.settle(after, generated)?;
        self.save().with_context(|| format!(
            "The changes were applied, but undo history could not be finalized; recovery data remains in {}",
            self.directory.display(),
        ))?;
        self.id()
    }

    fn settle(&mut self, after: &ProjectSnapshot, generated: &ProjectSnapshot) -> Result<()> {
        let _span = crate::app::profile::span("sync history commit");
        // A verified native import can settle generated file state after the
        // Studio commit. Refresh its expected state without adding another undo.
        let scopes = &self.record.scopes;
        self.record.expected = Some(snapshot_digest(after, generated, scopes));
        self.record.after = StoredSnapshot::digests(
            (after.entries.iter())
                .chain(&generated.entries)
                .filter(|(path, _)| selected(path, scopes)),
        );
        self.record.committed_at = u64::try_from(
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)?
                .as_nanos(),
        )?;
        Ok(())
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

impl SyncHistoryRecord {
    /// Whether the command left the file at `path` with other bytes.
    fn changed(&self, path: &Path) -> bool {
        self.before.digest(path) != self.after.digest(path)
    }

    fn time(&self) -> String {
        let since = std::time::Duration::from_nanos(self.committed_at);
        crate::app::report::utc_stamp(UNIX_EPOCH + since)
    }

    /// The entry as `rbx rev --list` shows it.
    fn row(&self, directory: &Path) -> Value {
        let files = (self.before.changed_files(&self.after).into_iter())
            .map(|path| path.to_string_lossy().replace('\\', "/"));
        let mut row = history_row(&self.time(), &self.operation, files);
        row["id"] = json!(entry_id(directory));
        if self.reverted && self.operation != "rev" {
            row["undone"] = json!(true);
        }
        row
    }
}

const LISTED_FILES: usize = 20;

pub(crate) fn history_row(
    time: &str,
    command: &str,
    files: impl IntoIterator<Item = impl Serialize>,
) -> Value {
    let mut files = files
        .into_iter()
        .map(|file| json!(file))
        .collect::<Vec<_>>();
    let count = files.len();
    files.truncate(LISTED_FILES);
    let mut row = json!({"time": time, "command": command, "files": files});
    if count > LISTED_FILES {
        row["fileCount"] = json!(count);
    }
    row
}

#[derive(Debug)]
pub(crate) struct RevertedSync {
    pub(crate) id: String,
    pub(crate) command: String,
    pub(crate) paths: Vec<PathBuf>,
    /// The entry of the files the undo replaced.
    pub(crate) replaced: Option<String>,
}

/// Every committed entry under the project, newest first.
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
        let source = absolutize_under(root, source)
            .strip_prefix(root)?
            .to_path_buf();
        return committed_sync_entries(root)?
            .into_iter()
            .find(|(_, record)| record.source == source && !record.reverted)
            .map(|(directory, _)| directory)
            .context("The history holds nothing to undo; `rbx rev --list` shows it");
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
    pub(crate) command: String,
    pub(crate) time: String,
    pub(crate) path: PathBuf,
    pub(crate) bytes: Vec<u8>,
}

/// What `record` saved of the file `saved`, for the file `path`.
fn saved_file(
    root: &Path,
    directory: &Path,
    record: &SyncHistoryRecord,
    saved: &Path,
    path: PathBuf,
) -> Result<SyncEntryFile> {
    validate_paths(root, &[saved.to_path_buf(), path.clone()])?;
    let mut before = record
        .before
        .load_at(&directory.join("packs"), |held| held == saved)?;
    let id = entry_id(directory);
    let Some(SnapshotEntry::File(bytes)) = before.entries.remove(saved) else {
        bail!(
            "History entry {id} holds no file {}; `rbx rev --list` names the files of each entry",
            saved.display()
        );
    };
    Ok(SyncEntryFile {
        id,
        command: record.operation.clone(),
        time: record.time(),
        path,
        bytes,
    })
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
    saved_file(root, &directory, &record, relative, relative.to_path_buf())
}

/// What `rbx rev --path` brings back: the text `path` held before the last
/// command that changed it, for the place the script has now. Where the file
/// was changed otherwise since, it is what the newest entry saved. None where
/// no entry saved the file, or where the push at `pushed` saved it later.
pub(crate) fn text_before_last_change(
    root: &Path,
    path: &Path,
    pushed: Option<u128>,
) -> Result<Option<SyncEntryFile>> {
    let entries = committed_sync_entries(root)?;
    let digest = |path: &Path| {
        let bytes = fs::read(root.join(path)).ok()?;
        Some(<[u8; 32]>::from(Sha256::digest(bytes)))
    };
    let newest = entries
        .iter()
        .find(|(_, record)| record.before.digest(path).is_some() && record.changed(path));
    let (mut target, mut held) = (path.to_path_buf(), digest(path));
    if held.is_none()
        && let Some(left) = newest.and_then(|(_, record)| record.after.digest(path))
    {
        let scripts = crate::project::storage::source_folders(root)
            .into_iter()
            .flat_map(WalkDir::new)
            .flatten()
            .filter_map(|entry| Some(entry.path().strip_prefix(root).ok()?.to_path_buf()))
            .filter(|script| is_source_path(script) && digest(script) == Some(left));
        if let Some(moved) = scripts.min_by_key(|script| script.file_name() != path.file_name()) {
            (target, held) = (moved, Some(left));
        }
    }
    let edits = || {
        (entries.iter())
            .filter(|(_, record)| record.operation != "ps")
            .flat_map(|entry| {
                (entry.1.before.changed_files(&entry.1.after).into_iter())
                    .map(move |at| (entry, at))
            })
            .filter(|((_, record), at)| {
                record.before.digest(at).is_some() && record.after.digest(at) == held
            })
    };
    let edit = edits()
        .find(|(_, at)| *at == path || **at == target)
        .or_else(|| edits().find(|(_, at)| held.is_some() && !root.join(at).exists()));
    let ((directory, record), saved) = match (edit, newest) {
        (Some((entry, at)), _) => (entry, at.as_path()),
        (None, Some(entry)) => (entry, path),
        (None, None) => return Ok(None),
    };
    let superseded = (edit.is_none() || held.is_none())
        && pushed.is_some_and(|pushed| pushed > u128::from(record.committed_at / 1_000_000));
    if superseded {
        return Ok(None);
    }
    saved_file(root, directory, record, saved, target).map(Some)
}

pub(crate) fn revert_sync(root: &Path, source: &Path, id: &str) -> Result<RevertedSync> {
    let directory = sync_entry_directory(root, source, id)?;
    let record_path = directory.join("sync.rmp");
    if !record_path.is_file() {
        bail!(
            "The history has no entry {id}; `rbx rev --list` shows the entries, and `latest` is the newest that is not undone"
        );
    }
    let history = SyncHistory {
        record: rmp_serde::from_slice(&fs::read(&record_path)?)?,
        mutation_started: None,
        directory,
    };
    let id = entry_id(&history.directory);
    let command = history.record.operation.clone();
    let resolved = absolutize_under(root, source);
    let stage = ExportProjectStage::create(root, resolved.strip_prefix(root)?, &sync_services())?;
    let scopes = stage_undo(root, source, &stage, &history)?;
    let replaced = finish_undo(root, stage, vec![history])?;
    Ok(RevertedSync {
        id,
        command,
        paths: scopes.into_iter().map(|path| root.join(path)).collect(),
        replaced,
    })
}

fn history_range(
    root: &Path,
    relative: &Path,
    id: &str,
) -> Result<Vec<(PathBuf, SyncHistoryRecord)>> {
    let mut records = committed_sync_entries(root)?;
    records.retain(|(_, r)| r.source == relative && !r.reverted);
    let at = records
        .iter()
        .position(|(dir, _)| id == "latest" || entry_id(dir) == id)
        .context("No entry to undo has this ID; `rbx rev --list` shows them")?;
    records.truncate(at + 1);
    Ok(records)
}

/// The rows of the entries here and `pushes`, those of the pushes kept beside
/// them, each with its time in milliseconds, the newest first.
pub(crate) fn history_list(
    root: &Path,
    source: &Path,
    mut pushes: Vec<(u128, Value)>,
    limit: usize,
) -> Result<Value> {
    let source = absolutize_under(root, source);
    pushes.extend(
        (committed_sync_entries(root)?.iter())
            .filter(|(_, record)| source.strip_prefix(root) == Ok(&record.source))
            .map(|(directory, record)| {
                let time = u128::from(record.committed_at / 1_000_000);
                (time, record.row(directory))
            }),
    );
    pushes.sort_by_key(|(time, _)| std::cmp::Reverse(*time));
    let total = pushes.len();
    let rows = pushes.into_iter().take(limit).map(|(_, row)| row);
    let mut output = json!({"ok": true, "entries": rows.collect::<Vec<_>>(), "total": total});
    if total > limit {
        output["next"] = json!(format!("rbx rev --list --limit {total}"));
    }
    Ok(output)
}

/// Checks the undo of every entry from the newest through `id` and, with
/// `apply`, carries it out as one change.
pub(crate) fn undo_through(root: &Path, source: &Path, id: &str, apply: bool) -> Result<Value> {
    let resolved = absolutize_under(root, source);
    let relative = resolved.strip_prefix(root)?;
    let mut chain = Vec::new();
    let mut rows = Vec::new();
    for (directory, record) in history_range(root, relative, id)? {
        let mut row = record.row(&directory);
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
        rows.push(row);
        chain.push(SyncHistory {
            directory,
            record,
            mutation_started: None,
        });
    }
    let mut output = json!({"ok":true,"entries":rows,"applied":false});
    let preview = chain.last().unwrap().directory.join("preview.rmp");
    let signature = |dir: &Path, record: &SyncHistoryRecord| (entry_id(dir), record.committed_at);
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
        let latest = history_range(root, relative, id)?
            .iter()
            .map(|(dir, record)| signature(dir, record))
            .collect::<Vec<_>>();
        if latest != selected {
            output["ok"] = json!(false);
            output["reason"] = json!("History changed during the check. No files were changed.");
            output["entries"] = json!(
                latest
                    .iter()
                    .map(|(id, _)| json!({"id":id}))
                    .collect::<Vec<_>>()
            );
            output["next"] = json!(format!("rbx rev --preview {id}"));
            return Ok(output);
        }
        if let Some(replaced) = finish_undo(root, stage, chain)? {
            output["undo"] = json!(format!("rbx rev --sync {replaced}"));
        }
        output["applied"] = json!(true);
    } else {
        atomic_write_file(&preview, &encoded)?;
    }
    Ok(output)
}

fn stage_undo(
    root: &Path,
    source: &Path,
    stage: &ExportProjectStage,
    history: &SyncHistory,
) -> Result<Vec<PathBuf>> {
    if history.record.version != 1 {
        bail!("Sync history is unsupported");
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
        if history.record.reverted {
            bail!("This entry is already undone");
        }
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

/// Publishes the undone files and gives the entry of those they replaced.
fn finish_undo(
    root: &Path,
    stage: ExportProjectStage,
    mut chain: Vec<SyncHistory>,
) -> Result<Option<String>> {
    let source = chain[0].record.source.clone();
    generate_project_sourcemap_at(&stage.project_root, &stage.project_root.join(&source))?;
    let published = stage.publish(root, false)?;
    let (replaced, _) = record_published_files_with_snapshot(root, &source, &published, true)
        .context("Files were restored, but the ones they replaced could not be kept")?;
    for history in &mut chain {
        history.record.reverted = true;
        history.save().context("Files were restored, but the sync history completion mark could not be saved. Check `rbx rev --list`")?;
    }
    Ok(replaced)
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
        let preview = undo_through(&root, &source, &first, false)?;
        assert_eq!(preview["entries"].as_array().unwrap().len(), 2);
        assert_eq!(preview["entries"][0]["files"], json!([Path::new(file)]));
        assert_eq!(preview["entries"][0]["instancesBefore"], 0);
        assert_eq!(fs::read(root.join(file))?, b"3");
        fs::write(root.join(file), "4")?;
        assert!(undo_through(&root, &source, &first, true).is_err());
        assert_eq!(fs::read(root.join(file))?, b"4");
        fs::write(root.join(file), "3")?;
        let before = snapshot(&[(file, b"3")]);
        let after = snapshot(&[(file, b"4")]);
        SyncHistory::begin(&root, &source, &before, &paths)?
            .commit(&after, &ProjectSnapshot::default())?;
        apply_snapshot_paths(&root, &paths, &after)?;
        let listing = history_list(&root, &source, Vec::new(), 1)?;
        assert_eq!(listing["entries"].as_array().unwrap().len(), 1);
        assert_eq!(listing["total"], 3);
        let refused = undo_through(&root, &source, &first, true)?;
        assert_eq!(refused["ok"], false);
        assert_eq!(refused["entries"].as_array().unwrap().len(), 3);
        assert_eq!(fs::read(root.join(file))?, b"4");
        undo_through(&root, &source, &first, false)?;
        undo_through(&root, &source, &first, true)?;
        assert_eq!(fs::read(root.join(file))?, b"1");
        fs::remove_dir_all(root)?;
        Ok(())
    }

    /// What a command overwrote or deleted comes back, wherever the script is
    /// by then, and so does what that replaced.
    #[test]
    fn one_file_comes_back_and_that_can_be_undone() -> Result<()> {
        let root = temp_dir("sync-one-file");
        let _cleanup = OnDrop::new(|| {
            crate::project::storage::forget(&root);
            let _ = fs::remove_dir_all(&root);
        });
        fs::write(root.join("renium.project.jsonc"), br#"{"schemaVersion":1}"#)?;
        config::load_project(Some(&root), None)?;
        let [path, other, moved] =
            ["A", "B", "Folder/A"].map(|name| PathBuf::from(format!("src/Workspace/{name}.luau")));
        fs::create_dir_all(root.join("src/Workspace"))?;
        let write = |a: &str, b: &str| {
            fs::write(root.join(&path), a)?;
            fs::write(root.join(&other), b)
        };
        let read =
            || [&path, &other].map(|path| fs::read_to_string(root.join(path)).unwrap_or_default());
        let command = |name: &str, writes: &[(&Path, &str)], removals: &[&Path]| {
            let _running = crate::app::context::run_as(name);
            let writes = (writes.iter())
                .map(|(path, text)| (root.join(path), text.as_bytes().to_vec()))
                .collect();
            let removals = removals
                .iter()
                .map(|path| root.join(path))
                .collect::<Vec<_>>();
            crate::bytecode::apply_file_mutations(&writes, &removals)
        };
        let back = |path: &Path, pushed: Option<u128>| -> Result<_> {
            let Some(file) = text_before_last_change(&root, path, pushed)? else {
                return Ok(None);
            };
            let text = String::from_utf8(file.bytes)?;
            command("rev", &[(&file.path, &text)], &[])?;
            Ok(Some((file.path, file.command, text)))
        };
        let expected = |path: &PathBuf, command: &str, text: &str| {
            Some((path.clone(), command.to_string(), text.to_string()))
        };
        let later = Some(current_millis() + 60_000);

        write("edited in a shell", "mine")?;
        command("se", &[(&path, "se")], &[])?;
        for (command, text) in [("se", "edited in a shell"), ("rev", "se")] {
            assert_eq!(back(&path, later)?, expected(&path, command, text));
        }
        command("mv", &[(&moved, "se")], &[&path])?;
        assert_eq!(
            back(&path, None)?,
            expected(&moved, "rev", "edited in a shell")
        );
        assert!(!root.join(&path).exists());
        command("br", &[], &[&moved])?;
        assert_eq!(
            back(&moved, later)?,
            None,
            "a later push kept the whole instance"
        );
        assert_eq!(
            back(&moved, None)?,
            expected(&moved, "br", "edited in a shell")
        );
        let listed = history_list(&root, Path::new("src"), Vec::new(), 20)?;
        let rows = listed["entries"].as_array().unwrap().iter();
        let rows = rows.map(|row| (row["command"].clone(), row["files"].clone()));
        assert_eq!(
            rows.collect::<Vec<_>>(),
            [
                ("br", &moved),
                ("rev", &moved),
                ("rev", &path),
                ("rev", &path),
                ("se", &path)
            ]
            .map(|(command, path)| (json!(command), json!([path])))
        );

        write("mine", "mine")?;
        let scopes = vec![PathBuf::from("src/Workspace")];
        let before = capture_snapshot(&root, &scopes)?;
        let paths = scopes.iter().cloned().collect();
        let mut pull = SyncHistory::begin(&root, Path::new("src"), &before, &paths)?;
        write("Studio's", "Studio's")?;
        let after = capture_snapshot(&root, &scopes)?;
        let id = pull.commit(&after, &ProjectSnapshot::default())?;

        let file = sync_entry_file(&root, Path::new("src"), &id, &path)?;
        command("rev", &[(&path, std::str::from_utf8(&file.bytes)?)], &[])?;
        assert_eq!(read(), ["mine", "Studio's"]);
        revert_sync(&root, Path::new("src"), "latest")?;
        assert_eq!(read(), ["Studio's", "Studio's"]);
        let undone = revert_sync(&root, Path::new("src"), "latest")?;
        assert_eq!(
            (undone.id, read()),
            (id, ["mine", "mine"].map(String::from))
        );
        revert_sync(&root, Path::new("src"), &undone.replaced.unwrap())?;
        assert_eq!(read(), ["Studio's", "Studio's"]);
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
