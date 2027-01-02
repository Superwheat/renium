//! Keeps the files of a folder and the shared document the same.
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use yrs::sync::Awareness;
use yrs::types::DeepObservable;
use yrs::types::{Event, PathSegment};
use yrs::{ClientID, MapRef, Subscription, Transact, TransactionMut};

use super::document::{self, Base, Content, MergeLabels};
use super::merge::{Merged, merge};
use super::versions::{Lineage, Shared, VersionId, Versions, hash_of};
use crate::app::context;
use crate::automation::reconcile::history::keep_files;
use crate::automation::reconcile::is_source_path;
use crate::bytecode::acquire_settings_file_lock;
use crate::project::config;
use crate::snapshot::export::is_store_path;
use crate::system::files::{
    Prepared, atomic_write_file_if, fnv1a, is_gone, is_spelled_otherwise, remove_file_if,
    settle_file, still_gone,
};
use crate::system::listing::Listing;
use crate::system::project_access;
use crate::system::watch::FileWatcher;
use crate::system::{LockRecover, computer_started, give_way, runs_since};

const SETTLE: Duration = Duration::from_millis(60);
const POLL: Duration = Duration::from_millis(100);
const TRY_AGAIN: Duration = Duration::from_secs(1);
const STALE_SAVE_WINDOW: Duration = Duration::from_secs(5);
/// How long most of a project has to be gone before it is deleted for others.
const BIG_LOSS_WAIT: Duration = Duration::from_secs(2);
/// How long a file deleted here comes back for the others when the whole
/// project turns out to be gone.
const BRING_BACK: Duration = Duration::from_secs(60);
const REPLACED_TEXTS: usize = 4;
/// How many contents that came and went before they were written are kept.
const MOST_SEEN: usize = 32;
const MOST_SEEN_BYTES: usize = 1 << 20;
const REMOTE_LABEL: &str = "room";
/// How many files wait for the disk at one time, on however many processors.
const MOST_WAITING: usize = 16;
/// How many do so while people work.
const MOST_SETTLING: usize = 4;
/// What one update of the document carries at most when a project is shared: a
/// relay takes no message above 32 MB, and one before 0.8.0 stores none above
/// 2 MB.
const SHARED_AT_ONCE: usize = 1 << 20;

#[derive(Default)]
pub(crate) struct MirrorStats {
    pub(crate) files: AtomicU64,
    pub(crate) local_changes: AtomicU64,
    pub(crate) remote_changes: AtomicU64,
    /// What keeps the whole folder from being shared at the moment.
    pub(crate) error: Mutex<Option<String>>,
    /// The files that cannot be written, read or shared at the moment.
    pub(crate) problems: Mutex<BTreeMap<String, String>>,
    /// The texts in which two versions of some lines stand between markers.
    pub(crate) conflicts: Mutex<BTreeSet<String>>,
    /// The last changes for which another one had to give way.
    pub(crate) overruled: Mutex<VecDeque<String>>,
}

impl MirrorStats {
    fn set_error(&self, error: Option<String>) {
        *self.error.lock_recover() = error;
    }

    fn problem(&self, key: &str, problem: Option<String>) {
        let mut problems = self.problems.lock_recover();
        match problem {
            Some(problem) => problems.insert(key.to_string(), problem),
            None => problems.remove(key),
        };
    }

    fn note_overruled(&self, key: &str, words: &[String]) {
        let mut overruled = self.overruled.lock_recover();
        for word in words {
            overruled.push_back(format!("{key}: {word}"));
        }
        let excess = overruled.len().saturating_sub(20);
        overruled.drain(..excess);
    }

    /// The first thing that is wrong, and how many more there are.
    pub(crate) fn trouble(&self) -> Option<String> {
        if let Some(error) = self.error.lock_recover().clone() {
            return Some(error);
        }
        let problems = self.problems.lock_recover();
        let (key, problem) = problems.first_key_value()?;
        let more = match problems.len() - 1 {
            0 => String::new(),
            more => format!(" (and {more} more files)"),
        };
        Some(format!("{key}: {problem}{more}"))
    }
}

/// The content last agreed between the file and the document. The text is
/// the base for merging a later local save with remote changes that reached
/// the document meanwhile. `replaced` keeps the texts this mirror overwrote
/// on disk since the last local save: a tool that read the file before such
/// a write and saves right after it saved an edit of the older text.
struct Synced {
    hash: u64,
    text: Option<String>,
    replaced: Vec<Replaced>,
}

struct Replaced {
    text: String,
    at: Instant,
    source: Source,
}

/// Where a text the mirror writes over a file came from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    /// Another participant's change.
    Remote,
    /// The merge of a save made here with the shared text.
    Merge,
}

fn synced(content: &Content) -> Synced {
    Synced {
        hash: hash_of(Some(content)),
        text: match content {
            Content::Text(text) => Some(text.clone()),
            Content::Binary(_) => None,
        },
        replaced: Vec::new(),
    }
}

impl Synced {
    /// The text a local save was most likely made from: the agreed text, or
    /// a text overwritten moments ago that the save is closer to. A save that
    /// restores exactly what a remote change replaced is the user's choice
    /// and counts as an edit of the agreed text.
    fn base_for(&self, local: &str) -> Option<String> {
        let latest = document::with_line_endings_of(self.text.clone()?, local);
        let mut recent = self
            .replaced
            .iter()
            .rev()
            .filter(|replaced| replaced.at.elapsed() < STALE_SAVE_WINDOW)
            .peekable();
        if recent.peek().is_none() {
            return Some(latest);
        }
        let mut best = (document::changed_lines(&latest, local), None);
        for replaced in recent {
            let text = document::with_line_endings_of(replaced.text.clone(), local);
            let distance = document::changed_lines(&text, local);
            if distance < best.0 {
                best = (distance, Some((text, replaced.source)));
            }
        }
        Some(match best {
            (0, Some((_, Source::Remote))) | (_, None) => latest,
            (_, Some((text, _))) => text,
        })
    }

    fn replaced_by(self, content: &Content, source: Source) -> Synced {
        let mut next = synced(content);
        next.replaced = self.replaced;
        next.replaced
            .retain(|replaced| replaced.at.elapsed() < STALE_SAVE_WINDOW);
        if let Some(text) = self.text
            && next.text.as_ref() != Some(&text)
        {
            next.replaced.push(Replaced {
                text,
                at: Instant::now(),
                source,
            });
        }
        let excess = next.replaced.len().saturating_sub(REPLACED_TEXTS);
        next.replaced.drain(..excess);
        next
    }
}

/// Somebody saved a file, here or elsewhere, after the look at it.
#[derive(Debug)]
struct SavedMeanwhile;

impl std::fmt::Display for SavedMeanwhile {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("it is saved again and again")
    }
}

impl std::error::Error for SavedMeanwhile {}

/// Who changed a file of the document since it was last written here.
enum Writers<'a> {
    /// While the session runs: the document holds every change made here.
    Known(&'a BTreeSet<ClientID>),
    /// At its start: the lines everybody published for the file.
    Published(&'a [Lineage]),
}

/// The versions the room's content of a file was made from.
struct RoomLine {
    line: Lineage,
    /// Whether the writers said nothing of what they knew, as Renium before
    /// 0.8.0 does of stores and deletions.
    is_unsaid: bool,
}

pub(crate) struct Mirror {
    root: PathBuf,
    name: String,
    awareness: Arc<Mutex<Awareness>>,
    files: MapRef,
    lines: MapRef,
    bases: MapRef,
    contents: MapRef,
    versions: Versions,
    watched_files: BTreeSet<PathBuf>,
    watched_directories: BTreeSet<PathBuf>,
    /// Why the project file could not be read when the mirror was opened.
    unread: Option<anyhow::Error>,
    watcher: FileWatcher,
    ledger: HashMap<String, Synced>,
    /// What files are to hold next, by its hash.
    prepared: HashMap<String, (u64, Prepared)>,
    /// Whether files come to a folder that was not in the room. They do not
    /// wait for the disk: until it holds them all the folder counts as new.
    is_arriving: bool,
    settling: Option<JoinHandle<()>>,
    dirty: Arc<Mutex<BTreeMap<String, BTreeSet<ClientID>>>>,
    seen: Arc<Mutex<Seen>>,
    /// Changes of others that could not be written, and when to try again.
    failed: BTreeMap<String, BTreeSet<ClientID>>,
    try_again: Instant,
    big_loss: Option<Instant>,
    /// The files last deleted here.
    deleted: VecDeque<(Instant, String)>,
    stats: Arc<MirrorStats>,
    _subscription: Subscription,
}

/// The contents each file had in the document since it was last written here.
type Seen = HashMap<String, VecDeque<Content>>;

pub(crate) fn is_ignored(path: &Path) -> bool {
    path.components().any(|component| {
        matches!(
            component.as_os_str().to_str(),
            Some(".git" | ".renium" | "node_modules" | ".vscode")
        )
    }) || path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name.ends_with(".lock")
                || name.ends_with(".tmp")
                || name.starts_with("._")
                || matches!(name, ".DS_Store" | "Thumbs.db" | "desktop.ini")
        })
}

pub(crate) fn key_for(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let mut key = String::new();
    for component in relative.components() {
        let part = component.as_os_str().to_str()?;
        if !key.is_empty() {
            key.push('/');
        }
        key.push_str(part);
    }
    (!key.is_empty()).then_some(key)
}

/// Windows drops a dot or space at the end of a name, and would so write
/// another file than the one named.
fn is_named_otherwise_on_windows(part: &str) -> bool {
    part.ends_with(['.', ' ']) || part.contains(['<', '>', '"', '|', '?', '*'])
}

// A key from another participant names a file inside the project, never a
// parent directory, another drive or Renium's own metadata.
fn path_for(root: &Path, key: &str) -> Option<PathBuf> {
    let mut path = root.to_path_buf();
    for part in key.split('/') {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.contains(['\\', ':', '\0'])
            || cfg!(windows) && is_named_otherwise_on_windows(part)
        {
            return None;
        }
        path.push(part);
    }
    (!is_ignored(&path)).then_some(path)
}

fn project_file_present(root: &Path) -> bool {
    root.join("renium.project.jsonc").is_file() || root.join("renium.project.json").is_file()
}

/// Whether the disk takes `Door` and `door` for one file.
const FOLDS_CASE: bool = cfg!(any(windows, target_os = "macos"));

/// Whether a file is there under this very name.
fn is_there(root: &Path, path: &Path) -> bool {
    path.is_file() && !is_spelled_otherwise(root, path)
}

/// Those of `gone` that are not back a moment later. A file of a folder that
/// only has other capital letters now would be found there again.
fn gone_for_good<P: AsRef<Path>>(root: &Path, gone: Vec<P>) -> Vec<P> {
    let (mut renamed, gone) = (gone.into_iter())
        .partition::<Vec<_>, _>(|path| is_spelled_otherwise(root, &root.join(path)));
    renamed.extend(still_gone(root, gone));
    renamed
}

/// Makes room for a file where a folder that is left empty has its name in
/// other capital letters.
fn clear_other_spelling(root: &Path, path: &Path) -> Result<()> {
    if !is_spelled_otherwise(root, path) {
        return Ok(());
    }
    for folder in path.ancestors().skip(1).take_while(|at| *at != root) {
        if std::fs::remove_dir(folder).is_err() {
            break;
        }
    }
    ensure!(
        !is_spelled_otherwise(root, path),
        "this computer has it, or a folder of it, under a name that differs only in capital letters. Rename one of the two"
    );
    Ok(())
}

impl Mirror {
    pub(crate) fn open(
        root: &Path,
        name: &str,
        awareness: Arc<Mutex<Awareness>>,
        stats: Arc<MirrorStats>,
    ) -> Result<Mirror> {
        let versions = Versions::open(root)?;
        // The room may have the repaired project file.
        let (inputs, unread) = match watch_inputs(root) {
            Ok(inputs) => (inputs, None),
            Err(error) => ((root_files(root), BTreeSet::new()), Some(error)),
        };
        let (watched_files, watched_directories) = inputs;
        let mut watcher = FileWatcher::new(4096)?;
        watcher.set_inputs(&watched_files, &watched_directories)?;
        let dirty = Arc::new(Mutex::new(BTreeMap::<String, BTreeSet<ClientID>>::new()));
        let seen = Arc::new(Mutex::new(Seen::new()));
        let (files, lines, bases, contents, subscription) = {
            let guard = awareness.lock_recover();
            let files = document::files_map(guard.doc());
            let lines = document::lines_map(guard.doc());
            let bases = document::bases_map(guard.doc());
            let contents = document::contents_map(guard.doc());
            let (dirty, seen, shared) = (dirty.clone(), seen.clone(), files.clone());
            let subscription = files.observe_deep(move |txn, events| {
                if txn.origin() == Some(&yrs::Origin::from(document::LOCAL_ORIGIN)) {
                    return;
                }
                let mut keys = Vec::new();
                for event in events.iter() {
                    match event {
                        Event::Map(map) => {
                            if map.path().is_empty() {
                                keys.extend(map.keys(txn).keys().map(|key| key.to_string()));
                            } else if let Some(PathSegment::Key(key)) = map.path().front() {
                                keys.push(key.to_string());
                            }
                        }
                        other => {
                            if let Some(PathSegment::Key(key)) = other.path().front() {
                                keys.push(key.to_string());
                            }
                        }
                    }
                }
                if !keys.is_empty() {
                    let writers = txn.insert_set().client_ids().collect::<Vec<_>>();
                    let mut dirty = dirty.lock_recover();
                    let mut seen = seen.lock_recover();
                    for key in keys {
                        if let Some(content) = document::read_entry(txn, &shared, &key)
                            && content.len() <= MOST_SEEN_BYTES
                        {
                            let contents = seen.entry(key.clone()).or_default();
                            contents.push_back(content);
                            if contents.len() > MOST_SEEN {
                                contents.pop_front();
                            }
                        }
                        dirty
                            .entry(key)
                            .or_default()
                            .extend(writers.iter().copied());
                    }
                }
            });
            (files, lines, bases, contents, subscription)
        };
        Ok(Mirror {
            root: root.to_path_buf(),
            name: name.to_string(),
            awareness,
            files,
            lines,
            bases,
            contents,
            versions,
            watched_files,
            watched_directories,
            unread,
            watcher,
            ledger: HashMap::new(),
            prepared: HashMap::new(),
            is_arriving: false,
            settling: None,
            dirty,
            seen,
            failed: BTreeMap::new(),
            try_again: Instant::now(),
            big_loss: None,
            deleted: VecDeque::new(),
            stats,
            _subscription: subscription,
        })
    }

    /// Whether this folder was in the room before, so that what differs here
    /// is somebody's work and is merged.
    pub(crate) fn was_in(&self, invite: &str) -> bool {
        let known = self.versions.shared();
        if known.arriving.is_some_and(|started| !runs_since(started)) {
            return false;
        }
        match document::room_name(&self.awareness) {
            Some(room) => room == known.room,
            None => !invite.is_empty() && known.invite == invite,
        }
    }

    fn disk_snapshot(&self) -> Result<BTreeMap<String, Vec<u8>>> {
        let mut snapshot = BTreeMap::new();
        for file in &self.watched_files {
            self.collect_file(file, &mut snapshot)?;
        }
        for directory in &self.watched_directories {
            if !directory.is_dir() || is_ignored(directory) {
                continue;
            }
            for file in Listing::anew(directory).all_under(directory)? {
                self.collect_file(file, &mut snapshot)?;
            }
        }
        Ok(snapshot)
    }

    fn collect_file(&self, path: &Path, snapshot: &mut BTreeMap<String, Vec<u8>>) -> Result<()> {
        if is_ignored(path) || !path.is_file() {
            return Ok(());
        }
        let Some(key) = key_for(&self.root, path) else {
            return Ok(());
        };
        if let Some(bytes) = read_settled(path)? {
            snapshot.insert(key, bytes);
        }
        Ok(())
    }

    /// Fills an empty room with the files of this folder.
    pub(crate) fn seed_from_disk(&mut self, invite: &str) -> Result<usize> {
        if let Some(error) = self.unread.take() {
            return Err(error);
        }
        let snapshot = self.disk_snapshot()?;
        let known = self.versions.shared().clone();
        let shared = Shared {
            room: match known.room.is_empty() {
                true => super::random_hex(12)?,
                false => known.room.clone(),
            },
            invite: invite.to_string(),
            arriving: None,
        };
        match known.room.is_empty() {
            true => self.versions.begin(shared.clone())?,
            false => self.versions.rename(shared.clone())?,
        }
        let name = self.root.file_name().and_then(|value| value.to_str());
        let project = name.unwrap_or("project").to_string();
        let mut files = snapshot.iter().peekable();
        let mut is_first = true;
        while is_first || files.peek().is_some() {
            let awareness = self.awareness.clone();
            let guard = awareness.lock_recover();
            let doc = guard.doc();
            let meta = document::meta_map(doc);
            let mut txn = document::transact_local(doc);
            if is_first {
                is_first = false;
                document::set_meta(&mut txn, &meta, "project", &project);
                document::set_meta(&mut txn, &meta, "version", "1");
                document::set_meta(&mut txn, &meta, document::ROOM, &shared.room);
            }
            let (mut size, mut taken) = (0, Vec::new());
            while let Some((key, bytes)) =
                files.next_if(|(_, bytes)| size == 0 || size + bytes.len() <= SHARED_AT_ONCE)
            {
                size += bytes.len() + 1;
                let content = Content::from_bytes(Path::new(key), bytes.clone());
                document::write_entry(&mut txn, &self.files, key, &content);
                let hash = hash_of(Some(&content));
                let mut line = self.versions.line(key).cloned().unwrap_or_default();
                if line.tip().map(VersionId::hash) != Some(hash) {
                    line.go_on(hash, false);
                }
                if line.len() > 1 {
                    let client = doc.client_id();
                    document::publish_line(&mut txn, &self.lines, client, key, &line);
                }
                taken.push((key, line, content));
            }
            let notes = (taken.iter())
                .map(|(key, line, content)| (key.as_str(), line.clone(), Some(content)))
                .collect();
            self.versions.note_all(notes)?;
            for (key, _, content) in &taken {
                self.agree(key, Some(content), None);
            }
            if files.peek().is_none() {
                document::set_meta(&mut txn, &meta, document::COMPLETE, "1");
            }
        }
        self.count_files();
        Ok(snapshot.len())
    }

    /// Takes over the files of the room. Where the folder `belongs` to it,
    /// what changed here meanwhile is merged and goes to the others;
    /// `deletions` says whether that includes files deleted here.
    pub(crate) fn materialize(
        &mut self,
        belongs: bool,
        deletions: bool,
        invite: &str,
    ) -> Result<usize> {
        let (entries, mut published) = {
            let guard = self.awareness.lock_recover();
            let txn = guard.doc().transact();
            (
                document::snapshot(&txn, &self.files),
                document::published_lines(&txn, &self.lines),
            )
        };
        let mut disk = self.disk_snapshot()?;
        let known = belongs.then(|| self.versions.keys().cloned().collect::<Vec<_>>());
        for key in entries.keys().chain(known.iter().flatten()) {
            if !disk.contains_key(key)
                && let Some(path) = path_for(&self.root, key)
                && is_there(&self.root, &path)
                && let Some(bytes) = read_settled(&path)?
            {
                disk.insert(key.clone(), bytes);
            }
        }
        let shared = (entries.iter())
            .map(|(key, content)| (key, content.bytes()))
            .collect::<HashMap<_, _>>();
        let keys = (disk.keys().cloned())
            .chain(entries.keys().cloned())
            .chain(known.into_iter().flatten())
            .collect::<BTreeSet<_>>();
        let paths = (keys.iter())
            .filter_map(|key| Some((path_for(&self.root, key)?, key)))
            .collect::<Vec<_>>();
        let _running = context::run_as(&context::running_command());
        keep_files(paths.iter().map(|(path, key)| {
            let (before, after) = (disk.get(*key), shared.get(*key));
            let sides = [before.map(Vec::as_slice), after.map(|after| &**after)];
            (path.as_path(), sides)
        }))?;
        let about = Shared {
            room: document::room_name(&self.awareness).unwrap_or_default(),
            invite: invite.to_string(),
            arriving: (!belongs || self.versions.shared().arriving.is_some())
                .then(computer_started),
        };
        match belongs {
            true => self.versions.rename(about)?,
            false => self.versions.begin(about)?,
        }
        self.dirty.lock_recover().clear();
        self.seen.lock_recover().clear();
        // On a disk that takes `Door` and `door` for one file, the old name
        // goes before the new one comes.
        let (gone, there) =
            (keys.into_iter()).partition::<Vec<_>, _>(|key| !entries.contains_key(key));
        let is_whole = deletions && project_file_present(&self.root);
        let mut written = 0;
        self.is_arriving = !belongs;
        for keys in [gone, there] {
            let changed = keys.iter().filter_map(|key| {
                let content = entries.get(key)?;
                (disk.get(key).map(Vec::as_slice) != Some(&*content.bytes()))
                    .then_some((key, content))
            });
            if belongs {
                self.prepare(changed);
            }
            for key in keys {
                let lines = published.remove(&key).unwrap_or_default();
                let writers = Writers::Published(&lines);
                let saved =
                    (disk.remove(&key)).map(|bytes| Content::from_bytes(Path::new(&key), bytes));
                let done = match belongs {
                    true => self.meet_again(&key, saved, &writers, is_whole),
                    false => self.take_over(&key, saved.as_ref(), entries.get(&key), &writers),
                };
                match done {
                    Ok(changed) => written += usize::from(changed),
                    Err(error) => self.failed_with(key, BTreeSet::new(), &error),
                }
            }
        }
        self.prepared.clear();
        self.is_arriving = false;
        if self.versions.shared().arriving.is_some() {
            let files = entries.keys().filter_map(|key| path_for(&self.root, key));
            self.settling = Some(settle_files(files.collect())?);
        }
        self.count_files();
        Ok(written)
    }

    /// A file of the room comes to a folder that was not in it.
    fn take_over(
        &mut self,
        key: &str,
        saved: Option<&Content>,
        shared: Option<&Content>,
        writers: &Writers<'_>,
    ) -> Result<bool> {
        let line = {
            let guard = self.awareness.lock_recover();
            let txn = document::transact_local(guard.doc());
            self.room_line(&txn, key, shared, writers).line
        };
        if saved != shared {
            self.agree(key, saved, None);
            self.put(key, shared, Source::Remote)?;
        } else {
            self.agree(key, shared, None);
        }
        if shared.is_some() {
            self.versions.note(key, line, shared)?;
        }
        Ok(saved != shared)
    }

    /// A file of a folder that was in the room before, whose content may have
    /// changed on both sides since.
    fn meet_again(
        &mut self,
        key: &str,
        saved: Option<Content>,
        writers: &Writers<'_>,
        deletions: bool,
    ) -> Result<bool> {
        let known = self.versions.line(key).and_then(Lineage::tip);
        let is_back = saved.is_none() && !deletions && known.is_some_and(|tip| !tip.is_gone());
        let known = known.and_then(|tip| self.versions.content(key, tip));
        self.agree(key, known.as_ref().and_then(Option::as_ref), None);
        if is_back {
            // The version from before is there again, then what others made.
            let Some(before) = known.flatten() else {
                self.ledger.remove(key);
                return self.take_remote(key, writers);
            };
            self.agree(key, None, None);
            self.put(key, Some(&before), Source::Remote)?;
            self.take_remote(key, writers)?;
            return Ok(true);
        }
        let hash = hash_of(saved.as_ref());
        if hash == self.agreed(key) {
            return self.take_remote(key, writers);
        }
        self.take_local(key, saved, writers)
    }

    /// Reads the shared inputs again; returns whether they changed.
    pub(crate) fn refresh_inputs(&mut self) -> Result<bool> {
        if !project_file_present(&self.root) {
            return Ok(false);
        }
        let (files, directories) = watch_inputs(&self.root)?;
        self.watcher.set_inputs(&files, &directories)?;
        let changed = files != self.watched_files || directories != self.watched_directories;
        self.watched_files = files;
        self.watched_directories = directories;
        Ok(changed)
    }

    /// `refresh_inputs`; a project file that cannot be read, such as one with a
    /// conflict in it, leaves the files shared that were shared before.
    pub(crate) fn follow_inputs(&mut self) -> bool {
        let refreshed = self.refresh_inputs();
        let problem = refreshed.as_ref().err().map(|error| format!("{error:#}"));
        self.stats.problem("renium.project.jsonc", problem);
        refreshed.unwrap_or(false)
    }

    fn agreed(&self, key: &str) -> u64 {
        self.ledger
            .get(key)
            .map_or(hash_of(None), |entry| entry.hash)
    }

    /// Notes what the file and the document both hold now.
    fn agree(&mut self, key: &str, content: Option<&Content>, over: Option<Source>) {
        let marked = matches!(content, Some(Content::Text(text))
            if document::has_conflict_marks(text, REMOTE_LABEL));
        {
            let mut conflicts = self.stats.conflicts.lock_recover();
            if marked {
                conflicts.insert(key.to_string());
            } else if !conflicts.is_empty() {
                conflicts.remove(key);
            }
        }
        let before = self.ledger.remove(key);
        let Some(content) = content else {
            return;
        };
        let entry = match (before, over) {
            (Some(before), Some(source)) => before.replaced_by(content, source),
            _ => synced(content),
        };
        self.ledger.insert(key.to_string(), entry);
    }

    /// Brings the file to `content`, or away.
    fn put(&mut self, key: &str, content: Option<&Content>, source: Source) -> Result<()> {
        let path = self.path_of(key)?;
        let expected = self.agreed(key);
        let check = |path: &Path| {
            let held = match path.is_file() {
                true => read_settled(path)?,
                false => None,
            };
            match held.as_deref().map_or(hash_of(None), fnv1a) == expected {
                true => Ok(()),
                false => Err(SavedMeanwhile.into()),
            }
        };
        if let Some(content) = content {
            clear_other_spelling(&self.root, &path)?;
            let (bytes, prepared) = (content.bytes(), self.prepared.remove(key));
            let prepared = match prepared {
                Some((hash, prepared)) if hash == hash_of(Some(content)) => prepared,
                _ => Prepared::new(&path, &bytes, !self.is_arriving)?,
            };
            atomic_write_file_if(&prepared, &path, &bytes, check)?;
        } else if is_there(&self.root, &path) {
            remove_file_if(&path, check)?;
        }
        self.agree(key, content, Some(source));
        Ok(())
    }

    /// Has the disk take in the new content of many files at one time, which
    /// one after another would each wait for it.
    fn prepare<'a>(&mut self, files: impl Iterator<Item = (&'a String, &'a Content)>) {
        let changed = files.filter(|(key, content)| hash_of(Some(content)) != self.agreed(key));
        let changed = changed.collect::<Vec<_>>();
        if changed.len() < 2 {
            return;
        }
        let waiting = rayon::ThreadPoolBuilder::new()
            .num_threads(changed.len().min(MOST_WAITING))
            .build();
        let Ok(waiting) = waiting else {
            return;
        };
        let root = &self.root;
        let prepared = changed.into_par_iter().filter_map(|(key, content)| {
            let path = path_for(root, key).filter(|path| !is_spelled_otherwise(root, path))?;
            let prepared = Prepared::new(&path, &content.bytes(), true).ok()?;
            Some((key.clone(), (hash_of(Some(content)), prepared)))
        });
        self.prepared = waiting.install(|| prepared.collect());
    }

    fn path_of(&self, key: &str) -> Result<PathBuf> {
        path_for(&self.root, key)
            .context("a file of this name cannot stand in the project on this computer")
    }

    fn is_input(&self, path: &Path) -> bool {
        self.watched_files.contains(path)
            || self
                .watched_directories
                .iter()
                .any(|directory| path.starts_with(directory))
    }

    fn room_line(
        &self,
        txn: &TransactionMut<'_>,
        key: &str,
        content: Option<&Content>,
        writers: &Writers<'_>,
    ) -> RoomLine {
        let own = txn.doc().client_id();
        let hash = hash_of(content);
        let mut lines = Vec::new();
        // Renium before 0.8.0 says which text it changed, and nothing else.
        let mut before = Lineage::default();
        match writers {
            Writers::Published(published) => lines.extend(published.iter().cloned()),
            Writers::Known(writers) => {
                for writer in writers.iter().filter(|writer| **writer != own) {
                    if let Some(line) = document::published_line(txn, &self.lines, *writer, key) {
                        lines.push(line);
                    } else if let Some(base) =
                        document::recorded_base(txn, &self.bases, *writer, key)
                    {
                        before = before.joined(&Lineage::of(VersionId::first(base)));
                    }
                }
            }
        }
        // Who has this very content knows what all others who have it know.
        let here = lines
            .iter()
            .filter(|line| line.tip().is_some_and(|tip| tip.hash() == hash));
        if let Some(line) = here.cloned().reduce(|one, other| one.joined(&other)) {
            return RoomLine {
                line,
                is_unsaid: false,
            };
        }
        let mut line = match content {
            Some(Content::Text(_)) => before,
            _ => Lineage::default(),
        };
        let is_unsaid = lines.is_empty() && line.is_empty();
        if content.is_some() {
            line.go_on(hash, false);
        }
        RoomLine { line, is_unsaid }
    }

    /// What the versions both lines have come to.
    fn common_content(
        &mut self,
        txn: &TransactionMut<'_>,
        key: &str,
        path: &Path,
        mine: &Lineage,
        theirs: &Lineage,
    ) -> (Option<Option<Content>>, Base) {
        let labels = MergeLabels {
            local: "earlier",
            remote: REMOTE_LABEL,
            base: Base::Within,
        };
        for id in mine.common(theirs) {
            if !self.versions.holds(key, id)
                && let Some(content) = document::kept_content(txn, &self.contents, key, id.hash())
            {
                // Without it an older one serves.
                let _ = self.versions.keep_other(key, id, &content);
            }
        }
        self.versions
            .origin(key, [mine, theirs], &|base, one, other| {
                merge(path, base, one, other, &labels).content
            })
    }

    fn keep_other(&mut self, key: &str, line: &Lineage, shared: Option<&Content>) -> Result<()> {
        match (line.tip(), shared) {
            (Some(tip), Some(shared)) => self.versions.keep_other(key, tip, shared),
            _ => Ok(()),
        }
    }

    /// Writes what a file ends as to the document, for everybody.
    fn publish(
        &self,
        txn: &mut TransactionMut<'_>,
        key: &str,
        before: Option<&Content>,
        content: Option<&Content>,
        line: &Lineage,
    ) {
        let client = txn.doc().client_id();
        match content {
            Some(content) => {
                document::write_entry(txn, &self.files, key, content);
            }
            None => {
                document::remove_entry(txn, &self.files, key);
            }
        }
        document::publish_line(txn, &self.lines, client, key, line);
        // Of two published at one moment only one is ever seen by the others,
        // who may still have to merge from the other one.
        let replaced = before.filter(|before| !line.has_made(hash_of(Some(before))));
        for held in [replaced, content].into_iter().flatten() {
            document::keep_content(txn, &self.contents, key, held);
        }
        if let Some(Content::Text(before)) = before {
            document::record_base(txn, &self.bases, client, key, fnv1a(before.as_bytes()));
        }
    }

    /// Whether `writers` still are all who changed the file in the document,
    /// which stands locked. What somebody unknown wrote would be taken for a
    /// change that knows of the work done here.
    fn is_settled(&self, key: &str, writers: &Writers<'_>) -> Result<()> {
        let is_known = matches!(writers, Writers::Known(_));
        match is_known && self.dirty.lock_recover().contains_key(key) {
            true => Err(SavedMeanwhile.into()),
            false => Ok(()),
        }
    }

    /// A file saved, made or deleted here goes to the room, merged with what
    /// reached that meanwhile. Returns whether the file was written again.
    fn take_local(
        &mut self,
        key: &str,
        saved: Option<Content>,
        writers: &Writers<'_>,
    ) -> Result<bool> {
        let awareness = self.awareness.clone();
        let guard = awareness.lock_recover();
        self.is_settled(key, writers)?;
        let mut txn = document::transact_local(guard.doc());
        let shared = document::read_entry(&txn, &self.files, key);
        let mut line = self.versions.line(key).cloned().unwrap_or_default();
        let mut mine = saved.clone();
        if let (Some(Content::Text(text)), Some(Content::Text(shared))) = (&mut mine, &shared) {
            *text = document::with_line_endings_of(std::mem::take(text), shared);
        }
        let room = self.room_line(&txn, key, shared.as_ref(), writers);
        let is_behind = line
            .tip()
            .is_some_and(|tip| tip.hash() == hash_of(shared.as_ref()))
            || shared.is_none()
                && room.line.is_empty()
                && line.tip().is_none_or(VersionId::is_gone);
        let has_all = line.tip().is_none_or(|tip| room.line.knows(tip))
            || room.is_unsaid && matches!(writers, Writers::Known(_));
        let path = self.path_of(key)?;
        let (base, kind) = match (&mine, self.ledger.get(key)) {
            (Some(Content::Text(text)), Some(entry)) if has_all || is_behind => {
                let base = entry.base_for(text);
                (base.map(|text| Some(Content::Text(text))), Base::Common)
            }
            _ if is_behind => (Some(shared.clone()), Base::Common),
            _ if has_all => {
                let known = line.tip().and_then(|tip| self.versions.content(key, tip));
                (known, Base::Common)
            }
            _ => self.common_content(&txn, key, &path, &line, &room.line),
        };
        let labels = MergeLabels {
            local: &self.name.clone(),
            remote: REMOTE_LABEL,
            base: kind,
        };
        let merged = merge(
            &path,
            base.as_ref(),
            mine.as_ref(),
            shared.as_ref(),
            &labels,
        );
        if !is_behind {
            self.keep_other(key, &room.line, shared.as_ref())?;
            line = line.joined(&room.line);
        }
        let hash = hash_of(merged.content.as_ref());
        if line.tip().map(VersionId::hash) != Some(hash) {
            line.go_on(hash, true);
        }
        self.keep_overruled(key, &path, saved.as_ref(), &merged)?;
        let is_rewritten = merged.content != saved;
        if is_rewritten {
            // A save whose merge cannot be written is still to be taken in.
            let before = self.ledger.remove(key);
            self.agree(key, saved.as_ref(), None);
            let put = self.put(key, merged.content.as_ref(), Source::Merge);
            if put.is_err() {
                self.ledger.remove(key);
                self.ledger
                    .extend(before.map(|before| (key.to_string(), before)));
            }
            put?;
        } else {
            self.agree(key, merged.content.as_ref(), None);
        }
        if merged.content != shared || !room.line.knows(line.tip().unwrap_or(VersionId::first(0))) {
            let content = merged.content.as_ref();
            self.publish(&mut txn, key, shared.as_ref(), content, &line);
            self.stats.local_changes.fetch_add(1, Ordering::AcqRel);
        }
        drop(txn);
        drop(guard);
        if merged.content.is_none() && shared.is_some() {
            while self
                .deleted
                .front()
                .is_some_and(|(at, _)| at.elapsed() > BRING_BACK)
            {
                self.deleted.pop_front();
            }
            self.deleted.push_back((Instant::now(), key.to_string()));
        }
        self.versions.note(key, line, merged.content.as_ref())?;
        Ok(is_rewritten)
    }

    /// What somebody changed goes to the file, merged with changes made here
    /// that it did not know of. Returns whether the file was written.
    fn take_remote(&mut self, key: &str, writers: &Writers<'_>) -> Result<bool> {
        let awareness = self.awareness.clone();
        let guard = awareness.lock_recover();
        self.is_settled(key, writers)?;
        let mut txn = document::transact_local(guard.doc());
        let shared = document::read_entry(&txn, &self.files, key);
        let line = self.versions.line(key).cloned().unwrap_or_default();
        let room = self.room_line(&txn, key, shared.as_ref(), writers);
        let hash = hash_of(shared.as_ref());
        let knows_mine = line.tip().is_none_or(|tip| room.line.knows(tip))
            || room.is_unsaid && matches!(writers, Writers::Known(_));
        if hash == self.agreed(key) || knows_mine || !line.has_own_beyond(&room.line) {
            drop(txn);
            drop(guard);
            let is_new = hash != self.agreed(key);
            if is_new {
                self.keep_deleted(key, shared.as_ref())?;
                self.put(key, shared.as_ref(), Source::Remote)?;
            }
            let line = match knows_mine || !is_new {
                true => line.joined(&room.line),
                false => room.line,
            };
            self.note(key, line, shared.as_ref())?;
            return Ok(is_new);
        }
        let path = self.path_of(key)?;
        // The file holds the newest version of this folder.
        let mine = match is_there(&self.root, &path) {
            true => read_settled(&path)?.map(|bytes| Content::from_bytes(&path, bytes)),
            false => None,
        };
        let (base, kind) = self.common_content(&txn, key, &path, &line, &room.line);
        let labels = MergeLabels {
            local: &self.name.clone(),
            remote: REMOTE_LABEL,
            base: kind,
        };
        let merged = match room.line.tip() {
            Some(tip) if line.knows(tip) => Merged {
                content: mine.clone(),
                overruled: Vec::new(),
            },
            _ => merge(
                &path,
                base.as_ref(),
                mine.as_ref(),
                shared.as_ref(),
                &labels,
            ),
        };
        self.keep_other(key, &room.line, shared.as_ref())?;
        let mut line = line.joined(&room.line);
        let hash = hash_of(merged.content.as_ref());
        if line.tip().map(VersionId::hash) != Some(hash) {
            line.go_on(hash, true);
        }
        self.keep_overruled(key, &path, mine.as_ref(), &merged)?;
        let is_new = hash != self.agreed(key);
        if is_new {
            self.put(key, merged.content.as_ref(), Source::Merge)?;
        }
        if merged.content != shared {
            let content = merged.content.as_ref();
            self.publish(&mut txn, key, shared.as_ref(), content, &line);
        }
        drop(txn);
        drop(guard);
        self.versions.note(key, line, merged.content.as_ref())?;
        Ok(is_new)
    }

    fn note(&mut self, key: &str, mut line: Lineage, content: Option<&Content>) -> Result<()> {
        let hash = hash_of(content);
        if line.tip().map_or(hash_of(None), VersionId::hash) != hash {
            line.go_on(hash, false);
        }
        match line.is_empty() {
            true => Ok(()),
            false => self.versions.note(key, line, content),
        }
    }

    /// A file others deleted can be brought back with `rbx rev`.
    fn keep_deleted(&self, key: &str, shared: Option<&Content>) -> Result<()> {
        if shared.is_some() {
            return Ok(());
        }
        let path = self.path_of(key)?;
        if is_there(&self.root, &path)
            && let Some(bytes) = read_settled(&path)?
        {
            keep_files([(path.as_path(), [Some(bytes.as_slice()), None])])?;
        }
        Ok(())
    }

    /// Where a change made here gave way, the history keeps the file with it.
    fn keep_overruled(
        &self,
        key: &str,
        path: &Path,
        mine: Option<&Content>,
        merged: &Merged,
    ) -> Result<()> {
        if merged.overruled.is_empty() {
            return Ok(());
        }
        let sides = [mine, merged.content.as_ref()].map(|side| side.map(Content::bytes));
        keep_files([(path, sides.each_ref().map(Option::as_deref))])?;
        self.stats.note_overruled(key, &merged.overruled);
        Ok(())
    }

    /// Takes the file as it stands on the disk into the room if it changed.
    /// Whoever edits a store or a script holds a lock from reading it to
    /// writing it, so nothing is written here in between.
    fn settle(&mut self, key: &str, writers: &mut BTreeSet<ClientID>) -> Result<bool> {
        let path = self.path_of(key)?;
        let _store = is_store_path(&path)
            .then(|| acquire_settings_file_lock(&path))
            .transpose()?;
        let _script = is_source_path(&path)
            .then(|| project_access::edit_scripts(&self.root))
            .transpose()?;
        writers.extend(self.dirty.lock_recover().remove(key).into_iter().flatten());
        self.keep_seen(key)?;
        let writers = Writers::Known(writers);
        let saved = match is_there(&self.root, &path) {
            true => read_settled(&path)?,
            false => None,
        };
        let is_known = self.ledger.contains_key(key);
        if saved.is_none() && is_known && gone_for_good(&self.root, vec![path.clone()]).is_empty() {
            bail!("it is being replaced");
        }
        let hash = saved.as_deref().map_or(hash_of(None), fnv1a);
        // A file that stands here and is not shared, such as an .env, stays
        // as it is, unless the room has one of that name.
        if hash != self.agreed(key) {
            let saved = saved.map(|bytes| Content::from_bytes(&path, bytes));
            return self.take_local(key, saved, &writers);
        }
        self.take_remote(key, &writers)
    }

    /// Somebody may have gone on from a version that others replaced before it
    /// was written here, and a merge with theirs starts from it.
    fn keep_seen(&mut self, key: &str) -> Result<()> {
        let seen = self.seen.lock_recover().remove(key).unwrap_or_default();
        let before = seen.len().saturating_sub(1);
        for content in seen.iter().take(before) {
            let id = VersionId::first(hash_of(Some(content)));
            self.versions.keep_other(key, id, content)?;
        }
        Ok(())
    }

    fn failed_with(&mut self, key: String, writers: BTreeSet<ClientID>, error: &anyhow::Error) {
        self.stats.problem(&key, Some(format!("{error:#}")));
        self.failed.entry(key).or_default().extend(writers);
        self.try_again = Instant::now() + TRY_AGAIN;
    }

    fn settle_all(&mut self, keys: BTreeMap<String, BTreeSet<ClientID>>) -> u64 {
        let _running = context::run_as("collab");
        let mut written = 0;
        // Files that go come first (see `materialize`).
        let (gone, there) = {
            let guard = self.awareness.lock_recover();
            let txn = guard.doc().transact();
            (keys.into_iter()).partition::<Vec<_>, _>(|(key, _)| {
                FOLDS_CASE && document::read_entry(&txn, &self.files, key).is_none()
            })
        };
        for keys in [gone, there] {
            if keys.len() > 1 {
                let shared = {
                    let guard = self.awareness.lock_recover();
                    let txn = guard.doc().transact();
                    let read = |(key, _): &(String, _)| {
                        Some((key.clone(), document::read_entry(&txn, &self.files, key)?))
                    };
                    keys.iter().filter_map(read).collect::<Vec<_>>()
                };
                self.prepare(shared.iter().map(|(key, content)| (key, content)));
            }
            for (key, mut writers) in keys {
                let mut settled = self.settle(&key, &mut writers);
                for _ in 0..5 {
                    if !matches!(&settled, Err(error) if error.is::<SavedMeanwhile>()) {
                        break;
                    }
                    settled = self.settle(&key, &mut writers);
                }
                match settled {
                    Ok(is_new) => {
                        written += u64::from(is_new);
                        self.stats.problem(&key, None);
                    }
                    Err(error) => self.failed_with(key, writers, &error),
                }
            }
        }
        self.prepared.clear();
        written
    }

    fn count_files(&self) {
        let files = self.ledger.len() as u64;
        self.stats.files.store(files, Ordering::Release);
    }

    /// Whether the folder is as a project is. One that was deleted, moved or
    /// emptied says nothing about what the others should have.
    fn is_whole(&self) -> bool {
        project_file_present(&self.root) || !self.ledger.keys().any(|key| changes_inputs(key))
    }

    /// A folder goes file by file, so some of them were deleted for everybody
    /// before it was seen that all go.
    fn bring_back(&mut self) {
        let awareness = self.awareness.clone();
        for (at, key) in std::mem::take(&mut self.deleted) {
            let line = self.versions.line(&key).cloned().unwrap_or_default();
            if at.elapsed() > BRING_BACK || !line.tip().is_some_and(VersionId::is_gone) {
                continue;
            }
            let Some(content) = self.versions.latest_content(&key) else {
                continue;
            };
            let guard = awareness.lock_recover();
            let mut txn = document::transact_local(guard.doc());
            if document::read_entry(&txn, &self.files, &key).is_some() {
                continue;
            }
            let mut line = line;
            line.go_on(hash_of(Some(&content)), true);
            self.publish(&mut txn, &key, None, Some(&content), &line);
            drop(txn);
            drop(guard);
            // The log went with the folder.
            let _ = self.versions.note(&key, line, Some(&content));
            self.failed.entry(key).or_default();
        }
    }

    /// Keeps going until `stop`, then takes in what was saved last.
    pub(crate) fn run(&mut self, stop: &AtomicBool) -> Result<()> {
        let mut pending = BTreeSet::<PathBuf>::new();
        let mut last_event = Instant::now();
        let mut rescan = false;
        while !stop.load(Ordering::Acquire) {
            match self.watcher.receiver().recv_timeout(POLL) {
                Ok(Ok(event)) => {
                    last_event = Instant::now();
                    for path in event.paths {
                        pending.insert(path);
                    }
                }
                Ok(Err(_)) => rescan = true,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    bail!("The folder could not be watched any more");
                }
            }
            if self.watcher.take_overflowed() {
                rescan = true;
            }
            if !self.is_whole() {
                self.bring_back();
                self.stats.set_error(Some(format!(
                    "The project is gone from {}, so nothing is shared at the moment and nothing is deleted for the others. Put it back, or leave with `rbx collab stop`",
                    self.root.display()
                )));
                rescan = true;
                continue;
            }
            // Keep notifications queued while a project request publishes its
            // files. A stopped mirror must not wait behind that request.
            let _project_access = match project_access::try_acquire(&self.root) {
                Ok(Some(held)) => held,
                Ok(None) => continue,
                Err(error) => {
                    self.stats.set_error(Some(format!("{error:#}")));
                    continue;
                }
            };
            let mut outcome = self.flush_remote();
            if self.settling.as_ref().is_some_and(JoinHandle::is_finished) {
                self.settling = None;
                outcome = outcome.and(self.versions.settled());
            }
            if rescan && last_event.elapsed() >= SETTLE {
                pending.clear();
                let scanned = self.rescan();
                rescan = !matches!(scanned, Ok(true));
                outcome = outcome.and(scanned.map(|_| ()));
            } else if !pending.is_empty() && last_event.elapsed() >= SETTLE {
                let paths = std::mem::take(&mut pending);
                let flushed = self.flush_local(paths);
                rescan |= !matches!(flushed, Ok(true));
                outcome = outcome.and(flushed.map(|_| ()));
            }
            self.stats
                .set_error(outcome.err().map(|error| format!("{error:#}")));
        }
        // Whoever stops the session has the project's lock and waits for this.
        if self.is_whole() {
            let _ = self.flush_remote();
            let _ = self.rescan();
        }
        if let Some(settling) = self.settling.take() {
            let root = self.root.clone();
            std::thread::spawn(move || settle_after(&root, settling));
        }
        Ok(())
    }

    /// Notes that every file of the project is in the room.
    pub(crate) fn complete(&self) {
        let guard = self.awareness.lock_recover();
        let meta = document::meta_map(guard.doc());
        let mut txn = document::transact_local(guard.doc());
        document::set_meta(&mut txn, &meta, document::COMPLETE, "1");
    }

    /// Compares every file; false where that has to be done again.
    fn rescan(&mut self) -> Result<bool> {
        self.follow_inputs();
        let disk = self.disk_snapshot()?;
        let mut changed = BTreeMap::new();
        for (key, bytes) in &disk {
            if self.agreed(key) != fnv1a(bytes) {
                changed.insert(key.clone(), BTreeSet::new());
            }
        }
        let gone = (self.ledger.keys())
            .filter(|key| !disk.contains_key(*key))
            .filter(|key| {
                path_for(&self.root, key).is_none_or(|path| !is_there(&self.root, &path))
            });
        let gone = gone_for_good(&self.root, gone.cloned().collect());
        let is_all = self.may_delete(gone.len());
        if is_all {
            changed.extend(gone.into_iter().map(|key| (key, BTreeSet::new())));
        }
        self.settle_all(changed);
        self.count_files();
        Ok(is_all)
    }

    /// Whether as many files as this may be deleted for everybody: most of a
    /// project goes only when it stays gone, and not while its folder is just
    /// being removed or replaced.
    fn may_delete(&mut self, gone: usize) -> bool {
        let before = self.deleted.iter().rev();
        let before = before.take_while(|(at, _)| at.elapsed() < BIG_LOSS_WAIT);
        let before = before.count();
        let all = self.ledger.len() + before;
        if gone + before <= 20 || (gone + before) * 2 < all {
            self.big_loss = None;
            return true;
        }
        let since = *self.big_loss.get_or_insert_with(Instant::now);
        let may = since.elapsed() >= BIG_LOSS_WAIT && self.is_whole();
        if may {
            self.big_loss = None;
        }
        may
    }

    /// Takes in the files at `paths`; false where the whole folder has to be
    /// compared.
    fn flush_local(&mut self, paths: BTreeSet<PathBuf>) -> Result<bool> {
        // A saved file that changes which files the project shares (its link
        // manifest, the project file) is read first, so the batch is filtered
        // against the inputs it names and files it adds are published at once.
        if paths
            .iter()
            .any(|path| key_for(&self.root, path).is_some_and(|key| changes_inputs(&key)))
            && self.follow_inputs()
        {
            return self.rescan();
        }
        let mut changed = BTreeMap::new();
        let mut gone = Vec::new();
        let mut is_folder = false;
        for path in paths {
            if is_ignored(&path) {
                continue;
            }
            if path.is_dir() {
                is_folder |= (self.watched_directories.iter())
                    .any(|directory| directory.starts_with(&path) || path.starts_with(directory));
                continue;
            }
            let Some(key) = key_for(&self.root, &path) else {
                continue;
            };
            // Only files the project shares travel; a file saved elsewhere in
            // the folder, such as an .env, stays local.
            if is_there(&self.root, &path) {
                if self.is_input(&path) || self.ledger.contains_key(&key) {
                    changed.insert(key, BTreeSet::new());
                }
            } else if self.ledger.contains_key(&key) {
                gone.push(key);
            }
        }
        if is_folder {
            return self.rescan();
        }
        let gone = gone_for_good(&self.root, gone);
        if !self.may_delete(gone.len()) {
            return Ok(false);
        }
        changed.extend(gone.into_iter().map(|key| (key, BTreeSet::new())));
        self.settle_all(changed);
        self.count_files();
        Ok(true)
    }

    fn flush_remote(&mut self) -> Result<()> {
        let mut keys = std::mem::take(&mut *self.dirty.lock_recover());
        if !self.failed.is_empty() && self.try_again <= Instant::now() {
            for (key, writers) in std::mem::take(&mut self.failed) {
                keys.entry(key).or_default().extend(writers);
            }
        }
        if keys.is_empty() {
            return Ok(());
        }
        let project_changed = keys.keys().any(|key| changes_inputs(key));
        let written = self.settle_all(keys);
        self.stats
            .remote_changes
            .fetch_add(written, Ordering::AcqRel);
        self.count_files();
        if project_changed && self.follow_inputs() {
            self.rescan()?;
        }
        Ok(())
    }
}

/// Notes what `settling` did for a session that ended before it was done. One
/// that began in the folder since sees to it itself.
fn settle_after(root: &Path, settling: JoinHandle<()>) {
    if settling.join().is_ok()
        && root.join(".renium").is_dir()
        && let Ok(mut versions) = Versions::open(root)
        && versions.shared().arriving.is_some()
    {
        _ = versions.settled();
    }
}

/// Has the disk hold the files at `paths` while people already work with them.
fn settle_files(paths: Vec<PathBuf>) -> Result<JoinHandle<()>> {
    let settle = rayon::ThreadPoolBuilder::new()
        .num_threads(MOST_SETTLING)
        .start_handler(|_| give_way())
        .build()?;
    Ok(std::thread::spawn(move || {
        // One that is gone or locked meanwhile is somebody's newer file.
        settle.install(|| paths.par_iter().for_each(|path| _ = settle_file(path)));
    }))
}

pub(crate) fn watch_inputs(root: &Path) -> Result<(BTreeSet<PathBuf>, BTreeSet<PathBuf>)> {
    let mut files = BTreeSet::new();
    let mut directories = BTreeSet::new();
    if project_file_present(root) {
        let loaded = config::load_project(None, Some(root))
            .with_context(|| format!("Could not load the project at {}", root.display()))?;
        let inputs = config::project_watch_inputs(&loaded)?;
        files.extend(inputs.files.into_iter().map(|path| absolute(path, root)));
        directories.extend(
            inputs
                .directories
                .into_iter()
                .map(|path| absolute(path, root)),
        );
    }
    files.extend(root_files(root));
    for path in crate::project::package_links::project_link_inputs(root) {
        if path.is_dir() {
            directories.insert(path);
        } else {
            files.insert(path);
        }
    }
    Ok((files, directories))
}

/// The files at the root of a project that are shared whatever it maps.
fn root_files(root: &Path) -> BTreeSet<PathBuf> {
    let names = [
        "renium.project.jsonc",
        ".gitignore",
        ".gitattributes",
        "wally.toml",
        "aftman.toml",
        "rokit.toml",
        "selene.toml",
        ".luaurc",
    ];
    names.iter().map(|name| root.join(name)).collect()
}

/// Saved files that change which files the mirror shares.
fn changes_inputs(key: &str) -> bool {
    key == "renium-link.json" || key.rsplit('/').next() == Some("renium.project.jsonc")
}

fn absolute(path: PathBuf, root: &Path) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        root.join(path)
    }
}

/// The bytes of a file, `None` where it is gone.
fn read_settled(path: &Path) -> Result<Option<Vec<u8>>> {
    let mut attempt = 0;
    loop {
        match std::fs::read(path) {
            Ok(bytes) => return Ok(Some(bytes)),
            Err(error) if attempt < 5 && matches!(error.raw_os_error(), Some(32 | 33)) => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(20 * attempt));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if is_gone(path) {
                    return Ok(None);
                }
            }
            Err(error) => {
                return Err(error).with_context(|| format!("Could not read {}", path.display()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_save_while_the_file_is_replaced_or_removed_stays() {
        let folder = std::env::temp_dir().join(format!("renium-swap-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("a.luau");
        for (before, is_removal) in [(Some("old"), false), (None, false), (Some("old"), true)] {
            for is_saved in [false, true] {
                let _ = std::fs::remove_file(&path);
                if let Some(before) = before {
                    std::fs::write(&path, before).unwrap();
                }
                let asked = std::cell::Cell::new(0);
                let check = |at: &Path| {
                    let held = std::fs::read_to_string(at).ok();
                    asked.set(asked.get() + 1);
                    if is_saved && asked.get() == 1 {
                        std::fs::write(&path, "saved").unwrap();
                    }
                    match held.as_deref() == before {
                        true => Ok(()),
                        false => Err(SavedMeanwhile.into()),
                    }
                };
                let done = match is_removal {
                    true => remove_file_if(&path, check),
                    false => {
                        let new = Prepared::new(&path, b"new", true).unwrap();
                        atomic_write_file_if(&new, &path, b"new", check)
                    }
                };
                assert_eq!(done.is_err(), is_saved);
                let expected = match (is_saved, is_removal) {
                    (true, _) => Some("saved"),
                    (false, true) => None,
                    (false, false) => Some("new"),
                };
                assert_eq!(std::fs::read_to_string(&path).ok().as_deref(), expected);
                let left = std::fs::read_dir(&folder).unwrap().count();
                assert_eq!(left, usize::from(expected.is_some()));
            }
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn remote_keys_stay_inside_the_project() {
        let root = Path::new("E:/proj");
        for key in [
            "../escaped.txt",
            "src/../../escaped.txt",
            "/etc/passwd",
            "C:/Windows/notepad.exe",
            "src\\..\\x.luau",
            "src//a.luau",
            "./a.luau",
            ".git/hooks/pre-commit",
            ".renium/config.json",
            "a\0b",
        ] {
            assert_eq!(path_for(root, key), None, "{key}");
        }
        // Only Windows has no such names.
        assert_eq!(path_for(root, "src/What?.luau").is_none(), cfg!(windows));
    }

    use yrs::updates::decoder::Decode;
    use yrs::{ReadTxn, Update};

    const FILE: &str = "selene.toml";
    const PROJECT: &str = r#"{"schemaVersion": 1}"#;
    const FIVE: &str = "line 1\nline 2\nline 3\nline 4\nline 5\n";

    struct Side {
        root: PathBuf,
        awareness: Arc<Mutex<Awareness>>,
        mirror: Option<Mirror>,
    }

    impl Side {
        fn new(tag: &str, client: u64) -> Side {
            let root =
                crate::system::files::create_unique_directory(&std::env::temp_dir(), tag).unwrap();
            std::fs::write(root.join(FILE), FIVE).unwrap();
            Side {
                root,
                awareness: Arc::new(Mutex::new(Awareness::new(document::new_doc_with_client(
                    client,
                )))),
                mirror: None,
            }
        }

        fn open(&mut self, name: &str) -> &mut Mirror {
            let mirror = Mirror::open(
                &self.root,
                name,
                self.awareness.clone(),
                Arc::new(MirrorStats::default()),
            )
            .unwrap();
            self.mirror.insert(mirror)
        }

        /// Takes in the room and waits for the disk, as Windows leaves a file
        /// that is deleted there until everybody has closed it.
        fn take_room(&mut self, belongs: bool) {
            let mirror = self.mirror();
            mirror.materialize(belongs, true, "").unwrap();
            let settling = mirror.settling.as_ref();
            while settling.is_some_and(|settling| !settling.is_finished()) {
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        fn mirror(&mut self) -> &mut Mirror {
            self.mirror.as_mut().unwrap()
        }

        fn save(&mut self, text: &str) {
            std::fs::write(self.root.join(FILE), text).unwrap();
        }

        fn flush_save(&mut self) {
            let path = self.root.join(FILE);
            self.mirror().flush_local(BTreeSet::from([path])).unwrap();
        }

        /// Whoever saves now read the file as it is now.
        fn has_read(&mut self) {
            if let Some(entry) = self.mirror().ledger.get_mut(FILE) {
                entry.replaced.clear();
            }
        }

        fn read(&self) -> String {
            std::fs::read_to_string(self.root.join(FILE)).unwrap()
        }
    }

    impl Drop for Side {
        fn drop(&mut self) {
            self.mirror = None;
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn send(from: &Side, to: &Side) {
        let state = to.awareness.lock_recover().doc().transact().state_vector();
        let update = from
            .awareness
            .lock_recover()
            .doc()
            .transact()
            .encode_state_as_update_v1(&state);
        let guard = to.awareness.lock_recover();
        let mut txn = document::transact_remote(guard.doc());
        txn.apply_update(Update::decode_v1(&update).unwrap())
            .unwrap();
    }

    #[test]
    fn a_folder_that_a_power_cut_caught_while_the_room_came_is_new_to_it() {
        let (host, mut guest) = joined_pair();
        assert!(
            guest.mirror().was_in(""),
            "a program that ended tears no file"
        );
        let earlier = computer_started() - Duration::from_secs(3600);
        let mut shared = guest.mirror().versions.shared().clone();
        assert!(shared.arriving.replace(earlier).is_some());
        guest.mirror().versions.rename(shared).unwrap();
        assert!(!guest.mirror().was_in(""));
        guest.mirror().run(&AtomicBool::new(true)).unwrap();
        guest.mirror = None;
        let started = Instant::now();
        while Versions::open(&guest.root)
            .unwrap()
            .shared()
            .arriving
            .is_some()
        {
            assert!(started.elapsed() < Duration::from_secs(30));
            std::thread::sleep(POLL);
        }
        guest.restart(3, &host, "guest");
        assert_eq!(guest.read(), FIVE);
    }

    fn joined_pair() -> (Side, Side) {
        join(Side::new("collab-host", 1), Side::new("collab-guest", 2))
    }

    #[test]
    fn background_collaboration_keeps_remote_edits_queued_during_settlement() {
        let (mut host, mut guest) = joined_pair();
        host.save("remote edit\n");
        host.flush_save();
        send(&host, &guest);
        let context = crate::automation::BoundContext {
            id: 1,
            initialized: true,
            project: guest
                .root
                .join("renium.project.jsonc")
                .display()
                .to_string(),
            root: guest.root.display().to_string(),
            source: guest.root.join("src").display().to_string(),
            experience: String::new(),
            resource_lease: None,
            place_id: None,
            game_id: None,
            selector: String::new(),
            runtime_id: Some("collab-settle".into()),
            plugin_build: None,
            fingerprint: String::new(),
        };
        crate::automation::reconcile::import_settle::fixture_running_import(&context).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let mut mirror = guest.mirror.take().unwrap();
        let task = std::thread::spawn(move || {
            mirror.run(&worker_stop).unwrap();
            mirror
        });
        std::thread::sleep(POLL * 3);
        let stayed = guest.read() == FIVE;
        crate::automation::reconcile::import_settle::finish_request(None).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        // The mirror replaces the file; a read can land between its two steps.
        let unchanged =
            || std::fs::read_to_string(guest.root.join(FILE)).map_or(true, |text| text == FIVE);
        while unchanged() && Instant::now() < deadline {
            std::thread::sleep(POLL);
        }
        stop.store(true, Ordering::Release);
        guest.mirror = Some(task.join().unwrap());
        assert!(stayed, "the collaboration worker wrote through settlement");
        assert_eq!(guest.read(), "remote edit\n");
    }

    fn join(mut host: Side, mut guest: Side) -> (Side, Side) {
        host.open("host").seed_from_disk("").unwrap();
        send(&host, &guest);
        guest.open("guest");
        guest.take_room(false);
        (host, guest)
    }

    fn exchange(host: &mut Side, guest: &mut Side) {
        send(host, guest);
        send(guest, host);
        guest.mirror().flush_remote().unwrap();
        host.mirror().flush_remote().unwrap();
    }

    #[test]
    fn the_link_manifest_and_local_link_sources_reach_a_guest() {
        let mut host = Side::new("collab-link-host", 1);
        let links = host.root.join("links");
        std::fs::create_dir_all(links.join("Folder")).unwrap();
        std::fs::write(links.join("shared.renium"), [0u8, 1, 2]).unwrap();
        std::fs::write(links.join("Logger.luau"), "return \"v1\"\n").unwrap();
        std::fs::write(links.join("Folder").join("Inner.luau"), "return 1\n").unwrap();
        std::fs::write(links.join("unlinked.luau"), "return 0\n").unwrap();
        let link = |id: &str, path: &str| {
            serde_json::json!({
                "id": id, "readOnly": true, "source": {"type": "local", "path": path},
                "targets": [{"service": "ReplicatedStorage", "path": ["ReplicatedStorage", id]}]
            })
        };
        let manifest = serde_json::json!({
            "version": 1,
            "links": [
                link("shared", "links/shared.renium"),
                link("logger", "links/Logger.luau"),
                link("folder", "links/Folder"),
                link("global", "~global/x.renium"),
                link("escape", "../escape.luau"),
            ],
            "broken": [],
        });
        std::fs::write(host.root.join("renium-link.json"), manifest.to_string()).unwrap();
        host.open("host").seed_from_disk("").unwrap();
        let mut guest = Side::new("collab-link-guest", 2);
        send(&host, &guest);
        guest.open("guest");
        guest.take_room(false);
        for file in [
            "renium-link.json",
            "links/shared.renium",
            "links/Logger.luau",
            "links/Folder/Inner.luau",
        ] {
            assert_eq!(
                std::fs::read(guest.root.join(file)).ok(),
                std::fs::read(host.root.join(file)).ok(),
                "{file}"
            );
        }
        assert!(!guest.root.join("links/unlinked.luau").exists());
    }

    #[test]
    fn a_save_made_from_the_text_a_remote_edit_just_replaced_keeps_that_edit() {
        let (mut host, mut guest) = joined_pair();
        host.save("line 1 host\nline 2\nline 3\nline 4\nline 5\n");
        host.flush_save();
        send(&host, &guest);
        guest.mirror().flush_remote().unwrap();
        assert_eq!(
            guest.read(),
            "line 1 host\nline 2\nline 3\nline 4\nline 5\n"
        );
        guest.save("line 1\nline 2\nline 3\nline 4\nline 5 guest\n");
        guest.flush_save();
        exchange(&mut host, &mut guest);
        let merged = "line 1 host\nline 2\nline 3\nline 4\nline 5 guest\n";
        assert_eq!(guest.read(), merged);
        assert_eq!(host.read(), merged);
        guest.save("line 1\nline 2\nline 3\nline 4\nline 5 guest\n");
        guest.flush_save();
        exchange(&mut host, &mut guest);
        assert_eq!(
            guest.read(),
            merged,
            "a repeated stale save keeps the merge"
        );
        assert_eq!(host.read(), merged);
        for rescan in [false, true] {
            crate::system::files::away_for_a_moment(&host.root.join(FILE));
            match rescan {
                true => drop(host.mirror().rescan().unwrap()),
                false => host.flush_save(),
            }
            exchange(&mut host, &mut guest);
            assert_eq!(guest.read(), merged, "a file being replaced is no deletion");
        }
    }

    /// It can go at any moment, also right before it is read for the room.
    #[test]
    fn a_file_that_goes_for_a_moment_as_it_is_read_stays_in_the_room() {
        let (mut host, mut guest) = joined_pair();
        crate::system::files::away_for_a_moment(&host.root.join(FILE));
        // One that only the room has costs no second look at the disk.
        let new = host.mirror().settle("wally.toml", &mut BTreeSet::new());
        assert!(!new.unwrap() && !host.root.join(FILE).exists());
        let read = host.mirror().settle(FILE, &mut BTreeSet::new());
        assert_eq!(read.unwrap_err().to_string(), "it is being replaced");
        exchange(&mut host, &mut guest);
        assert_eq!(guest.read(), FIVE);
    }

    #[test]
    fn a_crlf_save_merges_with_a_remote_edit_that_arrived_first() {
        let (mut host, mut guest) = joined_pair();
        host.save("line 1 host\nline 2\nline 3\nline 4\nline 5\n");
        guest.save("line 1\r\nline 2\r\nline 3\r\nline 4\r\nline 5 guest\r\n");
        host.flush_save();
        send(&host, &guest);
        guest.mirror().flush_remote().unwrap();
        exchange(&mut host, &mut guest);
        let merged = "line 1 host\nline 2\nline 3\nline 4\nline 5 guest\n";
        assert_eq!(guest.read(), merged);
        assert_eq!(host.read(), merged);
    }

    #[test]
    fn a_crlf_save_merges_with_a_concurrent_remote_edit() {
        let (mut host, mut guest) = joined_pair();
        host.save("line 1 host\nline 2\nline 3\nline 4\nline 5\n");
        guest.save("line 1\r\nline 2\r\nline 3\r\nline 4\r\nline 5 guest\r\n");
        host.flush_save();
        guest.flush_save();
        meet(&mut host, &mut guest);
        let merged = "line 1 host\nline 2\nline 3\nline 4\nline 5 guest\n";
        assert_eq!(guest.read(), merged);
        assert_eq!(host.read(), merged);
    }

    #[test]
    fn crlf_edits_of_the_same_line_flushed_before_either_arrives_keep_both_versions_between_markers()
     {
        let (mut host, mut guest) = joined_pair();
        host.save("line 1\nline 2\nline 3 host\nline 4\nline 5\n");
        guest.save("line 1\r\nline 2\r\nline 3 guest\r\nline 4\r\nline 5\r\n");
        host.flush_save();
        guest.flush_save();
        exchange(&mut host, &mut guest);
        exchange(&mut host, &mut guest);
        let merged = "line 1\nline 2\n<<<<<<< host\nline 3 host\n=======\nline 3 guest\n>>>>>>> room\nline 4\nline 5\n";
        assert_eq!(host.read(), merged);
        assert_eq!(guest.read(), merged);
    }

    /// Lets both sides send, and once more for what a merge made.
    fn meet(host: &mut Side, guest: &mut Side) {
        for _ in 0..3 {
            exchange(host, guest);
        }
    }

    impl Side {
        /// The background process ends and starts again: only the disk stays.
        fn restart(&mut self, client: u64, room: &Side, name: &str) {
            self.mirror = None;
            self.awareness = Arc::new(Mutex::new(Awareness::new(document::new_doc_with_client(
                client,
            ))));
            send(room, self);
            assert!(self.open(name).was_in(""));
            self.take_room(true);
        }
    }

    /// Two people with two files each, which lie in the folder itself.
    const OTHER: &str = "wally.toml";

    fn joined_pair_with_two_files() -> (Side, Side) {
        let sides = [
            Side::new("collab-two-host", 1),
            Side::new("collab-two-guest", 2),
        ];
        for side in &sides {
            std::fs::write(side.root.join(OTHER), FIVE).unwrap();
        }
        let [host, guest] = sides;
        join(host, guest)
    }

    fn save_both(side: &Side, text: &str) {
        for file in [FILE, OTHER] {
            std::fs::write(side.root.join(file), text).unwrap();
        }
    }

    /// How many files still wait beside their places.
    fn waiting(folder: &Path) -> usize {
        let beside = crate::system::files::temp_path_for(&folder.join(FILE));
        std::fs::read_dir(beside.parent().unwrap()).map_or(0, |entries| {
            let names = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
            (names.filter(|name| name.starts_with(FILE) || name.starts_with(OTHER)))
                .filter(|name| name != FILE && name != OTHER)
                .count()
        })
    }

    #[test]
    fn a_folder_that_comes_to_a_room_does_not_wait_for_the_disk_file_by_file() {
        use crate::system::files::{FORCED, FORCED_BY_ALL};

        let name = "collab::mirror::tests::a_folder_that_comes_to_a_room_does_not_wait_for_the_disk_file_by_file";
        if !crate::tests::support::runs_in_its_own_process(name) {
            return;
        }
        let forced = |text: &str| {
            let mut host = Side::new("collab-wait-host", 1);
            let mut guest = Side::new("collab-wait-guest", 2);
            save_both(&host, FIVE);
            save_both(&guest, text);
            host.open("host").seed_from_disk("").unwrap();
            send(&host, &guest);
            guest.open("guest");
            let forced = || (FORCED.get(), FORCED_BY_ALL.load(Ordering::Acquire));
            let before = forced();
            guest.take_room(false);
            assert_eq!(guest.read(), FIVE);
            let after = forced();
            (after.0 - before.0, after.1 - before.1)
        };
        // Other threads do it once the files are there.
        assert_eq!([forced("mine\n"), forced(FIVE)], [(0, 2); 2]);
    }

    #[test]
    fn what_changed_while_nothing_ran_is_given_to_the_disk_at_once() {
        let (mut host, mut guest) = joined_pair_with_two_files();
        save_both(&host, "new\n");
        host.mirror().rescan().unwrap();
        let before = crate::system::files::FORCED.get();
        guest.restart(3, &host, "guest");
        assert_eq!(guest.read(), "new\n");
        assert_eq!(crate::system::files::FORCED.get(), before);
    }

    #[test]
    fn an_edit_that_comes_to_a_folder_of_the_room_is_held_by_the_disk() {
        let (mut host, mut guest) = joined_pair();
        host.save("new\n");
        host.flush_save();
        send(&host, &guest);
        let before = crate::system::files::FORCED.get();
        guest.mirror().flush_remote().unwrap();
        assert_eq!(guest.read(), "new\n");
        assert_eq!(crate::system::files::FORCED.get(), before + 1);
    }

    #[test]
    fn a_file_that_is_as_in_the_room_is_not_written_again() {
        let mut host = Side::new("collab-same-host", 1);
        let mut guest = Side::new("collab-same-guest", 2);
        let earlier = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        let path = guest.root.join(FILE);
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(earlier).unwrap();
        drop(file);
        host.open("host").seed_from_disk("").unwrap();
        send(&host, &guest);
        guest.open("guest");
        guest.take_room(false);
        let saved = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(saved, earlier);
    }

    /// Somebody with a project of `count` scripts, and where these lie.
    fn with_scripts(tag: &str, count: usize) -> (Side, Vec<PathBuf>) {
        let mut side = Side::new(tag, 1);
        std::fs::write(side.root.join("renium.project.jsonc"), PROJECT).unwrap();
        let folder = side.root.join("src/ServerScriptService");
        std::fs::create_dir_all(&folder).unwrap();
        let scripts = (0..count).map(|at| folder.join(format!("S{at}.server.luau")));
        let scripts = scripts.collect::<Vec<_>>();
        for script in &scripts {
            std::fs::write(script, "return 1\n").unwrap();
        }
        side.open("host").seed_from_disk("").unwrap();
        assert!(side.mirror().ledger.len() > count);
        (side, scripts)
    }

    #[test]
    fn most_of_a_project_goes_only_when_it_stays_gone() {
        let (mut side, scripts) = with_scripts("collab-loss", 25);
        for script in &scripts {
            std::fs::remove_file(script).unwrap();
        }
        let gone = scripts.iter().cloned().collect();
        assert!(!side.mirror().flush_local(gone).unwrap());
        assert!(side.mirror().ledger.len() > 25);

        // Nobody says anything about them after that.
        let (mut side, scripts) = with_scripts("collab-loss-live", 25);
        let mut mirror = side.mirror.take().unwrap();
        let stats = Arc::clone(&mirror.stats);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let task = std::thread::spawn(move || {
            mirror.run(&stopped).unwrap();
            mirror
        });
        for script in &scripts {
            std::fs::remove_file(script).unwrap();
        }
        let started = Instant::now();
        while stats.local_changes.load(Ordering::Acquire) < 25
            && started.elapsed() < Duration::from_secs(30)
        {
            std::thread::sleep(POLL);
        }
        let deleted = stats.local_changes.load(Ordering::Acquire);
        stop.store(true, Ordering::Release);
        side.mirror = Some(task.join().unwrap());
        assert_eq!(deleted, 25);
    }

    #[test]
    fn a_folder_gone_when_the_session_ends_deletes_nothing() {
        let (mut side, _) = with_scripts("collab-gone", 2);
        let before = side.mirror().ledger.len();
        std::fs::remove_file(side.root.join("renium.project.jsonc")).unwrap();
        std::fs::remove_dir_all(side.root.join("src")).unwrap();
        side.mirror().run(&AtomicBool::new(true)).unwrap();
        assert_eq!(side.mirror().ledger.len(), before);
    }

    #[test]
    fn a_new_folder_and_a_new_link_bring_their_files() {
        let (mut side, _) = with_scripts("collab-new", 1);
        let folder = side.root.join("src/ServerScriptService/Kit");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("New.luau"), "return 1\n").unwrap();
        let has = |side: &mut Side, key: &str| side.mirror().ledger.contains_key(key);
        side.mirror().flush_local(BTreeSet::from([folder])).unwrap();
        assert!(has(&mut side, "src/ServerScriptService/Kit/New.luau"));

        std::fs::create_dir(side.root.join("links")).unwrap();
        std::fs::write(side.root.join("links/Logger.luau"), "return 1\n").unwrap();
        let manifest = serde_json::json!({"version": 1, "broken": [], "links": [{
            "id": "logger", "readOnly": true,
            "source": {"type": "local", "path": "links/Logger.luau"},
            "targets": [{"service": "ReplicatedStorage", "path": ["ReplicatedStorage", "Logger"]}]
        }]});
        let path = side.root.join("renium-link.json");
        std::fs::write(&path, manifest.to_string()).unwrap();
        side.mirror().flush_local(BTreeSet::from([path])).unwrap();
        assert!(has(&mut side, "links/Logger.luau"));
    }

    #[test]
    fn a_file_nobody_saved_is_not_read_and_one_that_failed_not_at_once() {
        let (mut host, _guest) = joined_pair_with_two_files();
        save_both(&host, "new\n");
        host.flush_save();
        let agreed = [FILE, OTHER].map(|file| host.mirror().agreed(file));
        let hashes = ["new\n", FIVE].map(|text| fnv1a(text.as_bytes()));
        assert_eq!(agreed, hashes);
        let mirror = host.mirror();
        mirror.failed.insert(OTHER.into(), BTreeSet::new());
        mirror.try_again = Instant::now() + Duration::from_secs(3600);
        mirror.flush_remote().unwrap();
        assert!(mirror.failed.contains_key(OTHER));
        mirror.try_again = Instant::now();
        mirror.flush_remote().unwrap();
        assert!(mirror.failed.is_empty());
    }

    #[test]
    fn a_save_that_met_another_version_keeps_what_gave_way() {
        let (mut host, mut guest) = joined_pair();
        host.save("line 1 host\nline 2\nline 3\nline 4\nline 5\n");
        host.flush_save();
        let theirs = Content::Text(host.read());
        guest.save("line 1\nline 2\nline 3\nline 4\nline 5 guest\n");
        send(&host, &guest);
        guest.flush_save();
        assert!(guest.read().contains("host") && guest.read().contains("guest"));
        let id = VersionId::first(hash_of(Some(&theirs)));
        let kept = guest.mirror().versions.content(FILE, id);
        assert_eq!(kept, Some(Some(theirs)), "others may go on from it");

        meet(&mut host, &mut guest);
        for (side, bytes) in [(&mut host, [0xff, 1]), (&mut guest, [0xff, 2])] {
            side.has_read();
            std::fs::write(side.root.join(FILE), bytes).unwrap();
        }
        host.flush_save();
        send(&host, &guest);
        guest.flush_save();
        let told = guest.mirror().stats.overruled.lock_recover().len();
        assert_eq!(told, 1);
    }

    #[test]
    fn many_files_are_written_beside_their_places_first() {
        let (_host, mut guest) = joined_pair_with_two_files();
        let new = Content::Text("new\n".into());
        let same = Content::Text(FIVE.into());
        let [file, other] = [FILE, OTHER].map(String::from);
        let mirror = guest.mirror();
        mirror.prepare([(&file, &new), (&other, &same)].into_iter());
        assert!(mirror.prepared.is_empty(), "one file is written at once");
        mirror.prepare([(&file, &new), (&other, &new)].into_iter());
        assert_eq!(mirror.prepared.len(), 2);
        assert_eq!(waiting(&guest.root), 2);
        for key in [&file, &other] {
            guest.mirror().put(key, Some(&new), Source::Remote).unwrap();
        }
        assert_eq!(waiting(&guest.root), 0);
        assert_eq!(guest.read(), "new\n");
    }

    #[test]
    fn what_was_written_beside_a_file_goes_when_the_file_has_it_already() {
        let (mut host, mut guest) = joined_pair_with_two_files();
        let mut text = FIVE.to_string();
        for is_restart in [false, true] {
            text = text.replacen("line 1", "line 1 host", 1);
            save_both(&host, &text);
            host.mirror().rescan().unwrap();
            let mine = text.replacen("line 5", "line 5 guest", 1);
            if is_restart {
                guest.mirror = None;
                save_both(&guest, &mine);
                guest.restart(3, &host, "guest");
            } else {
                save_both(&guest, &mine);
                send(&host, &guest);
                guest.mirror().flush_remote().unwrap();
            }
            assert_eq!(guest.read(), mine);
            assert_eq!(waiting(&guest.root), 0);
            send(&guest, &host);
            host.mirror().flush_remote().unwrap();
            assert_eq!(host.read(), mine);
            text = mine;
        }
    }

    #[test]
    fn a_text_taken_back_keeps_its_place_among_the_versions() {
        let (mut host, _guest) = joined_pair();
        let hash = |text: &str| hash_of(Some(&Content::Text(text.into())));
        let mut expected = Lineage::default();
        expected.go_on(hash(FIVE), false);
        for text in ["other\n", FIVE, "last\n"] {
            host.save(text);
            host.flush_save();
            expected.go_on(hash(text), true);
        }
        assert_eq!(host.mirror().versions.line(FILE), Some(&expected));
    }

    #[test]
    fn several_saves_apart_from_each_other_keep_both_versions_marked_and_like_ones_once() {
        let (mut host, mut guest) = joined_pair();
        for turn in 0..3 {
            host.save(&format!(
                "line 1\nline 2 host {turn}\nline 3\nline 4\nline 5\n"
            ));
            host.flush_save();
            guest.save(&format!(
                "line 1\nline 2 guest {turn}\nline 3\nline 4 both\nline 5\n"
            ));
            guest.flush_save();
        }
        host.save("line 1\nline 2 host 2\nline 3\nline 4 both\nline 5\n");
        host.flush_save();
        meet(&mut host, &mut guest);
        let merged = "line 1\n<<<<<<< host\nline 2 host 2\n=======\nline 2 guest 2\n>>>>>>> room\nline 3\nline 4 both\nline 5\n";
        assert_eq!(host.read(), merged);
        assert_eq!(guest.read(), merged);
        let conflicts = |side: &mut Side| side.mirror().stats.conflicts.lock_recover().len();
        assert_eq!([conflicts(&mut host), conflicts(&mut guest)], [1, 1]);
        guest.has_read();
        guest.save(FIVE);
        guest.flush_save();
        meet(&mut host, &mut guest);
        assert_eq!(host.read(), FIVE);
        assert_eq!([conflicts(&mut host), conflicts(&mut guest)], [0, 0]);
    }

    #[test]
    fn a_new_file_of_the_project_travels_and_what_lies_beside_it_stays() {
        let host = Side::new("collab-beside-host", 1);
        std::fs::write(host.root.join("renium.project.jsonc"), PROJECT).unwrap();
        std::fs::create_dir_all(host.root.join("src/Workspace")).unwrap();
        let (mut host, mut guest) = join(host, Side::new("collab-beside-guest", 2));
        let script = "src/Workspace/Door.server.luau";
        for (file, travels) in [(script, true), (".env", false), ("own/notes.txt", false)] {
            let path = host.root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "print(1)\n").unwrap();
            host.mirror().flush_local(BTreeSet::from([path])).unwrap();
            assert_eq!(host.mirror().ledger.contains_key(file), travels, "{file}");
        }
        meet(&mut host, &mut guest);
        let there = std::fs::read_to_string(guest.root.join(script)).unwrap();
        assert_eq!(there, "print(1)\n");
        assert!(!guest.root.join(".env").exists() && !guest.root.join("own").exists());
    }

    #[test]
    fn of_two_values_for_one_property_the_room_has_one_and_says_so() {
        use crate::settings::bytecode::SettingsBytecode;
        use crate::tests::support::{settings_document, settings_instance};

        const STORE: &str = "instances/Workspace.renium";
        let host = Side::new("collab-store-host", 1);
        std::fs::write(host.root.join("renium.project.jsonc"), PROJECT).unwrap();
        std::fs::create_dir(host.root.join("instances")).unwrap();
        let mut document = settings_document(vec![
            settings_instance("ws", "Workspace", "Workspace", None),
            settings_instance("door", "Door", "Part", Some(0)),
        ]);
        document.write_file(&host.root.join(STORE)).unwrap();
        let (mut host, mut guest) = join(host, Side::new("collab-store-guest", 2));
        for (side, own, seen) in [
            (&mut host, "Anchored", 0.25),
            (&mut guest, "Massless", 0.75),
        ] {
            let door = &mut document.instances[1].properties;
            door.clear();
            door.insert("Transparency".into(), seen.into());
            door.insert(own.into(), true.into());
            let path = side.root.join(STORE);
            document.write_file(&path).unwrap();
            side.mirror().flush_local(BTreeSet::from([path])).unwrap();
        }
        meet(&mut host, &mut guest);
        let door = |side: &Side| {
            let document = SettingsBytecode::read_file(&side.root.join(STORE)).unwrap();
            document.instances[1].properties.clone()
        };
        let kept = door(&host);
        assert_eq!(kept, door(&guest));
        assert!(
            kept["Anchored"] == true && kept["Massless"] == true,
            "{kept:?}"
        );
        let told = [&mut host, &mut guest].map(|side| {
            let told = side.mirror().stats.overruled.lock_recover();
            told.iter().cloned().collect::<Vec<_>>()
        });
        let told = told.concat();
        assert!(
            !told.is_empty() && told.iter().all(|one| one.starts_with(STORE)),
            "{told:?}"
        );
        assert!(told[0].contains("Transparency"), "{told:?}");
    }

    #[test]
    fn work_from_before_a_restart_and_from_while_nothing_ran_meets_the_rooms() {
        let (mut host, mut guest) = joined_pair();
        guest.save("line 1\nline 2\nline 3 unsent\nline 4\nline 5\n");
        guest.flush_save();
        host.save("line 1 host\nline 2\nline 3\nline 4\nline 5\n");
        host.flush_save();
        guest.save("line 1\nline 2\nline 3 unsent\nline 4\nline 5 away\n");
        guest.restart(3, &host, "guest");
        let merged = "line 1 host\nline 2\nline 3 unsent\nline 4\nline 5 away\n";
        assert_eq!(guest.read(), merged);
        meet(&mut host, &mut guest);
        assert_eq!(host.read(), merged);
        // The room is made anew by a host that starts again.
        let mut room = Side::new("collab-room", 9);
        std::fs::remove_file(room.root.join(FILE)).unwrap();
        guest.save("line 1 host\nline 2 guest\nline 3 unsent\nline 4\nline 5 away\n");
        host.save("line 1 host\nline 2\nline 3 unsent\nline 4\nline 5 host\n");
        host.mirror = None;
        host.awareness = std::mem::replace(&mut room.awareness, host.awareness.clone());
        host.open("host").seed_from_disk("").unwrap();
        guest.restart(4, &host, "guest");
        meet(&mut host, &mut guest);
        let merged = "line 1 host\nline 2 guest\nline 3 unsent\nline 4\n<<<<<<< guest\nline 5 away\n=======\nline 5 host\n>>>>>>> room\n";
        // Both ends stand there: the host changed what the guest had written.
        assert!(!merged.is_empty());
        assert_eq!(host.read(), guest.read());
        assert!(host.read().contains("line 2 guest\n") && host.read().contains("line 5 host\n"));
    }

    /// Somebody's change can arrive between looking at a file and merging it.
    #[test]
    fn a_save_that_meets_a_change_at_that_moment_is_looked_at_again() {
        let (mut host, mut guest) = joined_pair();
        host.save("line 1 host\nline 2\nline 3\nline 4\nline 5\n");
        host.flush_save();
        guest.save("line 1\nline 2\nline 3\nline 4\nline 5 guest\n");
        send(&host, &guest);
        let saved = Some(Content::Text(guest.read()));
        let nobody = BTreeSet::new();
        let mirror = guest.mirror();
        let meets = |result: Result<bool>| result.is_err_and(|error| error.is::<SavedMeanwhile>());
        assert!(meets(mirror.take_local(
            FILE,
            saved,
            &Writers::Known(&nobody)
        )));
        assert!(meets(mirror.take_remote(FILE, &Writers::Known(&nobody))));
        guest.flush_save();
        let merged = "line 1 host\nline 2\nline 3\nline 4\nline 5 guest\n";
        assert_eq!(guest.read(), merged);
        let kept = |text: &str| {
            let guard = guest.awareness.lock_recover();
            let contents = document::contents_map(guard.doc());
            let txn = guard.doc().transact();
            let content = Content::Text(text.into());
            document::kept_content(&txn, &contents, FILE, hash_of(Some(&content))).is_some()
        };
        assert!(kept(FIVE), "the first change replaced it");
        {
            // What this one replaced stays known to those who never saw it.
            let guard = guest.awareness.lock_recover();
            let contents = document::contents_map(guard.doc());
            let txn = guard.doc().transact();
            let theirs = Content::Text(host.read());
            let hash = hash_of(Some(&theirs));
            assert_eq!(
                document::kept_content(&txn, &contents, FILE, hash),
                Some(theirs)
            );
        }
        meet(&mut host, &mut guest);
        assert_eq!([host.read(), guest.read()], [merged; 2]);

        // A file nobody edits here is not written over before that either.
        host.save("later\n");
        host.flush_save();
        send(&host, &guest);
        assert!(meets(
            guest.mirror().take_remote(FILE, &Writers::Known(&nobody))
        ));
        assert_eq!(guest.read(), merged);
        meet(&mut host, &mut guest);
        assert_eq!(guest.read(), "later\n");
    }

    #[test]
    fn an_edit_outlives_a_deletion_that_did_not_know_of_it() {
        for host_deletes in [true, false] {
            let (mut host, mut guest) = joined_pair();
            let (deletes, edits) = match host_deletes {
                true => (&mut host, &mut guest),
                false => (&mut guest, &mut host),
            };
            std::fs::remove_file(deletes.root.join(FILE)).unwrap();
            deletes.flush_save();
            edits.save("important\n");
            edits.flush_save();
            meet(&mut host, &mut guest);
            assert_eq!([host.read(), guest.read()], ["important\n"; 2]);
            std::fs::remove_file(host.root.join(FILE)).unwrap();
            host.flush_save();
            meet(&mut host, &mut guest);
            assert!(
                !guest.root.join(FILE).exists(),
                "one that knew of it stands"
            );
        }
    }

    #[test]
    fn two_new_files_of_one_name_keep_the_lines_of_both() {
        let (mut host, mut guest) = joined_pair();
        for (side, own) in [(&mut host, "host"), (&mut guest, "guest")] {
            let path = side.root.join("wally.toml");
            std::fs::write(&path, format!("[package]\nname = {own}\nend\n")).unwrap();
            side.mirror().flush_local(BTreeSet::from([path])).unwrap();
        }
        meet(&mut host, &mut guest);
        let text = |side: &Side| std::fs::read_to_string(side.root.join("wally.toml")).unwrap();
        let kept = text(&host);
        assert_eq!(kept, text(&guest));
        assert!(
            kept.contains("name = host\n") && kept.contains("name = guest\n"),
            "{kept}"
        );
        assert_eq!(kept.matches("[package]\n").count(), 1);
    }

    #[test]
    fn a_folder_that_is_removed_deletes_nothing_for_the_others() {
        let mut host = Side::new("collab-whole-host", 1);
        std::fs::write(host.root.join("renium.project.jsonc"), PROJECT).unwrap();
        let mut guest = Side::new("collab-whole-guest", 2);
        std::fs::remove_file(guest.root.join(FILE)).unwrap();
        host.open("host").seed_from_disk("").unwrap();
        send(&host, &guest);
        guest.open("guest");
        guest.take_room(false);
        let mut mirror = guest.mirror.take().unwrap();
        let stats = Arc::clone(&mirror.stats);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let task = std::thread::spawn(move || mirror.run(&stopped).unwrap());
        let wait_until = |is_so: &dyn Fn() -> bool| {
            let started = Instant::now();
            while !is_so() {
                assert!(started.elapsed() < Duration::from_secs(30));
                std::thread::sleep(POLL);
            }
        };
        // One file is deleted for everybody before the rest goes.
        std::fs::remove_file(guest.root.join(FILE)).unwrap();
        wait_until(&|| stats.local_changes.load(Ordering::Acquire) == 1);
        std::fs::remove_file(guest.root.join("renium.project.jsonc")).unwrap();
        wait_until(&|| stats.trouble().is_some_and(|error| error.contains("gone")));
        stop.store(true, Ordering::Release);
        task.join().unwrap();
        send(&guest, &host);
        host.mirror().flush_remote().unwrap();
        assert_eq!(host.read(), FIVE);
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn a_name_in_other_capital_letters_is_no_deletion() {
        let mut host = Side::new("collab-case-host", 1);
        std::fs::write(host.root.join("renium.project.jsonc"), PROJECT).unwrap();
        for file in ["src/door.luau", "src/kit/a.luau"] {
            let path = host.root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, format!("return '{file}'\n")).unwrap();
        }
        let mut guest = Side::new("collab-case-guest", 2);
        host.open("host").seed_from_disk("").unwrap();
        send(&host, &guest);
        guest.open("guest");
        guest.take_room(false);
        guest.mirror().refresh_inputs().unwrap();
        let src = host.root.join("src");
        // Wine does nothing where only the capital letters change.
        for (from, to) in [("door.luau", "Door.luau"), ("kit", "Kit")] {
            std::fs::rename(src.join(from), src.join("between")).unwrap();
            std::fs::rename(src.join("between"), src.join(to)).unwrap();
        }
        host.mirror().rescan().unwrap();
        for _ in 0..3 {
            exchange(&mut host, &mut guest);
            for side in [&mut host, &mut guest] {
                side.mirror().try_again = Instant::now();
                side.mirror().rescan().unwrap();
            }
        }
        for side in [&host, &guest] {
            let names = |folder: &str| {
                let entries = std::fs::read_dir(side.root.join(folder)).unwrap();
                let names = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
                names.collect::<BTreeSet<_>>()
            };
            assert_eq!(
                names("src"),
                BTreeSet::from(["Door.luau", "Kit"].map(String::from))
            );
            assert_eq!(names("src/Kit"), BTreeSet::from(["a.luau".to_string()]));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_merge_that_cannot_be_written_waits_and_loses_no_save() {
        use std::os::unix::fs::PermissionsExt;

        let (mut host, mut guest) = joined_pair();
        host.save("line 1 host\nline 2\nline 3\nline 4\nline 5\n");
        host.flush_save();
        guest.save("line 1\nline 2\nline 3\nline 4\nline 5 guest\n");
        send(&host, &guest);
        let root = guest.root.clone();
        let allow = |mode| {
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        allow(0o555);
        // Root writes there all the same.
        let is_held = std::fs::write(root.join("probe"), "").is_err();
        guest.mirror().flush_remote().unwrap();
        assert_eq!(guest.mirror().stats.trouble().is_some(), is_held);
        allow(0o755);
        guest.mirror().try_again = Instant::now();
        guest.mirror().flush_remote().unwrap();
        assert!(guest.mirror().stats.trouble().is_none());
        meet(&mut host, &mut guest);
        let merged = "line 1 host\nline 2\nline 3\nline 4\nline 5 guest\n";
        assert_eq!([host.read(), guest.read()], [merged; 2]);
    }

    #[test]
    fn whatever_the_order_nothing_is_lost_or_doubled() {
        let first = std::env::var("RENIUM_SIM_SEED")
            .ok()
            .and_then(|seed| seed.parse().ok());
        let count = std::env::var("RENIUM_SIM_SEEDS")
            .ok()
            .and_then(|count| count.parse().ok());
        let first = first.unwrap_or(1u64);
        let seeds = first..first + count.unwrap_or(6);
        let mut found = String::new();
        for (is_live, steps) in [(false, 60), (true, 60), (true, 400), (false, 400)] {
            let failed = (seeds.clone())
                .filter(|seed| simulate(*seed, steps, is_live).is_err())
                .collect::<Vec<_>>();
            if let Some(seed) = failed.first() {
                let shortest = (1..=steps).find_map(|steps| simulate(*seed, steps, is_live).err());
                let shortest = shortest.unwrap_or_default();
                found.push_str(&format!(
                    "live {is_live}, {steps} steps, seeds {failed:?}: {shortest}\n"
                ));
            }
        }
        assert!(found.is_empty(), "{found}");
    }

    /// Three people save, are cut off, start again and meet in any order. Each
    /// adds lines and changes only lines of their own. While they stay connected
    /// and each works in another part, no lines are marked either.
    fn simulate(seed: u64, steps: usize, is_live: bool) -> Result<(), String> {
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut roll = move |sides: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as usize % sides
        };
        let room = Side::new("collab-sim-room", 1000);
        let mut sides = (0..3)
            .map(|side| Side::new("collab-sim", side + 1))
            .collect::<Vec<_>>();
        let names = ["ann", "ben", "cy"];
        sides[0].open(names[0]).seed_from_disk("").unwrap();
        send(&sides[0], &room);
        for side in 1..3 {
            send(&room, &sides[side]);
            sides[side].open(names[side]);
            sides[side].take_room(false);
        }
        let mut last = BTreeMap::<(usize, usize), usize>::new();
        let mut client = 10;
        let mut story = String::new();
        for step in 0..steps {
            let at = roll(3);
            let deed = roll(10);
            match deed {
                0..=3 => {
                    let text = sides[at].read();
                    let mut lines = text.lines().map(str::to_string).collect::<Vec<_>>();
                    let own = last.keys().filter(|(by, _)| *by == at).map(|(_, n)| *n);
                    let own = own.collect::<Vec<_>>();
                    let changes = !own.is_empty() && roll(2) == 0;
                    let number = if changes { own[roll(own.len())] } else { step };
                    let line = format!("{at}/{number} v{step}");
                    let start = format!("{at}/{number} ");
                    let there = lines.iter().position(|line| line.starts_with(&start));
                    match there {
                        Some(there) => lines[there] = line,
                        None if changes => continue,
                        None if is_live => {
                            let part = format!("line {}", at * 2 + 1);
                            let end = lines.iter().position(|line| *line == part);
                            lines.insert(end.unwrap_or(lines.len()), line);
                        }
                        None => lines.insert(roll(lines.len() + 1), line),
                    }
                    last.insert((at, number), step);
                    sides[at].has_read();
                    sides[at].save(&(lines.join("\n") + "\n"));
                    if roll(3) > 0 {
                        sides[at].flush_save();
                    }
                }
                4 | 5 => {
                    sides[at].flush_save();
                    send(&sides[at], &room);
                }
                6 => send(&room, &sides[at]),
                deed if deed < 9 || is_live => {
                    send(&room, &sides[at]);
                    sides[at].mirror().flush_remote().unwrap();
                }
                _ => {
                    client += 1;
                    sides[at].restart(client, &room, names[at]);
                }
            }
            let now = sides[at].read().replace('\n', " | ");
            story.push_str(&format!("{step}. {} {deed}: {now}\n", names[at]));
        }
        for _ in 0..6 {
            for (side, name) in sides.iter_mut().zip(names) {
                side.flush_save();
                send(side, &room);
                send(&room, side);
                side.mirror().flush_remote().unwrap();
                send(side, &room);
                let now = side.read().replace('\n', " | ");
                story.push_str(&format!("end. {name}: {now}\n"));
            }
        }
        let texts = sides.iter().map(Side::read).collect::<Vec<_>>();
        let text = &texts[0];
        let fail = |what: String| {
            Err(format!(
                "seed {seed}, {steps} steps: {what} in\n{text}\n{story}"
            ))
        };
        if texts.iter().any(|other| other != text) {
            return fail(format!("{texts:#?}"));
        }
        let has_marks = text.contains("<<<<<<< ");
        if has_marks && is_live {
            return fail("a mark stands".to_string());
        }
        for ((by, number), step) in &last {
            let line = format!("{by}/{number} v{step}");
            let times = text.lines().filter(|other| **other == line).count();
            if times == 0 || times > 1 && !has_marks {
                return fail(format!("{line} stands {times} times"));
            }
            let start = format!("{by}/{number} ");
            let versions = text.lines().filter(|other| other.starts_with(&start));
            if versions.count() != times && !has_marks {
                return fail(format!("an old {start} stands"));
            }
        }
        Ok(())
    }

    #[test]
    fn a_folder_that_is_new_to_a_room_gets_its_files_over_the_own_ones() {
        let mut host = Side::new("collab-over-host", 1);
        host.open("host").seed_from_disk("").unwrap();
        let mut guest = Side::new("collab-over-guest", 2);
        guest.save("what stood here before\n");
        send(&host, &guest);
        guest.open("guest");
        guest.take_room(false);
        assert_eq!(guest.read(), FIVE);
        for side in [&mut host, &mut guest] {
            assert_eq!(side.mirror().stats.trouble(), None);
            assert_eq!(side.mirror().stats.files.load(Ordering::Acquire), 1);
        }
        meet(&mut host, &mut guest);
        assert_eq!(host.read(), FIVE);
        host.save("a later edit\n");
        host.flush_save();
        send(&host, &guest);
        guest.mirror().flush_remote().unwrap();
        let brought = &guest.mirror().stats.remote_changes;
        assert_eq!(brought.load(Ordering::Acquire), 1);
    }

    #[test]
    fn a_room_of_a_project_without_files_is_no_empty_room() {
        let mut host = Side::new("collab-bare-host", 1);
        std::fs::remove_file(host.root.join(FILE)).unwrap();
        host.open("host").seed_from_disk("").unwrap();
        assert!(!super::super::room::document_is_empty(&host.awareness));
        let guard = host.awareness.lock_recover();
        let meta = document::meta_map(guard.doc());
        let version = document::meta_value(&guard.doc().transact(), &meta, "version");
        assert_eq!(version.as_deref(), Some("1"));
    }

    #[test]
    fn a_new_file_goes_to_the_others_only_from_a_folder_the_project_shares() {
        let mut host = Side::new("collab-input-host", 1);
        std::fs::write(host.root.join("renium.project.jsonc"), PROJECT).unwrap();
        let source = host.root.join("src/ReplicatedStorage");
        std::fs::create_dir_all(&source).unwrap();
        host.open("host").seed_from_disk("").unwrap();
        let mut guest = Side::new("collab-input-guest", 2);
        send(&host, &guest);
        guest.open("guest");
        guest.take_room(false);
        let [shared, own] = [source.join("New.luau"), host.root.join("notes.txt")];
        for path in [&shared, &own] {
            std::fs::write(path, "return 1\n").unwrap();
        }
        let paths = BTreeSet::from([shared, own]);
        assert!(host.mirror().flush_local(paths).unwrap());
        exchange(&mut host, &mut guest);
        let new = guest.root.join("src/ReplicatedStorage/New.luau");
        assert_eq!(std::fs::read_to_string(new).unwrap(), "return 1\n");
        assert!(!guest.root.join("notes.txt").exists());
    }

    #[test]
    fn a_project_file_that_cannot_be_read_is_named_until_it_can() {
        let mut host = Side::new("collab-broken-host", 1);
        let project = host.root.join("renium.project.jsonc");
        std::fs::write(&project, PROJECT).unwrap();
        host.open("host").seed_from_disk("").unwrap();
        for (text, is_named) in [("<<<<<<< host\n", true), (PROJECT, false)] {
            std::fs::write(&project, text).unwrap();
            host.mirror().follow_inputs();
            let trouble = host.mirror().stats.trouble();
            let names = |trouble: &String| trouble.starts_with("renium.project.jsonc: ");
            assert_eq!(trouble.as_ref().is_some_and(names), is_named, "{trouble:?}");
        }
    }

    #[test]
    fn a_folder_has_its_room_for_good_once_the_disk_has_the_files() {
        let (_host, mut guest) = joined_pair();
        let mut mirror = guest.mirror.take().unwrap();
        assert!(mirror.versions.shared().arriving.is_some());
        let stats = Arc::clone(&mirror.stats);
        stats.set_error(Some("not looked at yet".into()));
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let task = std::thread::spawn(move || {
            mirror.run(&worker_stop).unwrap();
            mirror
        });
        let started = Instant::now();
        while stats.trouble().is_some() && started.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(POLL);
        }
        stop.store(true, Ordering::Release);
        let mirror = guest.mirror.insert(task.join().unwrap());
        assert!(mirror.versions.shared().arriving.is_none());
    }
}
