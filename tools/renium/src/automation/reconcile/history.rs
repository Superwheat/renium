use super::*;

use std::cell::RefCell;
use std::collections::btree_map::Entry;
use std::fs::{File, OpenOptions};
use std::io::{Seek as _, SeekFrom, Write as _};

use crate::app::context;
use crate::app::timing::current_millis;
use crate::bytecode::references::{PlacedStores, follow_edited_references, read_referring_stores};
use crate::bytecode::{FolderSpellings, acquire_settings_file_locks};
use crate::editor::history::{HistoryStoreRestore, restore_history_item, script_of};
use crate::project::sourcemap::generate_project_sourcemap_at;
use crate::project::storage;
use crate::settings::bytecode::blocks::{
    BlockStore, is_block_store, listed_frames, same_structure_frame,
};
use crate::settings::equivalence::{SettingsAlignment, align_settings_bytes_to_reference};
use crate::snapshot::export::is_store_path;
use crate::system::files::{case_folded_path_key, create_new_directory, read_file_if_present};
use crate::system::project_access;

#[path = "older_history.rs"]
mod older;
#[path = "unfinished.rs"]
mod unfinished;
use unfinished::as_undo;
pub(crate) use unfinished::{
    Swaps, Unfinished, as_one_edit, begin_swaps, begin_writes, end_writes, take_back_unfinished,
};

const VERSION: u8 = 2;
const FOLDER: &str = ".renium/editor-history/sync";
/// Renium up to 0.7.6 reads every `sync.rmp` in the folder, and none of them
/// where it cannot read one.
const RECORD: &str = "entry.rmp";
const PIECES: &str = "pieces.bin";
/// The newest entries the history keeps, and the bytes they may take
/// together before the oldest go as well.
const KEPT_ENTRIES: usize = 200;
const KEPT_BYTES: u64 = 256 << 20;
/// An entry of this size has the history measured.
const LARGE_ENTRY: u64 = 1 << 20;

/// File-backed undo of what one command changed in a project, independent of
/// Studio's change-history service. An entry names each file with what it
/// held before and after, and keeps the pieces that are gone from it: an edit
/// leaves most frames of a store as they are.
pub(crate) struct SyncHistory {
    directory: PathBuf,
    record: SyncHistoryRecord,
    mutation_started: Option<Arc<std::sync::atomic::AtomicBool>>,
}

#[derive(Clone, Serialize, Deserialize)]
struct SyncHistoryRecord {
    version: u8,
    /// None while it is open whether the change went through.
    committed_at: Option<u64>,
    source: PathBuf,
    /// The command that changed the files; `ps` changed Studio, and what a
    /// file held before is what Studio held.
    operation: String,
    /// The paths a push may change.
    scopes: Vec<PathBuf>,
    files: BTreeMap<PathBuf, Sides>,
    /// What Studio held after a push of those files that do not say it, as a
    /// change of its own that the push left alone stands beside them.
    #[serde(default)]
    studio: BTreeMap<PathBuf, Option<Held>>,
    /// Where each piece lies in `PIECES`, and its length.
    pieces: BTreeMap<PieceId, (u64, u64)>,
    undone: bool,
    /// The entries this one took back.
    undid: Vec<String>,
    /// What Studio itself had made of the values that the command had it take.
    #[serde(default)]
    own: OwnValues,
    /// Whether it is the push of what another entry changed, which takes both
    /// sides back.
    #[serde(default)]
    carries: bool,
    /// What a push sent of the files that it wrote over then.
    #[serde(default)]
    sent: BTreeMap<PathBuf, Held>,
}

/// Values that Studio holds beside those of the files, by their stores.
type OwnValues = BTreeMap<PathBuf, OwnOfStore>;

/// `OwnValues` of one store.
#[derive(Clone, Default, PartialEq, Deserialize, Serialize)]
pub(super) struct OwnOfStore {
    /// By the ids and names of what has them, an attribute with `@` before its
    /// name.
    pub(super) values: BTreeMap<(String, String), Option<Value>>,
    /// What the last sync held of the same values where the files had others.
    pub(super) synced: BTreeMap<(String, String), Option<Value>>,
    /// The names of those that nothing tells.
    pub(super) unknown: BTreeSet<String>,
    /// The ids of instances that the files kept and Studio did not have.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(super) lacked: BTreeSet<String>,
}

/// What a file held before and after.
pub(super) type Sides = [Option<Held>; 2];

/// The first half of the SHA-256 of a piece.
pub(super) type PieceId = [u8; 16];

/// What a path held: a file of one piece, a store by the head that lists its
/// frames, or a link.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Held {
    File(PieceId),
    Store(PieceId),
    Link(PathBuf),
}

pub(super) type Pieces<'a> = Vec<(PieceId, &'a [u8])>;

/// A path with what it holds before and after, and the pieces of both.
type Noted<'a> = (PathBuf, [Option<(Held, Pieces<'a>)>; 2]);

fn piece_id(piece: &[u8]) -> PieceId {
    let digest = Sha256::digest(piece);
    std::array::from_fn(|at| digest[at])
}

/// What a file holds, and its pieces: of a store its head and its frames.
pub(super) fn held(bytes: &[u8]) -> (Held, Pieces<'_>) {
    let Some(Ok(store)) = is_block_store(bytes).then(|| BlockStore::open(bytes)) else {
        let id = piece_id(bytes);
        return (Held::File(id), vec![(id, bytes)]);
    };
    let (head, frames) = store.pieces();
    let id = piece_id(&bytes[..head]);
    let frames = frames.map(|(id, at)| (id, &bytes[at]));
    let pieces = std::iter::once((id, &bytes[..head])).chain(frames);
    (Held::Store(id), pieces.collect())
}

fn held_entry(entry: &SnapshotEntry) -> Option<(Held, Pieces<'_>)> {
    match entry {
        SnapshotEntry::Directory => None,
        SnapshotEntry::File(bytes) => Some(held(bytes)),
        SnapshotEntry::Symlink { target, .. } => Some((Held::Link(target.clone()), Vec::new())),
    }
}

/// The entry of the project files a Studio export replaced: the backups the
/// publish kept are the state before, what it wrote the state after. A pull
/// that changed no file leaves no entry: a folder alone is no step to take back.
pub(crate) fn record_published_files(
    root: &Path,
    source: &Path,
    published: &crate::snapshot::export::PublishedProjectChanges,
) -> Result<Option<String>> {
    let Some(backups) = published.previous.as_ref() else {
        return Ok(None);
    };
    let roots = published
        .changed_roots
        .iter()
        .filter(|path| !derived_project_path(path))
        .cloned()
        .collect::<BTreeSet<_>>();
    let roots = roots.into_iter().collect::<Vec<_>>();
    if roots.is_empty() {
        return Ok(None);
    }
    let before = capture_snapshot(backups.root(), &roots)?;
    let after = &published.written;
    validate_paths(root, &roots)?;
    let files = (before.entries.beside(&after.entries))
        .filter(|(path, [before, after])| before != after && config::project_part(path).is_none())
        .map(|(path, sides)| (path.clone(), sides.map(|side| held_entry(side?))))
        .filter(|(_, sides)| sides.iter().any(Option::is_some))
        .collect::<Vec<_>>();
    if files.is_empty() {
        return Ok(None);
    }
    let mut history = SyncHistory::create(root, source)?;
    if let Err(error) = history.note(files).and_then(|()| history.confirm()) {
        history.withdraw();
        return Err(error);
    }
    history.id().map(Some)
}

/// Every command that changes project files passes them here first: each
/// file, what it holds and what it will hold, if anything. What one command
/// changes in several steps is one entry.
pub(crate) fn keep_files<'a>(
    changes: impl IntoIterator<Item = (&'a Path, [Option<&'a [u8]>; 2])>,
) -> Result<Vec<KeptFiles>> {
    let _span = crate::app::profile::span("undo history");
    let mut projects = BTreeMap::<_, Vec<_>>::new();
    for (path, sides) in changes {
        if sides[0] != sides[1]
            && let Some((root, source, inside)) = storage::project_of(path)
            && !derived_project_path(&inside)
        {
            let mut held = sides.map(|side| side.map(held));
            if sides[1].is_none() && path.is_symlink() {
                held[0] = Some((Held::Link(reach(path, |at| fs::read_link(at))?), Vec::new()));
            }
            let files = projects.entry((root, source)).or_default();
            files.push((inside, held));
        }
    }
    projects
        .into_iter()
        .map(|((root, source), files)| {
            let running = context::running_entry(&root).map(SyncHistory::open);
            let (history, earlier) = if let Some(Ok(history)) = running {
                let earlier = history.record.clone();
                (history, Some(earlier))
            } else {
                (SyncHistory::create(&root, &source)?, None)
            };
            let mut kept = KeptFiles {
                history,
                earlier,
                root,
            };
            let noted = (kept.history.note(files)).and_then(|()| kept.history.confirm());
            if let Err(error) = noted {
                kept.withdraw();
                return Err(error);
            }
            context::set_running_entry(&kept.root, Some(kept.history.directory.clone()));
            Ok(kept)
        })
        .collect::<Result<_>>()
        .context("No file was changed: the history could not keep what the files hold")
}

/// The entry of the files a command is about to change in one project.
pub(crate) struct KeptFiles {
    history: SyncHistory,
    /// The entry as earlier steps of the command left it.
    earlier: Option<SyncHistoryRecord>,
    root: PathBuf,
}

impl KeptFiles {
    /// Takes back an entry whose files were not changed after all.
    pub(crate) fn withdraw(self) {
        let mut history = self.history;
        if let Some(earlier) = self.earlier {
            history.record = earlier;
            let _ = history.save();
        } else {
            history.withdraw();
            context::set_running_entry(&self.root, None);
        }
    }
}

/// The entry of a push of named files: what they `replaced`, and what they
/// hold. The push of an edit adds to that one's entry the stores it wrote, as
/// Studio moves parts along.
pub(super) fn keep_pushed(
    root: &Path,
    source: &Path,
    edit: Option<&str>,
    replaced: &crate::editor::types::ReplacedFiles,
) -> Result<Option<String>> {
    let mut now = Vec::with_capacity(replaced.len());
    for path in replaced.keys() {
        now.push(read_file_if_present(path)?);
    }
    let files = replaced
        .iter()
        .zip(&now)
        .filter_map(|((path, before), now)| {
            let sides = [before.as_deref(), now.as_deref()];
            let path = path.strip_prefix(root).ok()?;
            let is_kept = edit.is_none() || is_store_path(path);
            (sides[0] != sides[1] && is_kept && !derived_project_path(path))
                .then(|| (path.to_path_buf(), sides.map(|side| side.map(held))))
        });
    let mut files = files.collect::<Vec<_>>();
    if files.is_empty() {
        return Ok(None);
    }
    let lost = "Studio has the push, but the history could not keep it";
    if let Some(edit) = edit {
        let mut history = SyncHistory::of_id(root, edit).context(lost)?;
        // What somebody wrote between the edit and its push is not the edit's.
        files.retain(|(path, [before, _])| {
            let left = history.record.files.get(path).map(|[_, after]| after);
            left.is_none_or(|left| left.as_ref() == before.as_ref().map(|(held, _)| held))
        });
        let noted = history.note(files).and_then(|()| history.save());
        return noted.map(|()| None).context(lost);
    }
    let mut history = SyncHistory::create(root, source)?;
    history.record.operation = "ps".into();
    history.record.scopes = files.iter().map(|(path, _)| path.clone()).collect();
    if let Err(error) = history.note(files).and_then(|()| history.confirm()) {
        history.withdraw();
        return Err(error.context(lost));
    }
    history.id().map(Some)
}

/// Whether the files are `after` the publish what it wrote.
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
                sha256 == bytes.sha256()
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
        history.record.carries = args.merged_from.is_some();
        history.mutation_started = Some(Arc::clone(&started));
        args.mutation_started = Some(started);
        Ok(history)
    }

    pub(super) fn discard_uncommitted(&self) -> Result<()> {
        anyhow::ensure!(
            self.record.committed_at.is_none(),
            "Cannot discard committed sync history"
        );
        retry_denied(|| fs::remove_dir_all(&self.directory)).with_context(|| {
            format!(
                "Could not remove uncommitted history {}",
                self.directory.display()
            )
        })
    }

    fn withdraw(self) {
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

    pub(super) fn open(directory: PathBuf) -> Result<Self> {
        let record: SyncHistoryRecord =
            rmp_serde::from_slice(&reach(directory.join(RECORD), |at| fs::read(at))?)?;
        anyhow::ensure!(record.version == VERSION, "Sync history is unsupported");
        Ok(Self {
            directory,
            record,
            mutation_started: None,
        })
    }

    pub(super) fn of_id(root: &Path, id: &str) -> Result<Self> {
        Self::open(root.join(FOLDER).join(id))
    }

    fn create(root: &Path, source: &Path) -> Result<Self> {
        let source = absolutize_under(root, source)
            .strip_prefix(root)?
            .to_path_buf();
        let folder = root.join(FOLDER);
        if folder.is_dir() {
            older::take_over(root, &folder)?;
        } else {
            crate::project::version_control::ensure_renium_local_state_ignored(root)?;
        }
        let now = current_millis();
        let directory = create_new_directory(&folder, |number| match number {
            0 => now.to_string(),
            _ => format!("{now}-{number}"),
        })?;
        Ok(Self {
            directory,
            record: SyncHistoryRecord {
                version: VERSION,
                committed_at: None,
                source,
                operation: context::running_command(),
                scopes: Vec::new(),
                files: BTreeMap::new(),
                studio: BTreeMap::new(),
                pieces: BTreeMap::new(),
                undone: false,
                undid: Vec::new(),
                own: OwnValues::new(),
                carries: false,
                sent: BTreeMap::new(),
            },
            mutation_started: None,
        })
    }

    /// Notes the `own` values of Studio that the command of the entry `id`
    /// replaced in the store at `path`.
    pub(super) fn note_own(root: &Path, id: &str, path: &Path, own: OwnOfStore) -> Result<()> {
        let mut history = Self::of_id(root, id)?;
        history.record.own.insert(path.to_path_buf(), own);
        history.save()
    }

    /// The own values that Studio held before the command of the entry `id`,
    /// and those it is to hold after it, which gives back what it took back.
    pub(super) fn own_values(root: &Path, id: &str) -> [OwnValues; 2] {
        let Ok(entry) = Self::of_id(root, id) else {
            return Default::default();
        };
        let mut sides = [entry.record.own.clone(), OwnValues::new()];
        for undone in &entry.record.undid {
            let [before, after] = Self::own_values(root, undone);
            for (side, own) in sides.iter_mut().zip([after, before]) {
                for (store, own) in own {
                    let known = side.entry(store).or_default();
                    known.values.extend(own.values);
                    known.synced.extend(own.synced);
                    known.unknown.extend(own.unknown);
                    known.lacked.extend(own.lacked);
                }
            }
        }
        sides
    }

    /// The entry of a change that may still fail: it keeps all of `before`
    /// that is under `paths` until `commit` says what came of it.
    pub(crate) fn begin(
        root: &Path,
        source: &Path,
        before: &ProjectSnapshot,
        paths: &HashSet<PathBuf>,
    ) -> Result<Self> {
        let _span = crate::app::profile::span("sync history begin");
        let mut scopes = Vec::<PathBuf>::new();
        for path in paths.iter().collect::<BTreeSet<_>>() {
            if !derived_project_path(path)
                && scopes.last().is_none_or(|scope| !path.starts_with(scope))
            {
                scopes.push(path.clone());
            }
        }
        validate_paths(root, &scopes)?;
        let files = before
            .entries
            .iter()
            .filter(|(path, _)| selected(path, &scopes))
            .map(|(path, entry)| (path.clone(), [held_entry(entry), None]))
            .collect();
        let mut history = Self::create(root, source)?;
        history.record.scopes = scopes;
        if let Err(error) = history.note(files).and_then(|()| history.save()) {
            history.withdraw();
            return Err(error);
        }
        Ok(history)
    }

    /// Notes what `files` hold before and after, and keeps the pieces that
    /// are gone after, and both texts of a changed script or part of a project
    /// file: what edits it later is told apart from the change by them.
    fn note(&mut self, files: Vec<Noted<'_>>) -> Result<()> {
        let SyncHistoryRecord {
            files: noted,
            pieces: kept,
            ..
        } = &mut self.record;
        let mut end = (kept.values().map(|(at, len)| at + len).max()).unwrap_or(0);
        let mut opening = OpenOptions::new();
        opening.create(true).truncate(false).write(true);
        let mut pack = reach(self.directory.join(PIECES), |at| opening.open(at))?;
        pack.seek(SeekFrom::Start(end))?;
        let mut pack = io::BufWriter::new(pack);
        for (path, sides) in files {
            let [(before, gone), (after, there)] =
                sides.map(|side| side.map_or((None, Vec::new()), |(held, of)| (Some(held), of)));
            let both =
                matches!(before, Some(Held::File(_))) || config::project_part(&path).is_some();
            let still = (there.iter().map(|(id, _)| *id)).collect::<HashSet<_>>();
            let gone = gone.into_iter().filter(|(id, _)| !still.contains(id));
            for (id, bytes) in gone.chain(there.iter().copied().filter(|_| both)) {
                if let Entry::Vacant(piece) = kept.entry(id) {
                    pack.write_all(bytes)?;
                    piece.insert((end, bytes.len() as u64));
                    end += bytes.len() as u64;
                }
            }
            match noted.entry(path) {
                Entry::Vacant(file) => {
                    file.insert([before, after]);
                }
                Entry::Occupied(mut file) => file.get_mut()[1] = after,
            }
        }
        pack.flush()?;
        Ok(())
    }

    /// Notes what `studio` holds after the push at those of the `paths` it
    /// changed where the `files` hold something else.
    pub(super) fn note_studio(
        &mut self,
        paths: &HashSet<PathBuf>,
        [files, studio]: [&ProjectSnapshot; 2],
    ) -> Result<()> {
        let changed = paths.iter().filter_map(|path| {
            let sides = [studio, files].map(|side| side.entries.get(path));
            (self.record.files.contains_key(path) && sides[0] != sides[1])
                .then(|| (path.clone(), sides.map(|side| held_entry(side?))))
        });
        let changed = changed.collect::<Vec<_>>();
        let held = changed.iter().map(|(path, [studio, _])| {
            let studio = studio.as_ref().map(|(held, _)| held.clone());
            (path.clone(), studio)
        });
        self.record.studio = held.collect();
        self.note(changed)
    }

    /// Says what the change came to: the files `after`, but for the stores
    /// `generated` that the push wrote over them, also where it sent nothing
    /// of theirs, as the class of a script that got another ending.
    pub(crate) fn commit(
        &mut self,
        after: &ProjectSnapshot,
        generated: &ProjectSnapshot,
    ) -> Result<String> {
        let _span = crate::app::profile::span("sync history commit");
        let beside = generated.entries.iter().filter(|(path, entry)| {
            !selected(path, &self.record.scopes)
                && !derived_project_path(path)
                && after.entries.get(*path) != Some(entry)
        });
        let beside = beside.map(|(path, entry)| {
            let was = after.entries.get(path).and_then(held_entry);
            (path.clone(), [was, held_entry(entry)])
        });
        let parts = after.entries.iter().filter(|(path, _)| {
            config::project_part(path).is_some() && selected(path, &self.record.scopes)
        });
        let parts = parts.map(|(path, entry)| (path.clone(), [None, held_entry(entry)]));
        let noted = self.note(beside.chain(parts).collect());
        let SyncHistoryRecord { files, scopes, .. } = &mut self.record;
        let entries = after.entries.iter().chain(&generated.entries);
        let held = entries
            .filter(|(path, _)| selected(path, scopes) || files.contains_key(*path))
            .collect::<Vec<_>>()
            .into_par_iter()
            .map(|(path, entry)| (path, held_entry(entry).map(|(held, _)| held)))
            .collect::<Vec<_>>();
        files.values_mut().for_each(|sides| sides[1] = None);
        for (path, held) in held {
            files.entry(path.clone()).or_default()[1] = held;
        }
        let kept = noted.and_then(|()| self.keep_replaced(after, generated));
        kept.and_then(|()| self.confirm()).with_context(|| format!(
            "The changes were applied, but undo history could not be finalized; recovery data remains in {}",
            self.directory.display(),
        ))?;
        self.id()
    }

    /// `commit` for a push, which names the entry in its `summary`. One that
    /// sent only what Studio held already has nothing to take back.
    pub(super) fn commit_push(
        &mut self,
        after: &ProjectSnapshot,
        generated: &ProjectSnapshot,
        summary: &mut Map<String, Value>,
    ) -> Result<()> {
        let held = (summary.get("noops").and_then(Value::as_f64)).is_some_and(|held| held > 0.0)
            && !summary.contains_key("unsupportedProperties")
            && !crate::automation::runtime::changed_studio(summary);
        if held && generated.entries.is_empty() {
            return self.discard_uncommitted();
        }
        let id = self.commit(after, generated)?;
        summary.insert("historyId".into(), json!(id));
        Ok(())
    }

    /// Commits again once a push that imported instances has settled the
    /// files, which it left as `was`, to `now`.
    pub(super) fn commit_settled(
        &mut self,
        was: &ProjectSnapshot,
        now: &ProjectSnapshot,
    ) -> Result<String> {
        self.keep_replaced(was, now)?;
        self.commit(now, &ProjectSnapshot::default())
    }

    /// Keeps the pieces that only the files `was` hold of those that `now`
    /// replaces: an entry may have left them so.
    pub(super) fn keep_replaced(
        &mut self,
        was: &ProjectSnapshot,
        now: &ProjectSnapshot,
    ) -> Result<()> {
        let noted = &self.record.files;
        let replaced = now.entries.iter().filter_map(|(path, now)| {
            let was = was.entries.get(path)?;
            (was != now && noted.contains_key(path))
                .then(|| (path.clone(), [was, now].map(held_entry)))
        });
        let replaced = replaced.collect::<Vec<_>>();
        let sent = replaced.iter().filter_map(|(path, [was, _])| {
            let (held, _) = was.as_ref()?;
            Some((path.clone(), held.clone()))
        });
        let earlier = std::mem::take(&mut self.record.sent);
        self.record.sent = sent.chain(earlier).collect();
        self.note(replaced)
    }

    fn confirm(&mut self) -> Result<()> {
        let now = std::time::SystemTime::now().duration_since(UNIX_EPOCH)?;
        self.record.committed_at = Some(u64::try_from(now.as_nanos())?);
        self.save()?;
        let bytes = self.record.pieces.values().map(|(_, len)| len).sum::<u64>();
        if let Some(folder) = self.directory.parent() {
            drop_oldest_entries(folder, KEPT_ENTRIES, bytes >= LARGE_ENTRY);
        }
        Ok(())
    }

    fn save(&self) -> Result<()> {
        let (path, record) = (
            self.directory.join(RECORD),
            rmp_serde::to_vec(&self.record)?,
        );
        if path.exists() {
            return atomic_write_file(&path, &record);
        }
        reach(&path, |at| fs::write(at, &record))
    }

    /// Whether it changed Studio. A push first brings the stores in line with
    /// the script files, which is an edit of its own.
    fn is_push(&self) -> bool {
        self.record.operation == "ps" && !self.record.scopes.is_empty()
    }

    /// The files the command left otherwise than it found them.
    pub(super) fn changed(&self) -> impl Iterator<Item = (&PathBuf, &Sides)> {
        let files = self.record.files.iter();
        files.filter(|(_, [before, after])| before != after)
    }

    /// The other name of a script the command moved: `path` is where it was,
    /// or with `side` 1 where it came to.
    pub(super) fn moved(&self, path: &Path, side: usize) -> Option<&PathBuf> {
        let sides = self.record.files.get(path)?;
        let text = sides[side]
            .as_ref()
            .filter(|_| sides[1 - side].is_none() && is_source_path(path))?;
        let others = self
            .changed()
            .filter(|(_, other)| other[1 - side].as_ref() == Some(text) && other[side].is_none());
        others
            .map(|(other, _)| other)
            .min_by_key(|other| other.file_name() != path.file_name())
    }

    fn time(&self) -> String {
        let since = std::time::Duration::from_nanos(self.record.committed_at.unwrap_or(0));
        crate::app::report::utc_stamp(UNIX_EPOCH + since)
    }

    /// The command and its ID, as messages name the entry.
    fn name(&self) -> String {
        format!("`{}` {}", self.record.operation, entry_id(&self.directory))
    }

    /// The entry as `rbx rev --list` shows it.
    fn row(&self) -> Value {
        let files = self.changed().map(|(path, _)| conflict_path(path));
        let mut row = history_row(&self.time(), &self.record.operation, files);
        row["id"] = json!(entry_id(&self.directory));
        if self.record.undone {
            row["undone"] = json!(true);
        }
        if !self.record.undid.is_empty() {
            row["undid"] = json!(self.record.undid);
        }
        row
    }
}

/// Drops the oldest entries of a history folder past the newest `kept`, and
/// after a `large` one also those past the bytes the history may take.
pub(crate) fn drop_oldest_entries(folder: &Path, kept: usize, large: bool) {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let mut entries = entries
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let millis = name.split('-').next()?.parse::<u64>().ok()?;
            Some((millis, name))
        })
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| right.cmp(left));
    let mut bytes = 0;
    for (at, (_, name)) in entries.iter().enumerate() {
        let directory = folder.join(name);
        if large && at < kept {
            let files = WalkDir::new(&directory).into_iter().flatten();
            bytes += files
                .filter_map(|file| Some(file.metadata().ok()?.len()))
                .sum::<u64>();
        }
        if at >= kept || (at > 0 && bytes > KEPT_BYTES) {
            let _ = fs::remove_dir_all(directory);
        }
    }
}

impl Drop for SyncHistory {
    fn drop(&mut self) {
        if self.record.committed_at.is_none()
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

fn validate_paths(root: &Path, paths: &[PathBuf]) -> Result<()> {
    let mut seen = HashSet::new();
    for path in paths {
        let folder = path.parent().filter(|folder| !folder.ends_with(".."));
        let folder = folder.unwrap_or(path);
        let leads_away = path.starts_with("..")
            && seen.insert(folder.to_path_buf())
            && !config::may_change(root, folder);
        if derived_project_path(path)
            || !is_within_reach(root, path)
            || config::is_of_git(path)
            || leads_away
        {
            bail!("Invalid sync history path: {}", path.display());
        }
        // A saved symlink itself can be restored; one above it has to lead to
        // a folder of the project.
        let mut ancestor = root.to_path_buf();
        for part in path.components().take(path.components().count() - 1) {
            ancestor.push(part);
            if !seen.insert(ancestor.clone()) {
                continue;
            }
            match fs::symlink_metadata(&ancestor) {
                Ok(metadata) if Kind::at(&ancestor, metadata.file_type()) == Some(Kind::Link) => {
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
    /// The files that keep later edits.
    pub(crate) kept_edits: Vec<PathBuf>,
    /// The entry of the files the undo replaced.
    pub(crate) replaced: Option<String>,
}

pub(super) fn entry_id(directory: &Path) -> String {
    directory
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// Every confirmed entry under the project, newest first.
pub(super) fn committed_entries(root: &Path) -> Result<Vec<SyncHistory>> {
    let folder = root.join(FOLDER);
    if !folder.is_dir() {
        return Ok(Vec::new());
    }
    older::take_over(root, &folder)?;
    let entries =
        fs::read_dir(&folder).with_context(|| format!("Failed to read {}", folder.display()))?;
    let mut entries = entries
        .flatten()
        .filter_map(|entry| SyncHistory::open(entry.path()).ok())
        .filter(|entry| entry.record.committed_at.is_some() && entry.changed().next().is_some())
        .collect::<Vec<_>>();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.record.committed_at));
    Ok(entries)
}

/// A store and the texts of scripts by their paths.
type StoreWithScripts = (Vec<u8>, HashMap<PathBuf, Vec<u8>>);

/// The `store` as the newest command found it that is no push and took out of
/// it what `held_it` tells, with the scripts that went with that.
pub(super) fn before_taken_out(
    root: &Path,
    store: &Path,
    held_it: impl Fn(&[u8]) -> bool,
) -> Result<Option<StoreWithScripts>> {
    let entries = committed_entries(root)?;
    let pieces = KeptPieces::of(&entries);
    let now = read_file_if_present(&root.join(store))?;
    for entry in entries.iter().filter(|entry| !entry.is_push()) {
        let Some([Some(before), after]) = entry.record.files.get(store) else {
            continue;
        };
        let whole = |held: &Held| pieces.whole(held, now.as_deref());
        let Some(held) = whole(before).filter(|held| held_it(held)) else {
            continue;
        };
        if after
            .as_ref()
            .and_then(whole)
            .is_some_and(|after| held_it(&after))
        {
            continue;
        }
        let scripts = entry.changed().filter_map(|(path, sides)| match sides {
            [Some(text), None] if is_source_path(path) => {
                Some((path.clone(), pieces.whole(text, None)?))
            }
            _ => None,
        });
        return Ok(Some((held, scripts.collect())));
    }
    Ok(None)
}

/// Whether the entry at `at` is a step that `latest` may take back.
fn in_force(entries: &[SyncHistory], at: usize) -> bool {
    let record = &entries[at].record;
    !record.undone
        && record.undid.is_empty()
        && !record.carries
        && !carries_a_command(entries, at)
        && !carries_an_undo(entries, at)
}

/// Whether the entry at `at` is a push that brought Studio nothing but scripts
/// as the command before it left them: that one's entry takes back all of it.
fn carries_a_command(entries: &[SyncHistory], at: usize) -> bool {
    let command = (entries[at + 1..].iter()).find(|entry| !entry.is_push());
    entries[at].is_push()
        && command.is_some_and(|command| {
            entries[at].changed().all(|(path, [_, after])| {
                let left = command.changed().find(|(left, _)| *left == path);
                !is_store_path(path) && left.is_some_and(|(_, [_, left])| left == after)
            })
        })
}

/// Whether the entry at `at` is a push that brought Studio what an undo left
/// in the files. It may have written the store of a script that came or went.
fn carries_an_undo(entries: &[SyncHistory], at: usize) -> bool {
    if entries[at].record.operation != "ps" {
        return false;
    }
    let (mut undo, mut stores) = (None, Vec::new());
    for (path, [_, after]) in entries[at].changed() {
        let changes = |entry: &SyncHistory| {
            (entry.record.files.get(path)).is_some_and(|[before, after]| before != after)
        };
        let older = &entries[at + 1..];
        let before = older.iter().position(changes);
        let left = before.is_some_and(|before| {
            let record = &older[before].record;
            !record.undid.is_empty() && record.files[path][1] == *after
        });
        if left {
            undo = before.min(undo.or(before));
        } else if is_store_path(path) {
            stores.extend(before);
        } else {
            return false;
        }
    }
    undo.is_some_and(|undo| stores.iter().all(|store| *store > undo))
}

/// The place among `entries` of the one `id` names; `latest` is the newest
/// for `source` that is not undone.
fn entry_at(entries: &[SyncHistory], root: &Path, source: &Path, id: &str) -> Result<usize> {
    let source = absolutize_under(root, source);
    let source = source.strip_prefix(root)?;
    if id == "latest" {
        return (0..entries.len())
            .find(|at| entries[*at].record.source == source && in_force(entries, *at))
            .context("The history holds nothing to undo; `rbx rev --list` shows it");
    }
    let at = entries
        .iter()
        .position(|entry| entry_id(&entry.directory) == id)
        .with_context(|| format!(
            "The history has no finished entry {id}; `rbx rev --list` shows the entries, and `latest` is the newest that is not undone"
        ))?;
    anyhow::ensure!(
        entries[at].record.source == source,
        "Sync history belongs to a different source root"
    );
    Ok(at)
}

/// The place among `entries` of the newest not undone that changed a file
/// `of_it`, which messages call `named`.
fn newest_change(
    entries: &[SyncHistory],
    named: &str,
    of_it: impl Fn(&Path) -> bool,
) -> Result<usize> {
    let changes =
        |at: &usize| entries[*at].changed().any(|(path, _)| of_it(path)) && in_force(entries, *at);
    (0..entries.len()).find(changes).with_context(|| {
        format!(
            "The history holds no command to undo that changed {named}; `rbx rev --list` shows what it holds"
        )
    })
}

/// The newest entry not undone that changed the store at `store`.
pub(crate) fn newest_change_of(root: &Path, store: &Path) -> Result<String> {
    let entries = committed_entries(root)?;
    let at = newest_change(&entries, &conflict_path(store), |path| path == store)?;
    Ok(entry_id(&entries[at].directory))
}

/// The scripts the history holds under a project that has them no more.
pub(crate) fn removed_scripts(root: &Path) -> Result<BTreeSet<PathBuf>> {
    let entries = committed_entries(root)?;
    let changed = entries.iter().flat_map(SyncHistory::changed);
    let gone = changed.filter(|(path, [before, _])| {
        before.is_some() && is_source_path(path) && !root.join(path).exists()
    });
    Ok(gone.map(|(path, _)| path.clone()).collect())
}

/// What the entries keep, taken together to whole files.
pub(super) struct KeptPieces<'a> {
    entries: &'a [SyncHistory],
    /// Those of other commands that kept a piece the `entries` lack.
    others: RefCell<Vec<SyncHistory>>,
    packs: RefCell<HashMap<PathBuf, File>>,
}

impl<'a> KeptPieces<'a> {
    pub(super) fn of(entries: &'a [SyncHistory]) -> Self {
        Self {
            entries,
            others: RefCell::default(),
            packs: RefCell::default(),
        }
    }

    fn piece(&self, id: PieceId) -> Option<Vec<u8>> {
        let mut others = self.others.borrow_mut();
        let mut known = self.entries.iter().chain(others.iter());
        let known = known.find_map(|entry| self.piece_of(entry, id));
        known.or_else(|| {
            let (entry, bytes) = self.piece_elsewhere(id)?;
            others.push(entry);
            Some(bytes)
        })
    }

    fn piece_of(&self, entry: &SyncHistory, id: PieceId) -> Option<Vec<u8>> {
        let (at, len) = *entry.record.pieces.get(&id)?;
        let mut packs = self.packs.borrow_mut();
        let pack = match packs.entry(entry.directory.clone()) {
            std::collections::hash_map::Entry::Occupied(pack) => pack.into_mut(),
            std::collections::hash_map::Entry::Vacant(pack) => {
                pack.insert(File::open(entry.directory.join(PIECES)).ok()?)
            }
        };
        let mut bytes = Vec::new();
        pack.seek(SeekFrom::Start(at)).ok()?;
        pack.take(len).read_to_end(&mut bytes).ok()?;
        (piece_id(&bytes) == id).then_some(bytes)
    }

    /// The piece from the newest other entry with it: a command that changed
    /// the file since has kept what it replaced there.
    fn piece_elsewhere(&self, id: PieceId) -> Option<(SyncHistory, Vec<u8>)> {
        let folder = self.entries.first()?.directory.parent()?;
        let entries = fs::read_dir(folder).ok()?.flatten();
        let mut directories = entries.map(|entry| entry.path()).collect::<Vec<_>>();
        directories.retain(|path| self.entries.iter().all(|entry| entry.directory != *path));
        directories.sort_unstable_by(|left, right| right.cmp(left));
        directories.into_iter().find_map(|directory| {
            let entry = SyncHistory::open(directory).ok()?;
            let bytes = self.piece_of(&entry, id)?;
            Some((entry, bytes))
        })
    }

    /// The whole file `held` names, with the pieces its path still has `now`.
    pub(super) fn whole<'b>(
        &self,
        held_then: &Held,
        now: impl IntoIterator<Item = &'b [u8]>,
    ) -> Option<Vec<u8>> {
        let there = now.into_iter().flat_map(|bytes| held(bytes).1);
        let there = there.collect::<HashMap<_, _>>();
        let piece = |id: PieceId| match there.get(&id) {
            Some(bytes) => Some(bytes.to_vec()),
            None => self.piece(id),
        };
        match held_then {
            Held::File(id) => piece(*id),
            Held::Store(id) => {
                let mut bytes = piece(*id)?;
                for frame in listed_frames(&bytes).ok()? {
                    bytes.extend(piece(frame)?);
                }
                Some(bytes)
            }
            Held::Link(_) => None,
        }
    }
}

/// The name that the script the entry at `from` left at `path` has by now.
fn present_name(entries: &[SyncHistory], from: usize, path: &Path) -> PathBuf {
    let later = entries[..from].iter().rev();
    later.fold(path.to_path_buf(), |at, entry| {
        entry.moved(&at, 0).cloned().unwrap_or(at)
    })
}

/// One project file as an entry holds it from before its command.
#[derive(Debug)]
pub(crate) struct SyncEntryFile {
    pub(crate) id: String,
    pub(crate) command: String,
    pub(crate) time: String,
    pub(crate) path: PathBuf,
    pub(crate) bytes: Vec<u8>,
    /// What does not come back, or goes, with these bytes alone.
    pub(crate) note: Option<String>,
}

/// What the entry at `at` holds of the file `saved`, for the file `path`.
fn saved_file(
    root: &Path,
    entries: &[SyncHistory],
    at: usize,
    saved: &Path,
    path: PathBuf,
) -> Result<SyncEntryFile> {
    validate_paths(root, &[saved.to_path_buf(), path.clone()])?;
    let entry = &entries[at];
    let shown = conflict_path(saved);
    let id = entry_id(&entry.directory);
    let Some([before, after]) = entry.record.files.get(saved) else {
        bail!(
            "History entry {id} holds no file {shown}; `rbx rev --list` names the files of each entry"
        );
    };
    let now = read_file_if_present(&root.join(&path))?;
    let edited_since = (now.as_deref()).is_some_and(|now| Some(held(now).0) != *after);
    let Some(before) = before else {
        let name = entry.name();
        if edited_since {
            bail!("{shown} is new since {name} and was edited after it; `rbx br` removes it");
        }
        bail!("{shown} is new since {name}; `rbx rev --sync {id}` takes that command back whole");
    };
    let bytes = (KeptPieces::of(entries).whole(before, now.as_deref())).with_context(|| {
        format!(
            "The history no longer holds all of what {shown} held before {}",
            entry.name()
        )
    })?;
    let with_store = after.is_none() && entry.changed().any(|(path, _)| is_store_path(path));
    let note = if edited_since {
        Some(
            "The file also held later edits; they went with the old text, and `undo` brings them back"
                .to_string(),
        )
    } else if now.is_none() && with_store {
        Some(format!(
            "Only the script's text came back; `rbx rev --sync {id}` also brings back its attributes and children"
        ))
    } else {
        None
    };
    Ok(SyncEntryFile {
        id,
        command: entry.record.operation.clone(),
        time: entry.time(),
        path,
        bytes,
        note,
    })
}

/// What `relative`, by the name it had then or has now, held before the
/// command of the entry `id`.
pub(crate) fn sync_entry_file(
    root: &Path,
    source: &Path,
    id: &str,
    relative: &Path,
) -> Result<SyncEntryFile> {
    let entries = committed_entries(root)?;
    let at = entry_at(&entries, root, source, id)?;
    let files = entries[at].changed().map(|(path, _)| path);
    let moved = files
        .into_iter()
        .find(|path| path.as_path() != relative && present_name(&entries, at, path) == relative);
    let saved = moved.map_or(relative, PathBuf::as_path);
    let present = present_name(&entries, at, saved);
    let path = if root.join(&present).is_file() {
        present
    } else {
        saved.to_path_buf()
    };
    saved_file(root, &entries, at, saved, path)
}

/// What `rbx rev --path` brings back: the text `path` held before the last
/// command that changed it, for the place the script has now. None where no
/// entry holds it, or where the push at `pushed` saved it later.
pub(crate) fn text_before_last_change(
    root: &Path,
    path: &Path,
    pushed: Option<u128>,
) -> Result<Option<SyncEntryFile>> {
    let entries = committed_entries(root)?;
    let holds = |path: &Path| -> Result<_> {
        Ok(read_file_if_present(&root.join(path))?.map(|bytes| held(&bytes).0))
    };
    let (mut name, mut now) = (path.to_path_buf(), holds(path)?);
    let gone = |entry: &SyncHistory| matches!(entry.record.files.get(path), Some([Some(_), None]));
    if now.is_none()
        && let Some(at) = entries.iter().position(gone)
    {
        name = present_name(&entries, at + 1, path);
        now = holds(&name)?;
    }
    let mut target = name.clone();
    if now.is_none()
        && let Some(left) = (entries.iter()).find_map(|entry| entry.record.files.get(&name))
        && left[1].is_some()
    {
        let scripts = storage::source_folders(root)
            .into_iter()
            .flat_map(WalkDir::new)
            .flatten()
            .filter_map(|entry| Some(entry.path().strip_prefix(root).ok()?.to_path_buf()))
            .filter(|script| {
                is_source_path(script) && holds(script).is_ok_and(|held| held == left[1])
            });
        if let Some(moved) = scripts.min_by_key(|script| script.file_name() != name.file_name()) {
            (target, now) = (moved, left[1].clone());
        }
    }
    let studio = entries.iter().position(|entry| {
        entry.record.operation == "ps" && entry.changed().any(|(path, _)| *path == name)
    });
    let mut command = None;
    for (at, entry) in entries.iter().enumerate() {
        let changed = entry.record.operation != "ps"
            && (entry.record.files.get(&name)).is_some_and(|[before, after]| before != after);
        if !changed {
            continue;
        }
        if let Some(from) = entry.moved(&name, 1) {
            name.clone_from(from);
            continue;
        }
        command = Some(at);
        break;
    }
    let as_left = |at: usize| entries[at].record.files[&name][1] == now;
    let at = match (command, studio) {
        (Some(command), Some(studio)) if studio < command && !as_left(command) => studio,
        (Some(at), _) | (None, Some(at)) => at,
        (None, None) => return Ok(None),
    };
    let held_before = now.is_some() && as_left(at) && Some(at) == command;
    let committed = entries[at].record.committed_at.unwrap_or(0) / 1_000_000;
    if !held_before && pushed.is_some_and(|pushed| pushed > u128::from(committed)) {
        return Ok(None);
    }
    saved_file(root, &entries, at, &name, target).map(Some)
}

/// The last command that changed one instance.
pub(crate) struct InstanceChange {
    pub(crate) id: String,
    pub(crate) command: String,
    pub(crate) committed_ms: u128,
    /// What the store and the instance's script held before it. None where the
    /// command changed the script alone.
    pub(crate) before: Option<InstanceBefore>,
}

pub(crate) struct InstanceBefore {
    pub(crate) store: PathBuf,
    pub(crate) document: SettingsBytecode,
    pub(crate) script: Option<(PathBuf, Option<Vec<u8>>)>,
}

/// The last command that changed the instance `settings_id`, whose script is
/// at `script` now.
pub(crate) fn last_change_of_instance(
    root: &Path,
    settings_id: &str,
    script: Option<&Path>,
) -> Result<Option<InstanceChange>> {
    let entries = committed_entries(root)?;
    let undo = Undo::of(root, &entries);
    for (at, entry) in entries.iter().enumerate() {
        let mut before = None;
        for (path, [_, after]) in entry.changed().filter(|(path, _)| is_store_path(path)) {
            let now = read_file_if_present(&root.join(path))?;
            let left = (after.as_ref())
                .map(|after| undo.whole(entry, path, after, now.as_deref()))
                .transpose()?;
            let found = undo.found(at, path, now.as_deref(), left.as_deref())?;
            let [found, left] = [found, left].map(|store| {
                let store = store.as_deref().map(decode_settings_bytecode);
                store.transpose().map(Option::unwrap_or_default)
            });
            let (found, left) = (found?, left?);
            let same = restore_history_item(&left, &found, settings_id, None, false)
                .is_ok_and(|(_, change)| change == HistoryStoreRestore::Unchanged);
            if same {
                continue;
            }
            let script = script_of(&found, &root.join(path), settings_id);
            let script = script.map(|script| {
                let script = script.strip_prefix(root)?.to_path_buf();
                let sides = entry.changed().find(|(path, _)| **path == script);
                let text = sides.and_then(|(_, [before, _])| before.as_ref());
                let text = text.map(|text| {
                    let now = read_file_if_present(&root.join(&script))?;
                    undo.whole(entry, &script, text, now.as_deref())
                });
                Ok::<_, anyhow::Error>((script, text.transpose()?))
            });
            before = Some(InstanceBefore {
                store: path.clone(),
                script: script.transpose()?,
                document: found,
            });
            break;
        }
        let rewritten = |script| entry.changed().any(|(path, _)| path == script);
        if before.is_some() || script.is_some_and(rewritten) {
            return Ok(Some(InstanceChange {
                id: entry_id(&entry.directory),
                command: entry.record.operation.clone(),
                committed_ms: u128::from(entry.record.committed_at.unwrap_or(0) / 1_000_000),
                before,
            }));
        }
    }
    Ok(None)
}

/// Keeps every other command from changing the project's files.
fn lock_project(root: &Path) -> Result<impl Drop> {
    let stores = storage::store_files(root)?;
    let stores = acquire_settings_file_locks(stores.iter().map(PathBuf::as_path))?;
    let scripts = project_access::edit_scripts(root)?;
    Ok(OnDrop::new(move || drop((scripts, stores))))
}

pub(crate) fn revert_sync(root: &Path, source: &Path, id: &str) -> Result<RevertedSync> {
    let entry = |entries: &[SyncHistory]| entry_at(entries, root, source, id);
    revert(root, source, entry, id == "latest")
}

/// Takes back the newest entry that changed one of the `files` and folders of
/// `service`.
pub(crate) fn revert_service(
    root: &Path,
    source: &Path,
    (service, files): (&str, &[PathBuf]),
) -> Result<RevertedSync> {
    let of_it = |path: &Path| {
        let path = root.join(path);
        files.iter().any(|file| path.starts_with(file))
    };
    let entry = |entries: &[SyncHistory]| newest_change(entries, service, of_it);
    revert(root, source, entry, true)
}

/// Takes back the entry at the place that `entry` gives, and where that is
/// the `newest`, the next one that has something to take back.
fn revert(
    root: &Path,
    source: &Path,
    entry: impl Fn(&[SyncHistory]) -> Result<usize>,
    newest: bool,
) -> Result<RevertedSync> {
    let _locks = lock_project(root)?;
    let mut entries = committed_entries(root)?;
    loop {
        let at = entry(&entries)?;
        let entry = &entries[at];
        let (entry_id, command) = (entry_id(&entry.directory), entry.record.operation.clone());
        if entry.record.undone {
            let undo = entries
                .iter()
                .find(|undo| !undo.record.undone && undo.record.undid.contains(&entry_id));
            let undo = undo.map(|undo| self::entry_id(&undo.directory));
            bail!(
                "{} is already undone{}",
                entry.name(),
                undo.map_or_else(String::new, |undo| format!(
                    "; `rbx rev --sync {undo}` does it again"
                ))
            );
        }
        let mut undo = Undo::of(root, &entries);
        undo.take_back(at)?;
        let (state, kept_edits) = undo.into_changes();
        // What another undo brought back already is no step of its own.
        if state.0.is_empty() && state.1.is_empty() && newest {
            mark_undone(&mut entries, &entry_id, true)?;
            continue;
        }
        let undone = std::slice::from_ref(&entry_id);
        let (paths, replaced) = apply_undo(root, source, &mut entries, undone, state)?;
        return Ok(RevertedSync {
            id: entry_id,
            command,
            paths,
            kept_edits,
            replaced,
        });
    }
}

/// The rows of the entries, the newest first.
pub(crate) fn history_list(root: &Path, source: &Path, limit: usize) -> Result<Value> {
    let source = absolutize_under(root, source);
    let mut entries = committed_entries(root)?;
    entries.retain(|entry| source.strip_prefix(root) == Ok(&entry.record.source));
    let total = entries.len();
    let rows = entries.iter().take(limit).map(SyncHistory::row);
    let mut output = json!({"ok": true, "entries": rows.collect::<Vec<_>>(), "total": total});
    if total > limit {
        output["next"] = json!(format!("rbx rev --list --limit {total}"));
    }
    Ok(output)
}

/// The answer of `history_list` as lines: each entry after its day.
pub(crate) fn history_lines(list: &Value) -> String {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    let words = |value: &Value| {
        let words = value.as_array().into_iter().flatten().map(text);
        words.collect::<Vec<_>>()
    };
    let (mut lines, mut today) = (Vec::new(), String::new());
    let entries = list["entries"].as_array().into_iter().flatten();
    for entry in entries.clone() {
        let time = text(&entry["time"]);
        let (day, time) = time.split_once('T').unwrap_or_default();
        if day != today {
            today = day.to_string();
            lines.push(format!("{day} UTC"));
        }
        let mut files = words(&entry["files"]);
        if let Some(count) = entry["fileCount"].as_u64() {
            files.push(format!("{} more", count - files.len() as u64));
        }
        let mut line = vec![
            text(&entry["id"]),
            time.trim_end_matches('Z').to_string(),
            text(&entry["command"]),
            files.join(", "),
        ];
        line.retain(|part| !part.is_empty());
        let mut line = line.join(" ");
        if entry["undone"] == json!(true) {
            line += " (undone)";
        }
        let undid = words(&entry["undid"]);
        if !undid.is_empty() {
            line += &format!(" (undid {})", undid.join(", "));
        }
        lines.push(line);
    }
    if lines.is_empty() {
        lines.push("the history holds nothing yet".into());
    }
    if let Some(next) = list["next"].as_str() {
        let older = list["total"].as_u64().unwrap_or(0) - entries.count() as u64;
        lines.push(format!("{older} older: {next}"));
    }
    lines.join("\n")
}

/// Checks the undo of every entry from the newest through `id` and, with
/// `apply`, carries it out as one change.
pub(crate) fn undo_through(
    root: &Path,
    source: &Path,
    id: &str,
    apply: bool,
) -> Result<(Value, Vec<PathBuf>)> {
    let _locks = lock_project(root)?;
    let mut entries = committed_entries(root)?;
    let last = entry_at(&entries, root, source, id)?;
    anyhow::ensure!(
        in_force(&entries, last),
        "No entry to undo has this ID; `rbx rev --list` shows them"
    );
    let chain = (0..=last)
        .filter(|at| {
            in_force(&entries, *at) && entries[*at].record.source == entries[last].record.source
        })
        .collect::<Vec<_>>();
    let ids = (chain.iter())
        .map(|at| entry_id(&entries[*at].directory))
        .collect::<Vec<_>>();
    let rows = chain
        .iter()
        .map(|at| entries[*at].row())
        .collect::<Vec<_>>();
    let mut output = json!({"ok":true,"entries":rows,"applied":false});
    let preview = entries[last].directory.join("preview.rmp");
    let times = chain.iter().map(|at| entries[*at].record.committed_at);
    let encoded = rmp_serde::to_vec(&ids.iter().zip(times).collect::<Vec<_>>())?;
    if apply && fs::read(&preview).ok().as_ref() != Some(&encoded) {
        output["ok"] = json!(false);
        output["reason"] = json!("No matching preview for this chain. No files were changed.");
        output["next"] = json!(format!("rbx rev --preview {id}"));
        return Ok((output, Vec::new()));
    }
    let mut undo = Undo::of(root, &entries);
    for at in chain {
        if let Err(error) = undo.take_back(at) {
            let blocked = entry_id(&entries[at].directory);
            if apply {
                bail!("Cannot undo {blocked}: {error:#}. Run `rbx rev --preview {id}`");
            }
            output["ok"] = json!(false);
            output["blockedBy"] = json!(blocked);
            output["reason"] = json!(format!("{error:#}"));
            return Ok((output, Vec::new()));
        }
    }
    let mut paths = Vec::new();
    if apply {
        let (state, _) = undo.into_changes();
        let replaced;
        (paths, replaced) = apply_undo(root, source, &mut entries, &ids, state)?;
        if let Some(replaced) = replaced {
            output["undo"] = json!(format!("rbx rev --sync {replaced}"));
        }
        output["applied"] = json!(true);
    } else {
        atomic_write_file(&preview, &encoded)?;
    }
    Ok((output, paths))
}

/// `store` with nothing but its service.
fn bare_store(store: &[u8]) -> Result<Vec<u8>> {
    let mut store = decode_settings_bytecode(store)?;
    store.instances.truncate(1);
    for service in &mut store.instances {
        service.properties.clear();
        service.attributes.clear();
    }
    encode_settings_bytecode(&store)
}

/// Takes entries back one after another, the newest first.
struct Undo<'a> {
    root: &'a Path,
    kept: KeptPieces<'a>,
    /// What the files that change hold then, over what the disk holds.
    state: BTreeMap<PathBuf, Option<Vec<u8>>>,
    /// The links that come back, with what they lead to.
    links: BTreeMap<PathBuf, PathBuf>,
    /// The files that keep later edits.
    kept_edits: Vec<PathBuf>,
}

/// What an undo changes: the files, and the links that come back.
type Changes = (
    BTreeMap<PathBuf, Option<Vec<u8>>>,
    BTreeMap<PathBuf, PathBuf>,
);

/// What `path` holds, which can be a part of a project file, by what `file`
/// gives for the files.
fn held_by(
    root: &Path,
    path: &Path,
    file: impl Fn(&Path) -> Result<Option<Vec<u8>>>,
) -> Result<Option<Vec<u8>>> {
    let Some((project, service)) = config::project_part(path) else {
        return file(path);
    };
    let text = file(project)?.with_context(|| format!("{} is gone", project.display()))?;
    let text = std::str::from_utf8(&text)?;
    config::part_of_text(&root.join(project), text, service).map(Some)
}

impl<'a> Undo<'a> {
    fn of(root: &'a Path, entries: &'a [SyncHistory]) -> Self {
        Self {
            root,
            kept: KeptPieces::of(entries),
            state: BTreeMap::new(),
            links: BTreeMap::new(),
            kept_edits: Vec::new(),
        }
    }

    fn into_changes(self) -> (Changes, Vec<PathBuf>) {
        ((self.state, self.links), self.kept_edits)
    }

    fn on_disk(&self, path: &Path) -> Result<Option<Vec<u8>>> {
        held_by(self.root, path, |path| {
            read_file_if_present(&self.root.join(path))
        })
    }

    /// What `path` holds after the entries that are taken back already.
    fn held_now(&self, path: &Path) -> Result<Option<Vec<u8>>> {
        held_by(self.root, path, |path| match self.state.get(path) {
            Some(bytes) => Ok(bytes.clone()),
            None => self.on_disk(path),
        })
    }

    /// Puts the project files in place of their parts in `back`.
    fn with_project_files(&self, back: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) -> Result<()> {
        let parts = back
            .keys()
            .filter(|path| config::project_part(path).is_some());
        let mut files = BTreeMap::<PathBuf, Vec<(String, Option<Value>)>>::new();
        for path in parts.cloned().collect::<Vec<_>>() {
            let part = back.remove(&path).flatten();
            let part = part.map(|part| serde_json::from_slice(&part)).transpose()?;
            if let Some((file, service)) = config::project_part(&path) {
                let parts = files.entry(file.to_path_buf()).or_default();
                parts.push((service.to_string(), part));
            }
        }
        for (file, parts) in files {
            let now = match back.get(&file) {
                Some(bytes) => bytes.clone(),
                None => self.held_now(&file)?,
            };
            let now = now.with_context(|| format!("{} is gone", file.display()))?;
            let parts = parts.iter().map(|(name, part)| (&**name, part.clone()));
            let text = std::str::from_utf8(&now)?;
            let place = self.root.join(&file);
            let then = config::text_with_parts(&place, text, &parts.collect::<Vec<_>>(), true)?;
            if then != text {
                back.insert(file, Some(then.into_bytes()));
            }
        }
        Ok(())
    }

    fn take_back(&mut self, at: usize) -> Result<()> {
        let entry = &self.kept.entries[at];
        let changed = entry.changed().map(|(path, _)| path.clone());
        validate_paths(self.root, &changed.collect::<Vec<_>>())?;
        // The disk may take the old name of a file for one that the command
        // gave it in other letter case.
        let written = entry.changed().filter(|(_, [_, after])| after.is_some());
        let written = written
            .map(|(path, _)| case_folded_path_key(path))
            .collect::<HashSet<_>>();
        let (mut back, mut edited) = (BTreeMap::new(), Vec::new());
        let mut beside = false;
        for (path, sides) in entry.changed() {
            let place = self.root.join(path);
            let is_gone =
                || self.state.get(path) == Some(&None) || place.symlink_metadata().is_err();
            match sides {
                [Some(Held::Link(target)), None] if is_gone() => {
                    self.links.insert(path.clone(), target.clone());
                    continue;
                }
                [None, Some(Held::Link(target))]
                    if fs::read_link(&place).is_ok_and(|now| now == *target) =>
                {
                    back.insert(path.clone(), None);
                    continue;
                }
                _ => {}
            }
            if sides
                .iter()
                .flatten()
                .any(|side| matches!(side, Held::Link(_)))
            {
                bail!(
                    "{} changed the link {}, which `rev` does not put back; restore it by hand",
                    entry.name(),
                    conflict_path(path)
                );
            }
            // A part of a project file that gives nothing is no part.
            let nothing = config::project_part(path).map(|_| held(b"{}").0);
            let [before, after] = [0, 1].map(|side| sides[side].clone().or(nothing.clone()));
            let now = if after.is_none() && written.contains(&case_folded_path_key(path)) {
                None
            } else {
                self.held_now(path)?
            };
            let holds = now.as_deref().map(|bytes| held(bytes).0);
            if holds == after {
                beside |= entry.record.studio.contains_key(path);
                let bytes = self.found(at, path, now.as_deref(), now.as_deref())?;
                back.insert(path.clone(), bytes);
            } else if holds != before && !self.is_emptied(entry, path, now.as_deref())? {
                edited.push(path.clone());
            }
        }
        if !edited.is_empty() || beside {
            back = self.taken_from_under_edits(at, &edited)?;
            for path in &edited {
                let file = config::project_part(path).map_or(&**path, |(file, _)| file);
                let named = match entry.moved(path, 1) {
                    Some(from) => from.clone(),
                    None => present_name(self.kept.entries, at, file),
                };
                if !self.kept_edits.contains(&named) {
                    self.kept_edits.push(named);
                }
            }
        }
        self.with_project_files(&mut back)?;
        self.state.extend(back);
        Ok(())
    }

    /// Whether the store that `entry` made at `path` has nothing left but its
    /// service, with no value that the entry did not give it.
    fn is_emptied(&self, entry: &SyncHistory, path: &Path, now: Option<&[u8]>) -> Result<bool> {
        let ([None, Some(made)], Some(now), true) =
            (&entry.record.files[path], now, is_store_path(path))
        else {
            return Ok(false);
        };
        let left = decode_settings_bytecode(now)?.instances;
        let [service] = &left[..] else {
            return Ok(false);
        };
        let made = decode_settings_bytecode(&self.whole(entry, path, made, Some(now))?)?;
        Ok(
            service.properties.is_empty() && service.attributes.is_empty()
                || (made.instances.first()).is_some_and(|made| {
                    made.properties == service.properties && made.attributes == service.attributes
                }),
        )
    }

    /// What the command of the entry at `at` found at `path`. A push found
    /// Studio's store, with the ids of that session; it gets those the file had
    /// before the edits that were pushed, or of `left`, what the push left there.
    fn found(
        &self,
        at: usize,
        path: &Path,
        now: Option<&[u8]>,
        left: Option<&[u8]>,
    ) -> Result<Option<Vec<u8>>> {
        let entry = &self.kept.entries[at];
        let Some(before) = &entry.record.files[path][0] else {
            // To a sync that had a store, one that is gone says nothing of
            // what the command made in its service.
            let left = now.filter(|_| is_store_path(path));
            let synced = left.is_some() && {
                let sync = latest_sync(self.root)?;
                sync.is_some_and(|sync| sync.hashes.contains_key(path))
            };
            return left.filter(|_| synced).map(bare_store).transpose();
        };
        let before = self.whole(entry, path, before, now)?;
        let Some(left) = left.filter(|_| entry.is_push() && is_store_path(path)) else {
            return Ok(Some(before));
        };
        let unedited = self.before_edits(at, path);
        let unedited = unedited.and_then(|held| self.kept.whole(held, now));
        let reference = unedited.unwrap_or_else(|| left.to_vec());
        Ok(Some(
            match align_settings_bytes_to_reference(&reference, &before)? {
                SettingsAlignment::Equivalent => reference,
                SettingsAlignment::Changed(aligned) => {
                    // A pull takes what else Studio's copy tells of the same
                    // instances; the undo leaves it out as the files did.
                    let [files, found] =
                        [&reference, &aligned].map(|store| decode_settings_bytecode(store));
                    match crate::settings::equivalence::settings_documents_equivalent(
                        &files?, &found?,
                    ) {
                        true => reference,
                        false => {
                            super::studio_order::named_as(&reference, &aligned)?.unwrap_or(aligned)
                        }
                    }
                }
            },
        ))
    }

    /// What the file at `path` held before the edits that the push at `at`
    /// sent, as far back as one entry begins where the one before it ended.
    fn before_edits(&self, at: usize, path: &Path) -> Option<&Held> {
        let entries = self.kept.entries;
        let edits = entries[at + 1..].iter();
        let edits = edits.take_while(|entry| {
            let synced = ["pl", "lon"].contains(&entry.record.operation.as_str());
            let synced = synced || entry.is_push();
            !(synced && entry.record.files.contains_key(path))
        });
        let record = &entries[at].record;
        let pushed = (record.sent.get(path)).or(record.files[path][1].as_ref());
        edits.fold(pushed, |held, entry| match entry.record.files.get(path) {
            Some([before, after]) if after.as_ref() == held => before.as_ref(),
            _ => held,
        })
    }

    fn whole(
        &self,
        entry: &SyncHistory,
        path: &Path,
        held: &Held,
        now: Option<&[u8]>,
    ) -> Result<Vec<u8>> {
        // What a push left is on the disk, also once the push is taken back.
        let file = config::project_part(path).map_or(path, |(file, _)| file);
        let taken_back = self.state.contains_key(file);
        let disk = taken_back.then(|| self.on_disk(path));
        let disk = disk.transpose()?.flatten();
        let there = now.into_iter().chain(disk.as_deref());
        self.kept.whole(held, there).with_context(|| {
            let shown = conflict_path(file);
            format!(
                "{} was not taken back: {shown} was changed outside rbx since, and the history does not hold all of what the command left there. {}",
                entry.name(),
                if is_store_path(path) || file != path {
                    format!("`git log -- {shown}` lists its committed versions")
                } else {
                    format!(
                        "`rbx rev --sync {} --path {shown}` puts back the whole text from before it, without those edits",
                        entry_id(&entry.directory)
                    )
                }
            )
        })
    }

    /// The files once the entry at `at` is taken back and what changed them
    /// since stays. The merge of a sync does that, with what the command left
    /// as the last sync and what it found as Studio.
    fn taken_from_under_edits(
        &self,
        at: usize,
        edited: &[PathBuf],
    ) -> Result<BTreeMap<PathBuf, Option<Vec<u8>>>> {
        let entry = &self.kept.entries[at];
        let created = |path: &&PathBuf| {
            matches!(entry.record.files[*path], [None, _])
                && entry.moved(path, 1).is_none()
                && config::project_part(path).is_none()
        };
        if let Some(path) = edited.iter().find(created) {
            let shown = conflict_path(path);
            let changed = if is_store_path(path) {
                shown.clone()
            } else {
                conflict_path(&present_name(self.kept.entries, at, path))
            };
            let line = format!("{changed}, which it created");
            return Err(self.refusal(at, &[line], "`rbx br` removes it"));
        }
        let mut left = BTreeMap::new();
        let later = self.kept.entries[..at].iter();
        for later in later.filter(|later| !later.is_push()) {
            left.extend(later.changed().map(|(path, [before, _])| (path, before)));
        }
        left.extend(entry.changed().map(|(path, [_, after])| (path, after)));
        left.extend(&entry.record.studio);
        let mut scopes = entry.changed().map(|(path, _)| path.clone());
        let mut scopes = scopes.by_ref().collect::<BTreeSet<_>>();
        for store in storage::store_files(self.root)? {
            let folder = storage::source_directory(&store);
            let touched = entry.changed().any(|(path, _)| {
                let path = self.root.join(path);
                path == store || path.starts_with(&folder)
            });
            if touched {
                let inside = [&store, &folder].into_iter();
                let inside = inside.filter_map(|path| path.strip_prefix(self.root).ok());
                scopes.extend(inside.map(Path::to_path_buf));
            }
        }
        let mut tops = Vec::<PathBuf>::new();
        for scope in scopes {
            if tops.last().is_none_or(|top| !scope.starts_with(top)) {
                tops.push(scope);
            }
        }
        let set = |snapshot: &mut ProjectSnapshot, path: &Path, bytes: Option<Vec<u8>>| {
            match bytes {
                Some(bytes) => {
                    let entry = SnapshotEntry::file(bytes);
                    snapshot.entries.insert(path.to_path_buf(), entry)
                }
                None => snapshot.entries.remove(path),
            };
        };
        let mut now = capture_snapshot(self.root, &tops)?;
        for (path, bytes) in &self.state {
            if selected(path, &tops) {
                set(&mut now, path, bytes.clone());
            }
        }
        for (path, _) in entry.changed() {
            if config::project_part(path).is_some() {
                set(&mut now, path, self.held_now(path)?);
            }
        }
        let bytes_now = |path: &Path| match now.entries.get(path) {
            Some(SnapshotEntry::File(bytes)) => Some(bytes.as_slice()),
            _ => None,
        };
        let whole = |path: &Path, side: &Option<Held>| {
            let side = side.as_ref();
            side.map(|held| self.whole(entry, path, held, bytes_now(path)))
                .transpose()
        };
        let mut base = now.clone();
        for (path, side) in left {
            if selected(path, &tops) {
                set(&mut base, path, whole(path, side)?);
            }
        }
        let mut found = base.clone();
        for (path, _) in entry.changed() {
            let left = match base.entries.get(path) {
                Some(SnapshotEntry::File(bytes)) => Some(bytes.as_slice()),
                _ => None,
            };
            let before = self.found(at, path, bytes_now(path), left)?;
            set(&mut found, path, before);
        }
        let _project = context::select_automation_for_thread(
            context::automation_runtime(),
            self.root.join(config::PROJECT_FILE_NAME),
            context::place_selector(),
        );
        let (merged, conflicts, _) = merge_snapshots_with_changes(
            Some(&base),
            &now,
            &found,
            ConflictPreference::None,
            None,
        )?;
        if !conflicts.is_empty() {
            let script = conflicts.iter().find(|conflict| {
                is_source_path(Path::new(&conflict.path))
                    && self.root.join(&conflict.path).is_file()
            });
            let by_hand = match script {
                Some(script) => format!(
                    "`rbx rev --sync {} --path {}` puts back that script's whole old text",
                    entry_id(&entry.directory),
                    script.path
                ),
                None => {
                    let path = Path::new(&conflicts[0].path);
                    let file = config::project_part(path).map_or(path, |(file, _)| file);
                    format!(
                        "`git log -- {}` lists its committed versions",
                        conflict_path(file)
                    )
                }
            };
            let lines = conflicts.iter().map(changed_again).collect::<Vec<_>>();
            return Err(self.refusal(at, &lines, &by_hand));
        }
        let paths = now.entries.keys().chain(merged.entries.keys());
        let mut back = BTreeMap::new();
        // The merge spells every store its own way.
        let left_alone =
            |path: &&PathBuf| is_store_path(path) && !entry.record.files.contains_key(*path);
        for path in paths.collect::<BTreeSet<_>>() {
            if left_alone(&path) {
                continue;
            }
            let after = merged.entries.get(path);
            match after {
                Some(SnapshotEntry::File(bytes)) if after != now.entries.get(path) => {
                    if is_store_path(path)
                        && let Some(now) = bytes_now(path)
                        && matches!(
                            align_settings_bytes_to_reference(now, bytes)?,
                            SettingsAlignment::Equivalent
                        )
                    {
                        continue;
                    }
                    back.insert(path.clone(), Some(bytes.to_vec()));
                }
                None if bytes_now(path).is_some() => {
                    back.insert(path.clone(), None);
                }
                _ => {}
            }
        }
        Ok(back)
    }

    fn refusal(&self, at: usize, lines: &[String], by_hand: &str) -> anyhow::Error {
        const SHOWN: usize = 8;
        let entry = &self.kept.entries[at];
        let id = entry_id(&entry.directory);
        let more = lines.len().saturating_sub(SHOWN);
        let mut lines = lines[..lines.len() - more].join("; ");
        if more > 0 {
            lines.push_str(&format!("; and {more} more"));
        }
        let since = (0..at).any(|at| in_force(self.kept.entries, at));
        let since = if since {
            format!("`rbx rev --preview {id}` checks taking back everything since it too, and ")
        } else {
            String::new()
        };
        anyhow::anyhow!(
            "{} was not taken back, because later edits changed the same: {lines}. {since}{by_hand}",
            entry.name()
        )
    }
}

/// What a later edit changed of what the command changed.
fn changed_again(conflict: &Conflict) -> String {
    let Some(instance) = &conflict.instance else {
        return conflict.path.clone();
    };
    let field = conflict.field.as_deref();
    let at = field.map_or_else(
        || instance.path.clone(),
        |field| format!("{} {field}", instance.path),
    );
    if conflict.base.is_none() && conflict.files.is_none() {
        return at;
    }
    let [left, now] =
        [&conflict.base, &conflict.files].map(|value| short_reconciliation_value(value.as_ref()));
    format!("{at}, which it left {left} and is now {now}")
}

/// Has the stores that an undo leaves alone refer to the instances of those it
/// brings back, in `state`, by their places there.
fn refer_to_brought_back(
    root: &Path,
    state: &mut BTreeMap<PathBuf, Option<Vec<u8>>>,
) -> Result<()> {
    let (mut edited, mut documents) = (BTreeMap::new(), BTreeMap::new());
    let (mut others, mut services) = (Vec::new(), HashSet::new());
    let mut beside = None;
    for file in storage::store_files(root)? {
        let Some(back) = state.get(file.strip_prefix(root)?) else {
            others.push(file);
            continue;
        };
        let (Some(now), Some(back)) = (read_file_if_present(&file)?, back) else {
            continue;
        };
        if same_structure_frame(&now, back) {
            continue;
        }
        let key = storage::store_key(&file).context("A store has no service name")?;
        services.extend(storage::store_service_name(&file));
        edited.insert(key.clone(), SettingsBytecode::decode_structure(&now)?);
        documents.insert(key, SettingsBytecode::decode_structure(back)?);
        beside = Some(file);
    }
    let Some(beside) = beside else {
        return Ok(());
    };
    let required = services.iter().map(|service| vec![service.clone()]);
    let referring = read_referring_stores(others.iter(), &services, &required.collect::<Vec<_>>())?;
    let mut stores = BTreeMap::new();
    for (key, store) in referring {
        documents.insert(key.clone(), store.document);
        stores.insert(key, (store.file, store.stored));
    }
    let edited = edited.iter().map(|(key, store)| (key.clone(), store));
    let placed = PlacedStores::beside(&beside);
    for key in follow_edited_references(&edited.collect(), &mut documents, &placed) {
        if let Some((file, stored)) = stores.get(&key) {
            let path = file.strip_prefix(root)?.to_path_buf();
            state.insert(path, Some(stored.encode(&documents[&key])?));
        }
    }
    Ok(())
}

/// Writes what an undo came to and marks the entries `undone`. Gives the
/// changed files and the entry of what they held.
fn apply_undo(
    root: &Path,
    source: &Path,
    entries: &mut [SyncHistory],
    undone: &[String],
    (mut state, links): Changes,
) -> Result<(Vec<PathBuf>, Option<String>)> {
    // A store that cannot be read is no reason to refuse the undo.
    if let Err(error) = refer_to_brought_back(root, &mut state) {
        log_global(
            3,
            format_args!("[renium] an undo leaves the references of other stores: {error:#}"),
        );
    }
    let (mut writes, mut removals) = (BTreeMap::new(), Vec::new());
    for (path, bytes) in state {
        let path = root.join(path);
        match bytes {
            Some(bytes) => {
                writes.insert(path, bytes);
            }
            None => removals.push(path),
        }
    }
    let gives_instances =
        |path: &PathBuf| !path.exists() || config::project_part(&path.join("Service")).is_some();
    let mapped = root.join("sourcemap.json").is_file()
        && (writes.keys().any(gives_instances)
            || removals.iter().any(|path| path.exists())
            || !links.is_empty());
    let folders = FolderSpellings::respell(&writes, &removals, &[]);
    let mut paths = folders.changed_paths(&writes, &removals);
    let mut replaced = None;
    let note = || -> Result<()> {
        for folder in storage::source_folders(root) {
            crate::bytecode::edit::prune_removed_source_dirs(&folder, &removals);
        }
        for (link, target) in &links {
            let link = root.join(link);
            let folder = link.parent().unwrap_or(root);
            make_folder(folder)?;
            super::replacement::create_symlink(target, &link, folder.join(target).is_dir())?;
            paths.push(link);
        }
        if !paths.is_empty()
            && let Some(directory) = context::running_entry(root)
        {
            let mut entry = SyncHistory::open(directory)?;
            let links = links.into_iter();
            let links = links.map(|(link, to)| (link, [None, Some((Held::Link(to), Vec::new()))]));
            entry.note(links.collect())?;
            entry.record.undid = undone.to_vec();
            entry.save()?;
            replaced = Some(entry.id()?);
        }
        for id in undone {
            mark_undone(entries, id, true)?;
        }
        Ok(())
    };
    as_undo(undone, || {
        folders.apply(&writes, &removals)?;
        note().context(
            "The undo is done and the files are restored, but the history could not note it. The next command does that; do not undo it again",
        )
    })?;
    if mapped {
        generate_project_sourcemap_at(root, &absolutize_under(root, source))?;
    }
    Ok((paths, replaced))
}

/// Notes that an entry is undone, or in force again: what it had undone is
/// then the other way round.
fn mark_undone(entries: &mut [SyncHistory], id: &str, undone: bool) -> Result<()> {
    let found = |entry: &&mut SyncHistory| entry_id(&entry.directory) == id;
    let Some(entry) = entries.iter_mut().find(found) else {
        return Ok(());
    };
    entry.record.undone = undone;
    entry.save()?;
    for id in entry.record.undid.clone() {
        mark_undone(entries, &id, !undone)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::support::{settings_document, settings_instance, temp_dir};

    fn snapshot(files: &[(&str, &[u8])]) -> ProjectSnapshot {
        ProjectSnapshot {
            entries: files
                .iter()
                .map(|(path, bytes)| (PathBuf::from(path), SnapshotEntry::file(bytes.to_vec())))
                .collect(),
        }
    }

    #[test]
    fn the_list_of_the_history_names_each_day_once() {
        let entry = |id: &str, time: &str, files: Value| json!({"id": id, "time": time, "command": "ps", "files": files});
        let mut many = entry(
            "1766770000000",
            "2026-12-26T18:00:01Z",
            json!(["src/A.luau"]),
        );
        many["fileCount"] = json!(12);
        many["undid"] = json!(["1766600000000"]);
        let mut old = entry("1766600000000-2", "2026-12-24T18:13:20Z", json!([]));
        old["undone"] = json!(true);
        let same = entry("1766760000000", "2026-12-26T15:00:00Z", json!(["a", "b"]));
        let list = json!({
            "entries": [many, same, old],
            "total": 40,
            "next": "rbx rev --list --limit 40",
        });
        let lines = [
            "2026-12-26 UTC",
            "1766770000000 18:00:01 ps src/A.luau, 11 more (undid 1766600000000)",
            "1766760000000 15:00:00 ps a, b",
            "2026-12-24 UTC",
            "1766600000000-2 18:13:20 ps (undone)",
            "37 older: rbx rev --list --limit 40",
        ];
        assert_eq!(history_lines(&list), lines.join("\n"));
        assert_eq!(
            history_lines(&json!({"entries": []})),
            "the history holds nothing yet"
        );
    }

    #[test]
    fn sync_history_restores_created_deleted_and_changed_files_without_touching_other_work() {
        let root = temp_dir("sync-history");
        fs::write(root.join("renium.project.jsonc"), br#"{"schemaVersion":1}"#).unwrap();
        config::load_project(Some(&root), None).unwrap();
        let before = snapshot(&[
            ("src/Workspace/A.luau", b"return 1"),
            ("src/Workspace/Deleted.luau", b"return 2"),
        ]);
        let mut after = snapshot(&[
            ("src/Workspace/A.luau", b"return 3"),
            ("src/Workspace/New.luau", b"return 4"),
        ]);
        let mut paths = before
            .entries
            .keys()
            .chain(after.entries.keys())
            .cloned()
            .collect();
        let mut history = SyncHistory::begin(&root, Path::new("src"), &before, &paths).unwrap();
        let pending: SyncHistoryRecord =
            rmp_serde::from_slice(&fs::read(history.directory.join(RECORD)).unwrap()).unwrap();
        assert!(pending.committed_at.is_none());
        let store = "instances/Workspace.renium";
        after.entries.extend(snapshot(&[(store, b"found")]).entries);
        let generated = snapshot(&[(store, b"written")]);
        let mut same = SyncHistory::begin(&root, Path::new("src"), &before, &paths).unwrap();
        let mut summary = Map::from_iter([("noops".to_string(), json!(2))]);
        same.commit_push(&after, &ProjectSnapshot::default(), &mut summary)
            .unwrap();
        assert!(!summary.contains_key("historyId") && !same.directory.exists());
        summary.insert("propertyUpdated".into(), json!(1));
        history
            .commit_push(&after, &generated, &mut summary)
            .unwrap();
        let id = summary["historyId"].as_str().unwrap().to_string();
        after.entries.extend(generated.entries);
        paths.insert(store.into());
        apply_snapshot_paths(&root, &paths, &after).unwrap();
        fs::write(root.join("src/Workspace/Other.luau"), b"return 'keep'").unwrap();
        let _running = context::run_as("rev");
        let changed = revert_sync(&root, &root.join("src"), &id).unwrap();
        assert_eq!(changed.id, id);
        assert_eq!(changed.paths.len(), 4);
        assert_eq!(fs::read(root.join(store)).unwrap(), b"found");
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
        let again = revert_sync(&root, Path::new("src"), &id)
            .unwrap_err()
            .to_string();
        assert!(again.contains(&changed.replaced.unwrap()), "{again}");
    }

    #[test]
    fn an_undo_knows_the_own_values_of_what_it_takes_back() -> Result<()> {
        let root = temp_dir("undo-own-values");
        let source = root.join("src");
        let store = Path::new("instances/Workspace.renium");
        let paths = HashSet::from([store.to_path_buf()]);
        let entry = || {
            let sides = [b"1", b"2"].map(|held| snapshot(&[(store.to_str().unwrap(), held)]));
            SyncHistory::begin(&root, &source, &sides[0], &paths)?
                .commit(&sides[1], &ProjectSnapshot::default())
        };
        let first = entry()?;
        let at = |name: &str| ("part".to_string(), name.to_string());
        let own = OwnOfStore {
            values: [(at("Size"), Some(json!(1)))].into(),
            synced: [(at("Color"), None)].into(),
            unknown: ["Shape".to_string()].into(),
            lacked: ["lamp".to_string()].into(),
        };
        SyncHistory::note_own(&root, &first, store, own.clone())?;
        let second = entry()?;
        let mut undo = SyncHistory::of_id(&root, &second)?;
        undo.record.undid.push(first.clone());
        undo.save()?;
        let is_own = |side: &OwnValues| side.get(store).is_some_and(|held| *held == own);
        assert_eq!(
            SyncHistory::own_values(&root, &first)
                .each_ref()
                .map(is_own),
            [true, false]
        );
        assert_eq!(
            SyncHistory::own_values(&root, &second)
                .each_ref()
                .map(is_own),
            [false, true]
        );
        Ok(())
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
        let (preview, _) = undo_through(&root, &source, &first, false)?;
        assert_eq!(preview["entries"].as_array().unwrap().len(), 2);
        assert_eq!(preview["entries"][0]["files"], json!([Path::new(file)]));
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
        let listing = history_list(&root, &source, 1)?;
        assert_eq!(listing["entries"].as_array().unwrap().len(), 1);
        assert_eq!(listing["total"], 3);
        let (refused, _) = undo_through(&root, &source, &first, true)?;
        assert_eq!(refused["ok"], false);
        assert_eq!(refused["entries"].as_array().unwrap().len(), 3);
        assert_eq!(fs::read(root.join(file))?, b"4");
        undo_through(&root, &source, &first, false)?;
        let (_, restored) = undo_through(&root, &source, &first, true)?;
        assert_eq!(restored, [root.join(file)]);
        assert_eq!(fs::read(root.join(file))?, b"1");
        fs::remove_dir_all(root)?;

        // A pull, then a push of the pulled store over what Studio changed
        // since, also where the push wrote the store once more.
        let store = "instances/Workspace.renium";
        let held = |values: [&str; 2]| {
            let value = |(at, value): (usize, &str)| {
                let id = format!("value{at}");
                let mut row = settings_instance(&id, &id, "StringValue", Some(0));
                row.properties.insert("Value".into(), json!(value));
                row
            };
            let service = settings_instance("root", "Workspace", "Workspace", None);
            let values = values.into_iter().enumerate().map(value);
            let document = settings_document(std::iter::once(service).chain(values).collect());
            Ok::<_, anyhow::Error>(snapshot(&[(store, &encode_settings_bytecode(&document)?)]))
        };
        for written in [None, Some(["pulled", "written"])] {
            let root = crate::tests::support::project_dir("undo-range-store");
            let source = root.join("src");
            let paths = HashSet::from([PathBuf::from(store)]);
            let mut pull = SyncHistory::begin(&root, &source, &held(["old", "same"])?, &paths)?;
            let pulled = held(["pulled", "same"])?;
            let first = pull.commit(&pulled, &ProjectSnapshot::default())?;
            let studio = held(["pulled", "Studio's"])?;
            let mut push = SyncHistory::begin(&root, &source, &studio, &paths)?;
            push.record.operation = "ps".into();
            let written = written.map(held).transpose()?.unwrap_or_default();
            push.commit(&pulled, &written)?;
            apply_snapshot_paths(&root, &paths, &pulled)?;
            if !written.entries.is_empty() {
                apply_snapshot_paths(&root, &paths, &written)?;
            }
            undo_through(&root, &source, &first, false)?;
            let (undone, _) = undo_through(&root, &source, &first, true)?;
            assert_eq!(undone["applied"], true, "{undone}");
            let SnapshotEntry::File(wanted) = &held(["old", "Studio's"])?.entries[Path::new(store)]
            else {
                unreachable!()
            };
            let now = decode_settings_bytecode(&fs::read(root.join(store))?)?;
            assert_eq!(now, decode_settings_bytecode(wanted)?);
        }
        Ok(())
    }

    /// Studio's session gives its instances ids that the files, written in
    /// another one, have for others.
    #[test]
    fn the_undo_of_a_push_keeps_the_ids_of_the_files() -> Result<()> {
        let store = "instances/Workspace.renium";
        let held = |parts: &[(&str, &str)]| {
            let service = settings_instance("root", "Workspace", "Workspace", None);
            let parts =
                (parts.iter()).map(|(id, name)| settings_instance(*id, *name, "Part", Some(0)));
            let document = settings_document(std::iter::once(service).chain(parts).collect());
            Ok::<_, anyhow::Error>(snapshot(&[(store, &encode_settings_bytecode(&document)?)]))
        };
        let source = Path::new("src");
        let paths = HashSet::from([PathBuf::from(store)]);
        let edited = [
            ("debug:0_7", "A"),
            ("debug:0_8", "B"),
            ("debug:0_5", "Gone"),
        ];
        let studio = [
            ("debug:0_8", "A"),
            ("debug:0_9", "B"),
            ("debug:0_7", "Gone"),
        ];
        let files = held(&[edited[0], edited[1], ("debug:0_9", "New")])?;
        for (known, named) in [(true, 3), (false, 2)] {
            let root = crate::tests::support::project_dir("undo-push-ids");
            let before = held(&edited[..named])?;
            if known {
                let mut edit = SyncHistory::begin(&root, source, &before, &paths)?;
                edit.record.operation = "br".into();
                edit.commit(&files, &ProjectSnapshot::default())?;
            }
            let mut push = SyncHistory::begin(&root, source, &held(&studio[..named])?, &paths)?;
            push.record.operation = "ps".into();
            let id = push.commit(&files, &ProjectSnapshot::default())?;
            apply_snapshot_paths(&root, &paths, &files)?;
            revert_sync(&root, source, &id)?;
            let now = capture_snapshot(&root, &[PathBuf::from(store)])?;
            assert!(now.entries == before.entries, "{known}");
        }
        // Studio's copy has the volume of a mesh that the files leave out, and
        // the push gave them the hull it made.
        let name = store;
        let mesh = |properties: Value| {
            let service = settings_instance("root", "Workspace", "Workspace", None);
            let mut mesh = settings_instance("mesh", "Rock", "MeshPart", Some(0));
            mesh.properties = properties.as_object().unwrap().clone();
            let store = encode_settings_bytecode(&settings_document(vec![service, mesh]))?;
            Ok::<_, anyhow::Error>(snapshot(&[(name, &store)]))
        };
        let fidelity = |name: &str| json!({"_type": "EnumItem", "name": name});
        let before = mesh(json!({"MeshId": "rbxassetid://1"}))?;
        let found = mesh(json!({"MeshId": "rbxassetid://1", "UnscaledVolume": 2.5,
            "CollisionFidelity": fidelity("Default")}))?;
        let silent = mesh(json!({"MeshId": "rbxassetid://1", "UnscaledVolume": 2.5}))?;
        let set = mesh(json!({"MeshId": "rbxassetid://1", "CollisionFidelity": fidelity("Hull")}))?;
        let made = mesh(
            json!({"MeshId": "rbxassetid://1", "CollisionFidelity": fidelity("Hull"),
            "UnscaledVolume": 2.5}),
        )?;
        let none = ProjectSnapshot::default();
        for (found, generated) in [(&found, &none), (&silent, &made)] {
            let root = crate::tests::support::project_dir("undo-push-volume");
            let mut edit = SyncHistory::begin(&root, source, &before, &paths)?;
            edit.record.operation = "bs".into();
            edit.commit(&set, &none)?;
            let mut push = SyncHistory::begin(&root, source, found, &paths)?;
            push.record.operation = "ps".into();
            let id = push.commit(&set, generated)?;
            let left = if generated.entries.is_empty() {
                &set
            } else {
                generated
            };
            apply_snapshot_paths(&root, &paths, left)?;
            revert_sync(&root, source, &id)?;
            let now = capture_snapshot(&root, &[PathBuf::from(store)])?;
            assert!(now.entries == before.entries, "the volume of a mesh");
        }
        // A place opened again has them in its own order, with the volume of
        // each mesh.
        let items = |order: &[usize], opened: bool| {
            let service = settings_instance("root", "Workspace", "Workspace", None);
            let items = order.iter().map(|item| {
                let id = format!("item-{item}");
                let mut row = settings_instance(id, "Item", "MeshPart", Some(0));
                row.attributes.insert("Id".into(), json!(item));
                let mesh = json!({"_type": "Content", "value": "rbxassetid://1"});
                row.properties.insert("MeshId".into(), mesh);
                if opened {
                    row.properties.insert("UnscaledVolume".into(), json!(2.0));
                }
                row
            });
            let document = settings_document(std::iter::once(service).chain(items).collect());
            Ok::<_, anyhow::Error>(snapshot(&[(store, &encode_settings_bytecode(&document)?)]))
        };
        let (before, files) = (items(&[1, 2, 3], false)?, items(&[1, 2, 3, 4], false)?);
        for (known, stands) in [(true, [1, 3, 2]), (true, [1, 2, 3]), (false, [1, 3, 2])] {
            let root = crate::tests::support::project_dir("undo-push-opened");
            if known {
                let mut edit = SyncHistory::begin(&root, source, &before, &paths)?;
                edit.record.operation = "ba".into();
                edit.commit(&files, &ProjectSnapshot::default())?;
            }
            let found = items(&stands, true)?;
            let mut push = SyncHistory::begin(&root, source, &found, &paths)?;
            push.record.operation = "ps".into();
            let id = push.commit(&files, &ProjectSnapshot::default())?;
            apply_snapshot_paths(&root, &paths, &files)?;
            revert_sync(&root, source, &id)?;
            let now = capture_snapshot(&root, &[PathBuf::from(store)])?;
            let ids = [&now, &before].map(|side| {
                let store = side.entries.get(Path::new(store));
                let rows = crate::automation::reconcile::settings_document(store)?.instances;
                Ok::<_, anyhow::Error>(rows.into_iter().map(|row| row.settings_id).collect())
            });
            let [now_ids, ids]: [Result<Vec<_>>; 2] = ids;
            assert_eq!(now_ids?, ids?, "{known}");
            assert!(!known || now.entries == before.entries);
        }
        // Studio lists them otherwise, and `ps` gave the store the row of a new
        // script before the push.
        let root = crate::tests::support::project_dir("undo-push-order");
        let before = held(&edited)?;
        let found = held(&[studio[2], studio[0], studio[1]])?;
        let given = held(&[edited[0], edited[1], edited[2], ("debug:0_9", "New")])?;
        let bytes = [&before, &given].map(|side| match &side.entries[Path::new(store)] {
            SnapshotEntry::File(bytes) => Some(bytes.as_slice()),
            _ => None,
        });
        let _running = context::run_as("ps");
        assert_eq!(keep_files([(root.join(store).as_path(), bytes)])?.len(), 1);
        let mut push = SyncHistory::begin(&root, source, &found, &paths)?;
        push.record.operation = "ps".into();
        let id = push.commit(&given, &ProjectSnapshot::default())?;
        apply_snapshot_paths(&root, &paths, &given)?;
        revert_sync(&root, source, &id)?;
        let now = capture_snapshot(&root, &[PathBuf::from(store)])?;
        assert!(now.entries == before.entries);
        Ok(())
    }

    /// An edit of a linked file changes what is behind the link.
    #[cfg(unix)]
    #[test]
    fn an_undo_gives_a_linked_file_its_text_back() -> Result<()> {
        let root = crate::tests::support::project_dir("undo-through-a-link");
        let (real, link) = (root.join("real.luau"), root.join("src/Workspace/A.luau"));
        fs::create_dir_all(link.parent().unwrap())?;
        fs::write(&real, "before")?;
        std::os::unix::fs::symlink(&real, &link)?;
        let sides = [Some(&b"before"[..]), Some(&b"after"[..])];
        {
            let _running = context::run_as("se");
            keep_files([(link.as_path(), sides)])?;
        }
        fs::write(&link, "after")?;
        revert_sync(&root, Path::new("src"), "latest")?;
        assert!(link.is_symlink());
        assert_eq!(fs::read_to_string(&real)?, "before");
        {
            let _running = context::run_as("rm");
            keep_files([(link.as_path(), [sides[0], None])])?;
        }
        fs::remove_dir_all(link.parent().unwrap())?;
        revert_sync(&root, Path::new("src"), "latest")?;
        assert_eq!(fs::read_link(&link)?, real, "its folder went too");
        Ok(())
    }

    /// A push of a renamed instance leaves out the stores that refer to it: to
    /// Studio their references are the same.
    #[test]
    fn an_undo_has_other_stores_refer_to_what_it_brings_back() -> Result<()> {
        let [items, links] = [
            "instances/Workspace.renium",
            "instances/ReplicatedStorage.renium",
        ];
        let held = |names: [&str; 3], places: [(&str, usize); 2]| {
            let mut rows = vec![settings_instance("root", "Workspace", "Workspace", None)];
            let ids = ["first", "second", "third"];
            let named = ids.iter().zip(names);
            rows.extend(named.map(|(id, name)| settings_instance(*id, name, "Part", Some(0))));
            let mut links = vec![settings_instance(
                "links",
                "ReplicatedStorage",
                "ReplicatedStorage",
                None,
            )];
            for (id, (name, ordinal)) in ids[1..].iter().zip(places) {
                let mut link = settings_instance(format!("to {id}"), *id, "ObjectValue", Some(0));
                let target = json!({
                    "_type": "Ref", "settingsId": id,
                    "pathSegments": ["Workspace", name], "pathOrdinals": [1, ordinal],
                });
                link.properties.insert("Value".into(), target);
                links.push(link);
            }
            [rows, links].map(|rows| encode_settings_bytecode(&settings_document(rows)).unwrap())
        };
        let before = held(["Item"; 3], [("Item", 2), ("Item", 3)]);
        let after = held(["Item", "Other", "Item"], [("Other", 1), ("Item", 2)]);
        let root = crate::tests::support::project_dir("undo-references");
        fs::create_dir_all(root.join("instances"))?;
        let files = [items, links].map(|path| root.join(path));
        for (file, bytes) in files.iter().zip(&after) {
            fs::write(file, bytes)?;
        }
        let source = Path::new("src");
        let replaced = [(files[0].clone(), Some(before[0].clone()))].into();
        keep_pushed(&root, source, None, &replaced)?.unwrap();
        let _running = context::run_as("rev");
        let mut id = "latest".to_string();
        for wanted in [&before, &after] {
            let undone = revert_sync(&root, source, &id)?;
            assert_eq!(undone.paths.len(), 2);
            for (file, wanted) in files.iter().zip(wanted) {
                let now = decode_settings_bytecode(&fs::read(file)?)?;
                assert_eq!(now, decode_settings_bytecode(wanted)?);
            }
            id = undone.replaced.unwrap();
        }
        Ok(())
    }

    /// The files do not have what Studio changed by itself, neither before the
    /// push nor after it: an instance it made, one it removed, a line.
    #[test]
    fn the_undo_of_a_push_leaves_studios_own_changes_out_of_the_files() -> Result<()> {
        let (store, script) = ("instances/Workspace.renium", "src/Workspace/Merged.luau");
        let held = |parts: &[(&str, &str)], lines: [u8; 2]| {
            let service = settings_instance("root", "Workspace", "Workspace", None);
            let parts =
                (parts.iter()).map(|(id, name)| settings_instance(*id, *name, "Part", Some(0)));
            let merged = settings_instance("merged", "Merged", "ModuleScript", Some(0));
            let rows = std::iter::once(service).chain(parts).chain([merged]);
            let store_bytes = encode_settings_bytecode(&settings_document(rows.collect()))?;
            let [first, last] = lines;
            let text = format!("local M = {{}}\nM.a = {first}\nM.b = 2\nM.c = 3\nM.d = {last}\n");
            Ok::<_, anyhow::Error>(snapshot(&[
                (store, &store_bytes),
                (script, text.as_bytes()),
            ]))
        };
        let root = crate::tests::support::project_dir("undo-push-beside");
        let paths = HashSet::from([store, script].map(PathBuf::from));
        let files = held(
            &[("debug:0_1", "Old"), ("debug:0_2", "Gone"), ("new", "New")],
            [2, 1],
        )?;
        let found = held(&[("debug:0_8", "Old"), ("debug:0_9", "Own")], [1, 2])?;
        let left = held(
            &[("debug:0_1", "Old"), ("debug:0_9", "Own"), ("new", "New")],
            [2, 2],
        )?;
        let mut push = SyncHistory::begin(&root, Path::new("src"), &found, &paths)?;
        push.record.operation = "ps".into();
        push.note_studio(&paths, [&files, &left])?;
        let id = push.commit(&files, &ProjectSnapshot::default())?;
        apply_snapshot_paths(&root, &paths, &files)?;
        let undone = revert_sync(&root, Path::new("src"), &id)?;
        assert!(undone.kept_edits.is_empty(), "{:?}", undone.kept_edits);
        let now = capture_snapshot(&root, &[store, script].map(PathBuf::from))?;
        let wanted = held(&[("debug:0_1", "Old"), ("debug:0_2", "Gone")], [1, 1])?;
        let [now_script, wanted_script] =
            [&now, &wanted].map(|side| side.entries.get(Path::new(script)));
        assert!(now_script == wanted_script);
        let rows = |snapshot: &ProjectSnapshot| {
            let store = snapshot.entries.get(Path::new(store));
            let rows = crate::automation::reconcile::settings_document(store)?.instances;
            let rows = rows.into_iter().map(|row| (row.settings_id, row.name));
            Ok::<_, anyhow::Error>(rows.collect::<BTreeSet<_>>())
        };
        assert_eq!(rows(&now)?, rows(&wanted)?);
        Ok(())
    }

    /// A push, or Live Sync, brings Studio the files an undo left: that is no
    /// step to take back, so the next undo goes one further.
    #[test]
    fn the_push_of_an_undo_is_no_step_of_its_own() -> Result<()> {
        let root = crate::tests::support::project_dir("undo-steps");
        let file = "src/Workspace/A.luau";
        fs::create_dir_all(root.join("src/Workspace"))?;
        let mut studio = "0".to_string();
        let mut push = || -> Result<()> {
            let replaced = Some(std::mem::take(&mut studio).into_bytes());
            let replaced = [(root.join(file), replaced)].into();
            assert!(keep_pushed(&root, Path::new("src"), None, &replaced)?.is_some());
            studio = fs::read_to_string(root.join(file))?;
            Ok(())
        };
        for text in ["1", "2", "3"] {
            fs::write(root.join(file), text)?;
            push()?;
        }
        let undo = |id: &str| -> Result<_> {
            let _running = context::run_as("rev");
            let undone = revert_sync(&root, Path::new("src"), id)?;
            Ok((undone.replaced, fs::read_to_string(root.join(file))?))
        };
        let (redo, text) = undo("latest")?;
        assert_eq!(text, "2");
        push()?;
        assert_eq!(undo(&redo.unwrap())?.1, "3");
        push()?;
        for text in ["2", "1", "0"] {
            assert_eq!(undo("latest")?.1, text);
            push()?;
        }
        let [script, store] = [file, "instances/Workspace.renium"].map(|path| root.join(path));
        fs::create_dir_all(store.parent().unwrap())?;
        let keep = |operation: &str, undid: &[&str], paths: &[&Path], before: Option<&[u8]>| {
            let replaced =
                (paths.iter()).map(|path| (path.to_path_buf(), before.map(<[u8]>::to_vec)));
            let id = keep_pushed(&root, Path::new("src"), None, &replaced.collect())?.unwrap();
            let mut entry = SyncHistory::of_id(&root, &id)?;
            entry.record.operation = operation.into();
            entry.record.undid = undid.iter().map(ToString::to_string).collect();
            entry.save()
        };
        // Nor is a store that a command made, once only its service is left.
        let mut service = settings_instance("root", "Workspace", "Workspace", None);
        (service.properties).insert("Gravity".into(), json!({"_type": "number", "value": 100}));
        let part = settings_instance("part", "Part", "Part", Some(0));
        let [made, left] = [vec![service.clone(), part], vec![service]]
            .map(|rows| encode_settings_bytecode(&settings_document(rows)).unwrap());
        fs::write(&store, &made)?;
        keep("lon", &[], &[&store], None)?;
        fs::write(&store, left)?;
        keep("rev", &["a step"], &[&store], Some(&made))?;
        let none = undo("latest").unwrap_err().to_string();
        assert!(none.contains("nothing to undo"), "{none}");

        // The push of a script that an undo took away writes the store too,
        // which another command changed before, or since.
        for path in [&script, &store] {
            fs::write(path, "after")?;
        }
        let before = Some(b"before".as_slice());
        for since in [false, true] {
            keep("bs", &[], &[&store], before)?;
            keep("rev", &["a step"], &[&script], before)?;
            if since {
                keep("bs", &[], &[&store], before)?;
            }
            keep("ps", &[], &[&script, &store], before)?;
            assert_eq!(in_force(&committed_entries(&root)?, 0), since);
        }
        // Nor is the push of the scripts that a command wrote, alone.
        for (paths, is_step) in [(&[&*script][..], false), (&[&script, &store], true)] {
            keep("rn", &[], &[&script, &store], before)?;
            keep("ps", &[], paths, Some(b"unsent"))?;
            let entries = committed_entries(&root)?;
            assert_eq!([0, 1].map(|at| in_force(&entries, at)), [is_step, true]);
        }
        // Nor is the push that brings Studio a command's edit beside other work.
        keep("bs", &[], &[&store], before)?;
        keep("ps", &[], &[&store], before)?;
        let mut entries = committed_entries(&root)?;
        entries[0].record.carries = true;
        assert_eq!([0, 1].map(|at| in_force(&entries, at)), [false, true]);
        Ok(())
    }

    /// What Studio had made of a value itself before a command gave it another
    /// is Studio's again after the undo, and never in the files. What nobody
    /// had sent of the files stays unsent.
    #[test]
    fn an_undo_gives_studio_its_own_value_back() -> Result<()> {
        let root = temp_dir("own-values");
        let store = PathBuf::from("instances/Workspace.renium");
        let held = |value: f64, unsent: &str| {
            let service = settings_instance("root", "Workspace", "Workspace", None);
            let mut part = settings_instance("part", "Part", "Part", Some(0));
            (part.properties).insert("Transparency".into(), json!(value));
            part.attributes.insert("Level".into(), json!("files"));
            part.attributes.insert("Unsent".into(), json!(unsent));
            encode_settings_bytecode(&settings_document(vec![service, part]))
        };
        let bytes = |value| held(value, "files");
        let named = |name: &str| ("part".to_string(), name.to_string());
        let own = [("Transparency", Some(json!(0.75))), ("@Level", None)]
            .map(|(name, value)| (named(name), value));
        let command = |undid: &str, [before, after]: [f64; 2]| -> Result<String> {
            let [before, after] = [before, after].map(|value| {
                let entries = [(store.clone(), SnapshotEntry::file(bytes(value)?))].into();
                Ok::<_, anyhow::Error>(ProjectSnapshot { entries })
            });
            let paths = HashSet::from([store.clone()]);
            let mut entry = SyncHistory::begin(&root, Path::new("src"), &before?, &paths)?;
            entry.record.undid = Vec::from_iter((!undid.is_empty()).then(|| undid.to_string()));
            entry.commit(&after?, &ProjectSnapshot::default())
        };
        let part = |bytes: &[u8]| -> Result<[Option<Value>; 2]> {
            let part = decode_settings_bytecode(bytes)?.instances.remove(1);
            let values = [
                part.properties.get("Transparency"),
                part.attributes.get("Level"),
            ];
            Ok(values.map(Option::<&Value>::cloned))
        };
        let [files, studio] = [
            |value: f64| [Some(json!(value)), Some(json!("files"))],
            |_| [Some(json!(0.75)), None],
        ];
        let set = command("", [0.25, 0.5])?;
        // The files have values that nobody had sent.
        let last_sync = |value: f64| {
            let mut last = SyncedFiles {
                path: root.join("last-sync.json"),
                ..Default::default()
            };
            let digest = last.keep(&store, &held(value, "synced")?)?;
            last.hashes = Arc::new([(store.clone(), digest)].into());
            Ok::<_, anyhow::Error>(last)
        };
        let edited = [crate::editor::types::EditedValues {
            names: ["Transparency", "@Level", "@Unread"]
                .map(String::from)
                .into(),
            ids: vec!["part".into()],
        }];
        let found = crate::editor::types::FoundValues {
            values: own.clone().into(),
            ..Default::default()
        };
        let last = last_sync(0.0)?.kept(&store);
        let kept = StoreBefore::beside(last, bytes(0.25)?, true);
        let kept = own_values(&kept, (&edited, &found))?;
        let own = OwnOfStore {
            values: own.into(),
            synced: [(named("Transparency"), Some(json!(0.0)))].into(),
            unknown: ["@Unread".to_string()].into(),
            ..OwnOfStore::default()
        };
        assert!(kept == own);
        SyncHistory::note_own(&root, &set, &store, kept)?;
        let undo = command(&set, [0.5, 0.25])?;
        let redo = command(&undo, [0.25, 0.5])?;
        for (entry, [from, to], [was, is], both) in [
            (undo, [0.5, 0.25], [files(0.5), studio(0.0)], 0.0),
            (redo, [0.25, 0.5], [studio(0.0), files(0.5)], 0.5),
        ] {
            let edit = json!({"entry": entry, "later": [], "taken_in": [], "merged": true});
            let edit: super::super::SentEdit = serde_json::from_value(edit)?;
            fs::create_dir_all(root.join("instances"))?;
            fs::write(root.join(&store), bytes(to)?)?;
            let held = edit.merged_from(&root)?.context("a merging edit")?;
            assert_eq!(part(held[&store].as_ref().unwrap())?, was, "{from}");
            let entries = [(store.clone(), SnapshotEntry::file(bytes(to)?))].into();
            let project = ProjectSnapshot { entries };
            let last = last_sync(if both == to { 0.0 } else { from })?;
            let settled = edit.settled_beside_work(&root, &last, &project)?;
            let settled = decode_settings_bytecode(&settled[&store])?.instances;
            let sides = [
                &settled[1].properties["Transparency"],
                &settled[1].attributes["Unsent"],
            ];
            assert_eq!(sides, [&json!(both), &json!("synced")], "{to}");
            let beside = edit.with_own_values(&root, &project)?;
            let given = beside.map_or(project, |(beside, _)| beside);
            let SnapshotEntry::File(given) = &given.entries[&store] else {
                panic!("no store");
            };
            assert_eq!(part(given)?, is, "{to}");
        }
        Ok(())
    }

    /// Studio moves the parts joined to one that an edit moves, and the push
    /// of that edit writes them to the store. What somebody else wrote there
    /// before the push stays.
    #[test]
    fn an_edit_is_taken_back_with_what_its_push_wrote() -> Result<()> {
        let part = |name: &str, x: f64| {
            let mut part = settings_instance(name, name, "Part", Some(0));
            let at = json!({"_type": "Vector3", "x": x, "y": 0, "z": 0});
            part.properties.insert("Position".into(), at);
            part
        };
        let held = |parts: &[(&str, f64)]| {
            let service = settings_instance("root", "Workspace", "Workspace", None);
            let parts = parts.iter().map(|(name, x)| part(name, *x));
            let rows = std::iter::once(service).chain(parts).collect();
            encode_settings_bytecode(&settings_document(rows)).unwrap()
        };
        let root = crate::tests::support::project_dir("undo-moved-along");
        let store = root.join("instances/Workspace.renium");
        fs::create_dir_all(store.parent().unwrap())?;
        let found = held(&[("Moved", 0.), ("Joined", 1.)]);
        let edited = held(&[("Moved", 5.), ("Joined", 1.)]);
        let others = held(&[("Moved", 5.), ("Joined", 1.), ("Other", 9.)]);
        for (at_push, pushed) in [
            (&edited, held(&[("Moved", 5.), ("Joined", 6.)])),
            (
                &others,
                held(&[("Moved", 5.), ("Joined", 6.), ("Other", 9.)]),
            ),
        ] {
            fs::write(&store, &edited)?;
            let source = Path::new("src");
            let replaced = [(store.clone(), Some(found.clone()))].into();
            let id = keep_pushed(&root, source, None, &replaced)?.unwrap();
            let mut entry = SyncHistory::of_id(&root, &id)?;
            entry.record.operation = "bs".into();
            entry.save()?;
            fs::write(&store, &pushed)?;
            let replaced = [(store.clone(), Some(at_push.clone()))].into();
            assert!(keep_pushed(&root, source, Some(&id), &replaced)?.is_none());
            let undone = revert_sync(&root, source, "latest");
            if at_push == &edited {
                undone?;
                assert!(fs::read(&store)? == found);
            } else {
                assert!(undone.is_err());
                assert!(fs::read(&store)? == pushed);
            }
        }
        Ok(())
    }

    /// The push of an edit finds what its store held before also where
    /// somebody else edited another part of it since.
    #[test]
    fn a_store_from_before_an_edit_is_whole_after_the_edit_of_another() -> Result<()> {
        let held = |moved: f64, others: f64| {
            let service = settings_instance("root", "Workspace", "Workspace", None);
            let parts = (0..600).map(|at| {
                let name = format!("P{at}");
                let mut part = settings_instance(&name, &name, "Part", Some(0));
                let x = match at {
                    0 => moved,
                    599 => others,
                    _ => f64::from(at),
                };
                let at = json!({"_type": "Vector3", "x": x, "y": 0, "z": 0});
                part.properties.insert("Position".into(), at);
                part
            });
            let rows = std::iter::once(service).chain(parts).collect();
            encode_settings_bytecode(&settings_document(rows)).unwrap()
        };
        let root = crate::tests::support::project_dir("before-another-edit");
        let store = root.join("instances/Workspace.renium");
        fs::create_dir_all(store.parent().unwrap())?;
        let path = Path::new("instances/Workspace.renium");
        let steps = [held(0., 0.), held(5., 0.), held(5., 9.)];
        let mut ids = Vec::new();
        for step in steps.windows(2) {
            fs::write(&store, &step[1])?;
            let replaced = [(store.clone(), Some(step[0].clone()))].into();
            ids.extend(keep_pushed(&root, Path::new("src"), None, &replaced)?);
        }
        let entry = [SyncHistory::of_id(&root, &ids[0])?];
        let [before, after] = &entry[0].record.files[path];
        let kept = KeptPieces::of(&entry);
        for (side, step) in [before, after].into_iter().zip(&steps) {
            let whole = kept.whole(side.as_ref().unwrap(), Some(steps[2].as_slice()));
            assert!(whole.as_ref() == Some(step));
        }
        assert_eq!(kept.others.borrow().len(), 1);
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
        let listed = history_list(&root, Path::new("src"), 20)?;
        let rows = listed["entries"].as_array().unwrap().iter();
        let rows = rows.map(|row| (row["command"].clone(), row["files"].clone()));
        assert_eq!(
            rows.collect::<Vec<_>>(),
            [
                ("rev", vec![&moved]),
                ("br", vec![&moved]),
                ("rev", vec![&moved]),
                ("mv", vec![&path, &moved]),
                ("rev", vec![&path]),
                ("rev", vec![&path]),
                ("se", vec![&path])
            ]
            .map(|(command, paths)| {
                let paths = paths.into_iter().map(|path| conflict_path(path));
                (json!(command), json!(paths.collect::<Vec<_>>()))
            })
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
        let undo = |id: &str| {
            let _running = context::run_as("rev");
            revert_sync(&root, Path::new("src"), id)
        };
        undo("latest")?;
        assert_eq!(read(), ["Studio's", "Studio's"]);
        let undone = undo("latest")?;
        assert_eq!(
            (undone.id, read()),
            (id, ["mine", "mine"].map(String::from))
        );
        undo(&undone.replaced.unwrap())?;
        assert_eq!(read(), ["Studio's", "Studio's"]);
        Ok(())
    }

    /// A push sends what the project file gives by services; an undo writes
    /// that into the project file, and leaves what was edited there since.
    #[test]
    fn an_undo_writes_what_the_project_file_gave() -> Result<()> {
        let own = |tree: &str| format!("{{\"schemaVersion\":1, // game\n\"tree\":{tree}}}");
        let rojo = |tree: &str| {
            format!("{{\"name\":\"Game\",\"tree\":{{\"$className\":\"DataModel\"{tree}}}}}")
        };
        let light = |values: &str| own(&format!("{{\"Lighting\":{{\"$properties\":{values}}}}}"));
        let kit = |more: &str| {
            rojo(&format!(
                r#","ReplicatedStorage":{{"Kit":{{"$className":"Folder","Inner":{{"$path":"src/inner"}}{more}}}}}"#
            ))
        };
        let dim = light(r#"{"Brightness":2}"#);
        let bright = light(r#"{"Brightness":3}"#);
        let brightest = light(r#"{"Brightness":4}"#);
        let bare = kit(r#","Bare":{"$className":"Folder"}"#);
        let named = rojo(r#","Lighting":{"$properties":{"Brightness":3}}"#);
        let own_file = "renium.project.jsonc";
        let of_rojo = "default.project.json";
        let rows = [
            (own_file, vec![&dim, &bright], None, Some(dim.clone())),
            (
                own_file,
                vec![&dim, &bright, &brightest],
                None,
                Some(dim.clone()),
            ),
            (
                own_file,
                vec![&dim, &bright],
                Some(light(r#"{"Brightness":3,"ClockTime":5}"#)),
                Some(light(r#"{"Brightness":2,"ClockTime":5}"#)),
            ),
            (own_file, vec![&dim, &bright], Some(brightest.clone()), None),
            (own_file, vec![&own("{}"), &bright], None, Some(own("{}"))),
            (of_rojo, vec![&rojo(""), &named], None, Some(rojo(""))),
            (of_rojo, vec![&rojo(""), &bare], None, Some(kit(""))),
            (of_rojo, vec![&kit(""), &bare], None, Some(kit(""))),
        ]
        .map(|(file, texts, later, back)| {
            let texts = texts.into_iter().cloned().collect::<Vec<_>>();
            (file, texts, later, back)
        });
        let source = Path::new("src");
        for (name, texts, later, back) in rows {
            let case = format!("{texts:?} {later:?}");
            let root = temp_dir("undo-project-file");
            let _cleanup = OnDrop::new(|| {
                crate::project::storage::forget(&root);
                let _ = fs::remove_dir_all(&root);
            });
            let file = root.join(name);
            fs::create_dir_all(root.join("src/inner"))?;
            let parts =
                ["Lighting", "ReplicatedStorage"].map(|service| Path::new(name).join(service));
            let paths = HashSet::from(parts.clone());
            let holds = |text: &str| -> Result<ProjectSnapshot> {
                fs::write(&file, text)?;
                config::load_project(Some(&file), None)?;
                capture_snapshot(&root, &parts)
            };
            let mut studio = holds(&texts[0])?;
            let mut ids = Vec::new();
            for text in &texts[1..] {
                let files = holds(text)?;
                let mut push = SyncHistory::begin(&root, source, &studio, &paths)?;
                push.record.operation = "ps".into();
                ids.push(push.commit(&files, &ProjectSnapshot::default())?);
                studio = files;
            }
            let left = later.as_ref().unwrap_or(&texts[texts.len() - 1]);
            fs::write(&file, left)?;
            let first = &ids[0];
            let undo = |id: &str| -> Result<String> {
                let _running = context::run_as("rev");
                if ids.len() > 1 && id == first {
                    assert_eq!(undo_through(&root, source, id, false)?.0["ok"], json!(true));
                    let (output, _) = undo_through(&root, source, id, true)?;
                    let again = output["undo"]
                        .as_str()
                        .and_then(|undo| undo.split(' ').next_back());
                    Ok(again.context("The undo names no entry")?.to_string())
                } else {
                    let undone = revert_sync(&root, source, id)?;
                    assert_eq!(undone.paths, std::slice::from_ref(&file), "{case}");
                    let kept = later
                        .iter()
                        .filter(|_| id == first)
                        .map(|_| PathBuf::from(name));
                    assert_eq!(undone.kept_edits, kept.collect::<Vec<_>>(), "{case}");
                    undone.replaced.context("The undo names no entry")
                }
            };
            let now = || fs::read_to_string(&file);
            let Some(back) = back else {
                let refused = undo(first).unwrap_err().to_string();
                assert!(refused.contains("jsonc/Lighting"), "{case}: {refused}");
                assert_eq!(&now()?, left, "{case}");
                continue;
            };
            let again = undo(first).with_context(|| case.clone())?;
            let [now_says, back_says] =
                [&now()?, &back].map(|text| config::parse_jsonc_value(text).unwrap());
            assert_eq!(now_says, back_says, "{case}");
            assert_eq!(
                now()?.contains("// game"),
                left.contains("// game"),
                "{case}"
            );
            undo(&again).with_context(|| case.clone())?;
            assert_eq!(&now()?, left, "{case}");
        }
        Ok(())
    }

    #[test]
    fn sync_history_rejects_unsafe_paths_and_unconfirmed_outcomes() {
        let root = temp_dir("sync-history-safety");
        for path in [
            PathBuf::from("../outside"),
            PathBuf::from(".renium/state"),
            PathBuf::from(".git/hooks/post-checkout"),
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
                .contains("no finished entry")
        );
        assert!(revert_sync(&root, Path::new("src"), "../outside").is_err());
        fs::write(history.directory.join(PIECES), b"corrupt").unwrap();
        let id = history
            .commit(&ProjectSnapshot::default(), &ProjectSnapshot::default())
            .unwrap();
        assert!(
            revert_sync(&root, Path::new("src"), &id)
                .unwrap_err()
                .to_string()
                .contains("does not hold all")
        );
    }

    #[test]
    fn sync_history_latest_is_scoped_to_its_source_and_skips_unconfirmed_records() {
        let root = temp_dir("sync-history-source");
        let change = |source: &str, script: &str| {
            let path = format!("{source}/{script}");
            let paths = HashSet::from([PathBuf::from(&path)]);
            let before = snapshot(&[(&path, b"return 1")]);
            let after = snapshot(&[(&path, b"return 2")]);
            let id = SyncHistory::begin(&root, Path::new(source), &before, &paths)
                .unwrap()
                .commit(&after, &ProjectSnapshot::default())
                .unwrap();
            apply_snapshot_paths(&root, &paths, &after).unwrap();
            // A later request with an unknown outcome must not hide this undo.
            SyncHistory::begin(&root, Path::new(source), &after, &paths).unwrap();
            id
        };
        let ids = ["src", "places/other/src"].map(|source| change(source, "Workspace/A.luau"));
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
        // The newest command of a service is also one that changed its scripts.
        let id = change("src", "Workspace/A.luau");
        change("src", "Lighting/A.luau");
        let folder = [root.join("src/Workspace")];
        let undo = || revert_service(&root, Path::new("src"), ("Workspace", &folder));
        assert_eq!(undo().unwrap().id, id);
        assert!(undo().is_err());
    }
}
