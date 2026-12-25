//! A place file holds what its Studio saved last, and a Studio that opens it
//! starts from that, whatever an earlier one had taken since. Each place file
//! a project syncs with has what its last save held beside the last sync, so
//! that work lost with a crash or an unsaved close is known to be missing.

use super::*;
use crate::project::storage;
use crate::snapshot::export::is_store_path;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct OpenStudio {
    pub(super) runtime_id: String,
    pub(super) pid: u32,
    pub(super) started: u64,
}

impl OpenStudio {
    fn of(
        context: &BoundContext,
        bridge: &BridgeServer,
        known: Option<&OpenStudio>,
    ) -> Option<Self> {
        let runtime_id = context.runtime_id.as_deref()?;
        if let Some(known) = known.filter(|studio| studio.runtime_id == runtime_id) {
            return Some(known.clone());
        }
        let pid = (bridge.studio_pid_for_runtime(BridgeTarget::Edit, runtime_id)).ok()?;
        Some(Self {
            runtime_id: runtime_id.to_string(),
            pid,
            started: crate::studio::diagnosis::studio_process_started_unix(pid)?,
        })
    }

    fn same_process(&self, other: &Self) -> bool {
        self.pid == other.pid && self.started.abs_diff(other.started) <= CLOCK_SLACK
    }

    fn opened(&self, file: &SavedFile) -> bool {
        self.started + CLOCK_SLACK >= file.stamp.modified_seconds
    }
}

/// How far a process's start time and a file's time may be apart in whole
/// seconds for the same moment.
const CLOCK_SLACK: u64 = 2;

/// A place file as it was saved. One that a Git command took away and brought
/// back has another time and the same bytes.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
struct SavedFile {
    stamp: LocalFileStamp,
    digest: u64,
}

impl SavedFile {
    /// None while the file is gone or cannot be read.
    fn of(place: &str, known: Option<&Self>) -> Result<Option<Self>> {
        let Some(stamp) = local_file_stamp(Some(place))? else {
            return Ok(None);
        };
        if let Some(known) = known.filter(|known| known.stamp == stamp) {
            return Ok(Some(known.clone()));
        }
        Ok(fs::read(place).ok().map(|bytes| Self {
            stamp,
            digest: ahash::RandomState::with_seeds(0, 0, 0, 0).hash_one(bytes),
        }))
    }
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
struct OpenPlace {
    file: SavedFile,
    studio: Option<OpenStudio>,
    /// The paths the file was built from or imported into: what `held` does
    /// not have of them the file has not either.
    scopes: BTreeSet<PathBuf>,
    /// What a Studio opened without, of the files synced before, each with
    /// its digest at that sync; none for one that was deleted.
    lost: BTreeMap<PathBuf, Option<String>>,
    /// The digest of the file as Renium made it.
    #[serde(default)]
    made: Option<u64>,
    /// What `held` has of these is Studio's side of their first sync, which
    /// may have been ahead of the file.
    #[serde(default)]
    assumed: BTreeSet<PathBuf>,
}

/// A place file and its state on disk: `held` is what its last save held.
struct PlaceState {
    place: PathBuf,
    held: PathBuf,
    known: Option<OpenPlace>,
    file: SavedFile,
}

impl PlaceState {
    fn of(root: &Path, place: Option<&str>) -> Result<Option<Self>> {
        let Some(place) = place.filter(|place| Path::new(place).exists()) else {
            return Ok(None);
        };
        let held = place_state_path(root, Path::new(place))?;
        let known = unless_gone(fs::read(Self::known_path(&held)))?
            .and_then(|bytes| rmp_serde::from_slice::<OpenPlace>(&bytes).ok());
        let file = SavedFile::of(place, known.as_ref().map(|open| &open.file))?;
        Ok(file.map(|file| Self {
            place: place.into(),
            held,
            known,
            file,
        }))
    }

    fn known_path(held: &Path) -> PathBuf {
        held.with_extension("").with_extension("open")
    }

    fn write(&self, open: &OpenPlace) -> Result<()> {
        atomic_write_note(&Self::known_path(&self.held), &rmp_serde::to_vec(open)?)
    }

    fn held(&self) -> Result<SyncedFiles> {
        Ok(
            SyncedFiles::read(self.held.clone())?.unwrap_or(SyncedFiles {
                path: self.held.clone(),
                ..Default::default()
            }),
        )
    }

    /// The file was saved with what the last sync left.
    fn saved(&self, open: &mut OpenPlace, last: Option<&SyncedFiles>) -> Result<()> {
        open.file = self.file.clone();
        if let Some(last) = last {
            last.copy_to(&self.held)?;
            open.assumed.clear();
        }
        Ok(())
    }

    /// What the last save held, read out of the place file where that was only
    /// assumed. Of a file saved again since, that stays unknown.
    fn settled(&self, context: &BoundContext, open: &mut OpenPlace) -> Result<SyncedFiles> {
        let mut held = self.held()?;
        let assumed = std::mem::take(&mut open.assumed);
        if assumed.is_empty() {
            return Ok(held);
        }
        let mut place = ProjectSnapshot::default();
        if open.file.digest == self.file.digest {
            let services = services_for_snapshot_paths(context, &assumed.iter().cloned().collect());
            place = crate::snapshot::place_import::place_files(
                (
                    Path::new(&context.root),
                    &bound_context::source_dir(context)?,
                ),
                &self.place,
                &services,
            )?;
        }
        let mut hashes = Arc::unwrap_or_clone(std::mem::take(&mut held.hashes));
        for path in assumed {
            let digest = match (hashes.remove(&path), place.entries.remove(&path)) {
                (Some(digest), Some(SnapshotEntry::File(bytes))) if is_store_path(&path) => {
                    let synced = SyncedFiles {
                        path: held.path.clone(),
                        hashes: Arc::new([(path.clone(), digest)].into()),
                    };
                    let files = synced.kept(&path).map(SnapshotEntry::File);
                    let store = files.map(|files| instances_of_both(&files, &bytes));
                    let store = store.transpose()?.flatten();
                    store
                        .map(|store| held.keep(&path, &store, None))
                        .transpose()?
                }
                (Some(_), Some(SnapshotEntry::File(bytes))) => {
                    Some(crate::system::files::sha256_hex(&bytes))
                }
                _ => None,
            };
            hashes.extend(digest.map(|digest| (path, digest)));
        }
        held.hashes = Arc::new(hashes);
        held.copy_to(&self.held)
    }

    /// Those of `paths` at which Studio still holds what the place file does:
    /// neither a save nor a sync says anything of them yet. A script of a
    /// service whose store was synced came after that.
    fn unknown<'a>(
        &self,
        context: &BoundContext,
        last: &SyncedFiles,
        paths: impl Iterator<Item = &'a PathBuf>,
    ) -> Result<Vec<&'a PathBuf>> {
        let mut unknown = paths
            .filter(|path| !last.hashes.contains_key(*path))
            .collect::<Vec<_>>();
        if unknown.is_empty() {
            return Ok(unknown);
        }
        let held = self.held()?.hashes;
        let service = |path: &Path| {
            crate::editor::paths::service_from_changed_path(
                Path::new(&context.source),
                &Path::new(&context.root).join(path),
            )
        };
        let sent = (last.hashes.keys())
            .filter(|path| !held.contains_key(*path))
            .filter_map(|path| service(path))
            .collect::<HashSet<_>>();
        let stored = (last.hashes.keys().filter(|path| is_store_path(path)))
            .filter_map(|path| service(path))
            .collect::<HashSet<_>>();
        let built = self.known.iter().flat_map(|open| &open.scopes);
        let built = ScopeSet::new(&built.cloned().collect::<Vec<_>>());
        unknown.retain(|path| {
            !held.contains_key(*path)
                && match is_store_path(path) {
                    true => service(path).is_none_or(|service| !sent.contains(&service)),
                    false => {
                        !built.contains(path)
                            && service(path).is_none_or(|service| !stored.contains(&service))
                    }
                }
        });
        Ok(unknown)
    }

    /// Assumes `files` for what the place file holds there.
    fn learn(&self, files: SyncedFiles) -> Result<()> {
        let mut open = self.known.clone().unwrap_or_default();
        open.assumed.extend(files.hashes.keys().cloned());
        self.write(&open)?;
        let mut hashes = Arc::unwrap_or_clone(self.held()?.hashes);
        hashes.extend(Arc::unwrap_or_clone(files.hashes));
        SyncedFiles {
            path: files.path,
            hashes: Arc::new(hashes),
        }
        .copy_to(&self.held)?;
        Ok(())
    }
}

/// Studio's store with the instances alone that the files' one has too, and
/// each value that means the same as the files write it: the others are
/// Studio's own, and the files never deleted them.
fn instances_of_both(files: &SnapshotEntry, studio: &[u8]) -> Result<Option<Vec<u8>>> {
    if matches!(files, SnapshotEntry::File(bytes) if bytes == studio) {
        return Ok(Some(studio.to_vec()));
    }
    let files = settings_document(Some(files))?;
    let mut held = settings_document(Some(&SnapshotEntry::File(studio.to_vec())))?;
    if !align_settings_ids_to_reference(&files, &mut held) {
        return Ok(None);
    }
    let ids = (files.instances.iter())
        .map(|instance| instance.settings_id.as_str())
        .collect::<HashSet<_>>();
    let own = (held.instances.iter().enumerate())
        .filter(|(_, instance)| instance.parent_index.is_some())
        .filter(|(_, instance)| !ids.contains(instance.settings_id.as_str()))
        .map(|(row, _)| row)
        .collect::<Vec<_>>();
    if !own.is_empty() {
        crate::settings::instance::remove_instances_at_indices(&mut held, &own, true)?;
    }
    align_equivalent_values(&files, &mut held);
    Ok(Some(encode_settings_bytecode(&held)?))
}

fn state_of(context: &BoundContext, identity: &PairIdentity) -> Result<Option<PlaceState>> {
    PlaceState::of(Path::new(&context.root), identity.local_file.as_deref())
}

fn last_synced(context: &BoundContext, key: &str) -> Result<Option<SyncedFiles>> {
    let root = Path::new(&context.root);
    if let Some(files) = saved_synced_files(root, key)? {
        return Ok(Some(files));
    }
    Ok(read_record(context, key)?.and_then(|record| recorded_sync(root, key, &record)))
}

pub(super) fn recorded_sync(root: &Path, key: &str, record: &PairRecord) -> Option<SyncedFiles> {
    let baseline = record.baseline.as_ref()?;
    Some(SyncedFiles {
        path: pull_state_path(root, key),
        hashes: Arc::new(baseline.file_digests(|_| true).collect()),
    })
}

/// The last sync with the place `identity` names. A Studio that opened the
/// place file since starts from what the file held then.
pub(super) fn follow_place(
    context: &BoundContext,
    bridge: &BridgeServer,
    identity: &PairIdentity,
) -> Result<Option<SyncedFiles>> {
    let known = state_of(context, identity)?.and_then(|state| state.known);
    let studio = OpenStudio::of(context, bridge, known.and_then(|open| open.studio).as_ref());
    follow_studio(context, identity, studio)
}

pub(super) fn follow_studio(
    context: &BoundContext,
    identity: &PairIdentity,
    studio: Option<OpenStudio>,
) -> Result<Option<SyncedFiles>> {
    let key = identity.pair_key();
    let mut last = last_synced(context, &key)?;
    let Some(state) = state_of(context, identity)? else {
        return Ok(last);
    };
    let known = state.known.as_ref();
    let mut open = known.cloned().unwrap_or(OpenPlace {
        file: state.file.clone(),
        ..Default::default()
    });
    let replaced = !(open.studio.as_ref())
        .zip(studio.as_ref())
        .is_some_and(|(known, now)| known.same_process(now));
    let opened = studio.as_ref().filter(|_| replaced);
    let saved = open.file.digest != state.file.digest;
    let saved_before = opened.is_none_or(|studio| studio.opened(&state.file));
    if saved && saved_before {
        state.saved(&mut open, last.as_ref())?;
    }
    if known.is_some() && opened.is_some_and(|studio| studio.opened(&open.file)) {
        let held = state.settled(context, &mut open)?;
        if last.as_ref().is_none_or(|last| last.hashes != held.hashes) {
            if let Some(last) = &last {
                open.lost.extend(missing(context, last, &held)?);
            }
            last = Some(held.copy_to(&pull_state_path(Path::new(&context.root), &key))?);
        }
    }
    if saved && !saved_before || known.is_none() {
        state.saved(&mut open, last.as_ref())?;
    }
    if known.is_none() {
        open.assumed = (last.iter())
            .flat_map(|last| last.hashes.keys().cloned())
            .collect();
    }
    open.file = state.file.clone();
    open.studio = studio.or(open.studio);
    if known != Some(&open) {
        state.write(&open)?;
    }
    Ok(last)
}

/// What `held` has otherwise than the last sync, where the files still do. A
/// file that the last sync had not was never sent.
fn missing(
    context: &BoundContext,
    last: &SyncedFiles,
    held: &SyncedFiles,
) -> Result<BTreeMap<PathBuf, Option<String>>> {
    let differing = (last.hashes.keys().chain(held.hashes.keys()))
        .filter(|path| last.hashes.get(*path) != held.hashes.get(*path))
        .filter(|path| {
            let file = file_digest(context, path);
            file.as_ref() != held.hashes.get(*path)
                && (file.is_none() || last.hashes.contains_key(*path))
        })
        .cloned();
    let (stores, mut missing) =
        differing.partition::<HashSet<_>, _>(|path: &PathBuf| is_store_path(path));
    let copies = |files: &SyncedFiles| ProjectSnapshot {
        entries: (stores.iter())
            .filter_map(|path| Some((path.clone(), SnapshotEntry::File(files.kept(path)?))))
            .collect(),
    };
    missing.extend(snapshot_path_differences(
        &copies(last),
        &copies(held),
        &stores,
    )?);
    let synced = |path: PathBuf| {
        let digest = last.hashes.get(&path).cloned();
        (path, digest)
    };
    Ok(missing.into_iter().map(synced).collect())
}

fn file_digest(context: &BoundContext, path: &Path) -> Option<String> {
    let bytes = fs::read(Path::new(&context.root).join(path)).ok()?;
    Some(crate::system::files::sha256_hex(&bytes))
}

/// Notes a save of the place file since the last look, before what `record`
/// synced last moves on.
pub(super) fn follow_save(context: &BoundContext, key: &str, record: &PairRecord) -> Result<()> {
    let Some(state) = state_of(context, &record.identity)? else {
        return Ok(());
    };
    let known = state.known.as_ref();
    let Some(mut open) = known.filter(|open| open.file != state.file).cloned() else {
        return Ok(());
    };
    if open.file.digest != state.file.digest {
        let root = Path::new(&context.root);
        let last = saved_synced_files(root, key)?.or_else(|| recorded_sync(root, key, record));
        state.saved(&mut open, last.as_ref())?;
    }
    open.file = state.file.clone();
    state.write(&open)
}

/// Takes what Studio holds before a sync that leaves `files` in the project
/// for what its place file holds, where they were not synced yet.
pub(super) fn learn_studio(
    context: &BoundContext,
    bridge: &BridgeServer,
    studio: &ProjectSnapshot,
    files: &ProjectSnapshot,
) -> Result<()> {
    let identity = PairIdentity::from_context(context, bridge)?;
    let mut state = state_of(context, &identity)?;
    if state.as_ref().is_some_and(|state| state.known.is_none()) {
        follow_place(context, bridge, &identity)?;
        state = state_of(context, &identity)?;
    }
    let Some(state) = state else {
        return Ok(());
    };
    let last = last_synced(context, &identity.pair_key())?.unwrap_or_default();
    let both = (studio.entries.iter())
        .filter(|(path, entry)| {
            matches!(entry, SnapshotEntry::File(_)) && files.entries.contains_key(*path)
        })
        .map(|(path, _)| path);
    let unknown = state.unknown(context, &last, both)?;
    if unknown.is_empty() {
        return Ok(());
    }
    let mut learned = SyncedFiles {
        path: state.held.clone(),
        ..Default::default()
    };
    let digests = (unknown.par_iter())
        .filter_map(|path| match &studio.entries[*path] {
            SnapshotEntry::File(bytes) if is_store_path(path) => {
                let store = instances_of_both(&files.entries[*path], bytes).transpose()?;
                let kept = store.and_then(|store| learned.keep(path, &store, None));
                Some(kept.map(|digest| ((*path).clone(), digest)))
            }
            SnapshotEntry::File(bytes) => {
                let digest = crate::system::files::sha256_hex(bytes);
                Some(Ok(((*path).clone(), digest)))
            }
            _ => None,
        })
        .collect::<Result<_>>()?;
    learned.hashes = Arc::new(digests);
    state.learn(learned)
}

/// Takes what a pull of `paths` synced where nothing was synced since `last`
/// for what the place file holds.
pub(crate) fn learn_pulled(
    context: &BoundContext,
    bridge: &BridgeServer,
    last: &SyncedFiles,
    paths: &[PathBuf],
) -> Result<()> {
    let identity = PairIdentity::from_context(context, bridge)?;
    let Some(state) = state_of(context, &identity)?.filter(|state| state.known.is_some()) else {
        return Ok(());
    };
    let files = saved_synced_files(Path::new(&context.root), &identity.pair_key())?;
    let files = files.unwrap_or_default();
    let paths = ScopeSet::new(paths);
    let pulled = files.hashes.keys().filter(|path| paths.contains(path));
    let digests = (state.unknown(context, last, pulled)?.into_iter())
        .map(|path| (path.clone(), files.hashes[path].clone()))
        .collect::<BTreeMap<_, _>>();
    if digests.is_empty() {
        return Ok(());
    }
    state.learn(SyncedFiles {
        path: files.path,
        hashes: Arc::new(digests),
    })
}

/// Remembers the files `place` was just built from or imported into.
pub(crate) fn remember_place(
    root: &Path,
    place: &Path,
    scopes: &[PathBuf],
    files: &BTreeMap<PathBuf, PublishEntryState>,
) -> Result<()> {
    let Some(state) = PlaceState::of(root, place.to_str())? else {
        return Ok(());
    };
    state
        .held()?
        .remember(scopes, &[], files, BTreeMap::new())?;
    let known = state.known.clone().unwrap_or_default();
    let (mut built, mut assumed) = (known.scopes, known.assumed);
    built.extend(scopes.iter().cloned());
    let within = ScopeSet::new(scopes);
    assumed.retain(|path| !within.contains(path));
    state.write(&OpenPlace {
        file: state.file.clone(),
        scopes: built,
        made: Some(state.file.digest),
        assumed,
        ..Default::default()
    })
}

/// The state of the open place where that is a file Renium made and nobody
/// saved since.
fn state_as_made(context: &BoundContext, bridge: &BridgeServer) -> Result<Option<PlaceState>> {
    let state = state_of(context, &PairIdentity::from_context(context, bridge)?)?;
    let made = |state: &PlaceState| state.known.as_ref().and_then(|open| open.made);
    Ok(state.filter(|state| made(state) == Some(state.file.digest)))
}

pub(super) fn is_as_made(context: &BoundContext, bridge: &BridgeServer) -> Result<bool> {
    Ok(state_as_made(context, bridge)?.is_some())
}

/// The stores such a place was built from, by service.
pub(crate) fn built_stores(
    context: &BoundContext,
    bridge: &BridgeServer,
) -> Result<Vec<(String, Vec<u8>)>> {
    let Some(state) = state_as_made(context, bridge)? else {
        return Ok(Vec::new());
    };
    let held = state.held()?;
    let stores = held.hashes.keys().filter(|path| is_store_path(path));
    let stores =
        stores.filter_map(|path| Some((storage::service_of_store(path)?, held.kept(path)?)));
    Ok(stores.collect())
}

/// After a push: names what it sent again because Studio had opened without
/// it, and what is still missing there. Notes the save of a push that Studio
/// took through its place file.
pub(crate) fn note_sent_again(
    context: &BoundContext,
    bridge: &BridgeServer,
    summary: &mut Map<String, Value>,
) -> Result<()> {
    let identity = PairIdentity::from_context(context, bridge)?;
    let through_the_file = summary.contains_key("protectedOfflineApply");
    let notes = after_push(context, &identity, through_the_file)?;
    if !notes.is_empty() {
        add_note(summary, notes.join(" "));
    }
    Ok(())
}

fn after_push(
    context: &BoundContext,
    identity: &PairIdentity,
    through_the_file: bool,
) -> Result<Vec<String>> {
    let mut notes = Vec::from_iter(sent_again(context, identity)?);
    let left = lost_files(context, identity)?;
    if !left.paths.is_empty() {
        notes.push(match notes.is_empty() {
            true => left.told(),
            false => left.missing(),
        });
    }
    if through_the_file
        && let Some(state) = state_of(context, identity)?
        && let Some(mut open) = state.known.clone()
    {
        let last = last_synced(context, &identity.pair_key())?;
        state.saved(&mut open, last.as_ref())?;
        state.write(&open)?;
    }
    Ok(notes)
}

const OPENED_WITHOUT: &str = "Studio opened this place without work it had taken before, because the place was not saved after it.";

/// What the open place still lacks of the files synced before it opened.
#[derive(Default)]
pub(crate) struct LostWork {
    pub(crate) paths: Vec<PathBuf>,
    /// The files are still as Studio had them.
    pub(crate) as_synced: bool,
}

impl LostWork {
    fn named(&self) -> String {
        super::conflict::named_paths(&self.paths)
    }

    fn missing(&self) -> String {
        format!("Missing there: {}. `rbx ps` sends it again.", self.named())
    }

    pub(crate) fn told(&self) -> String {
        format!("{OPENED_WITHOUT} {}", self.missing())
    }

    pub(crate) fn sent_again(&self) -> String {
        format!("{OPENED_WITHOUT} Sent again: {}.", self.named())
    }
}

pub(crate) fn lost_work(context: &BoundContext, bridge: &BridgeServer) -> Result<LostWork> {
    let identity = PairIdentity::from_context(context, bridge)?;
    follow_place(context, bridge, &identity)?;
    lost_files(context, &identity)
}

fn lost_files(context: &BoundContext, identity: &PairIdentity) -> Result<LostWork> {
    let Some(state) = state_of(context, identity)? else {
        return Ok(LostWork::default());
    };
    let Some(open) = state.known.as_ref().filter(|open| !open.lost.is_empty()) else {
        return Ok(LostWork::default());
    };
    let (held, last) = (
        state.held()?,
        last_synced(context, &identity.pair_key())?.unwrap_or_default(),
    );
    let mut lost = LostWork {
        as_synced: true,
        ..Default::default()
    };
    let paths = [&context.root, &context.source].map(Path::new);
    let had = |store: &Path| last.hashes.contains_key(store);
    for (path, synced) in &open.lost {
        let file = file_digest(context, path);
        let was = held.hashes.get(path);
        if last.hashes.get(path) == was
            && file.as_ref() != was
            && (file.is_some() || !lost_with_a_store(paths, path, had))
        {
            lost.paths.push(path.clone());
            lost.as_synced &= file == *synced;
        }
    }
    lost.paths.sort_by_key(|path| is_store_path(path));
    Ok(lost)
}

pub(crate) fn add_note(summary: &mut Map<String, Value>, note: String) {
    let note = match summary.get("note").and_then(Value::as_str) {
        Some(said) => format!("{note} {said}"),
        None => note,
    };
    summary.insert("note".into(), json!(note));
}

/// Names what was sent again since a Studio opened without it, once.
pub(crate) fn sent_again(
    context: &BoundContext,
    identity: &PairIdentity,
) -> Result<Option<String>> {
    let Some(state) = state_of(context, identity)? else {
        return Ok(None);
    };
    let known = state.known.as_ref();
    let Some(mut open) = known.filter(|open| !open.lost.is_empty()).cloned() else {
        return Ok(None);
    };
    let (held, last) = (
        state.held()?,
        last_synced(context, &identity.pair_key())?.unwrap_or_default(),
    );
    let lost = open.lost.len();
    let mut sent = LostWork {
        as_synced: true,
        ..Default::default()
    };
    open.lost.retain(|path, was| {
        let (synced, held) = (last.hashes.get(path), held.hashes.get(path));
        // A pull that kept a file took Studio's side of it for the last sync.
        if synced != held && synced == was.as_ref() {
            sent.paths.push(path.clone());
        }
        synced == held
    });
    if open.lost.len() < lost {
        state.write(&open)?;
    }
    sent.paths.sort_by_key(|path| is_store_path(path));
    Ok((!sent.paths.is_empty()).then(|| sent.sent_again()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILES: [&str; 2] = [
        "src/ReplicatedStorage/Config.luau",
        "instances/ReplicatedStorage.renium",
    ];

    fn context_at(root: &Path) -> BoundContext {
        BoundContext {
            id: 1,
            initialized: true,
            project: String::new(),
            root: root.to_string_lossy().into_owned(),
            experience: String::new(),
            source: root.join("src").to_string_lossy().into_owned(),
            resource_lease: None,
            place_id: None,
            game_id: None,
            selector: String::new(),
            runtime_id: None,
            plugin_build: None,
            fingerprint: String::new(),
        }
    }

    /// What a Studio is synced from, and what is then said to be sent again,
    /// after `syncs` of the texts named, saves (`*`) and Studios (their start).
    #[test]
    fn a_studio_starts_from_the_last_save_of_its_place_file() -> Result<()> {
        let root = crate::tests::support::project_dir("open-place");
        let _cleanup = OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        for file in FILES {
            fs::create_dir_all(root.join(file).parent().unwrap())?;
        }
        let place = root.join("place.rbxl");
        let touch = |saved: &[u8], seconds: u64| -> Result<()> {
            let mut file = (fs::OpenOptions::new().append(true).create(true)).open(&place)?;
            io::Write::write_all(&mut file, saved)?;
            file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds))?;
            Ok(())
        };
        let at = |seconds: u64| touch(b"saved", seconds);
        let context = context_at(&root);
        let identity = PairIdentity {
            experience: String::new(),
            project: context.root.clone(),
            fingerprint: String::new(),
            game_id: None,
            place_id: None,
            local_file: place.to_str().map(str::to_string),
        };
        let studio = |started: u64, plugin: &str| OpenStudio {
            runtime_id: format!("{started}{plugin}"),
            pid: 7,
            started,
        };
        let look = |studio: &OpenStudio| follow_studio(&context, &identity, Some(studio.clone()));
        let write = |text: &str| -> Result<()> {
            atomic_write_file(&root.join(FILES[0]), text.as_bytes())?;
            let service = "ReplicatedStorage".to_string();
            let mut instance =
                SettingsBytecodeInstance::new("id".into(), service.clone(), service, None);
            instance.attributes.insert("Text".into(), json!(text));
            SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances: vec![instance],
            }
            .write_file(&root.join(FILES[1]))
        };
        let sync = |studio: &OpenStudio| -> Result<()> {
            let last = look(studio)?.unwrap_or(SyncedFiles {
                path: pull_state_path(&root, &identity.pair_key()),
                ..Default::default()
            });
            let scopes = ["src", "instances"].map(PathBuf::from);
            let files = capture_snapshot(&root, &scopes)?;
            let digests = file_digests(&files).into_iter();
            last.advance(&scopes, &[], digests, BTreeMap::new())
                .map(drop)
        };
        let from = |studio: &OpenStudio| -> Result<Option<String>> {
            let last = look(studio)?.unwrap();
            let store = last.kept(Path::new(FILES[1])).map(SnapshotEntry::File);
            let document = settings_document(store.as_ref())?;
            let text = document.instances[0].attributes.get("Text");
            Ok(text.and_then(Value::as_str).map(str::to_string))
        };
        let again = || sent_again(&context, &identity);
        let lost = || lost_files(&context, &identity);

        at(1000)?;
        let first = studio(1010, "");
        for text in ["one", "two"] {
            write(text)?;
            sync(&first)?;
        }
        assert_eq!(from(&first)?.as_deref(), Some("two"));
        assert_eq!(from(&studio(1010, "reloaded"))?.as_deref(), Some("two"));
        at(1100)?;
        write("three")?;
        sync(&first)?;

        for start in [1200, 1300] {
            // A Git command takes the place file away and brings it back.
            let away = root.join("away.rbxl");
            fs::rename(&place, &away)?;
            assert_eq!(from(&first)?.as_deref(), Some("three"));
            fs::rename(&away, &place)?;
            touch(b"", start - 10)?;
            assert_eq!(from(&first)?.as_deref(), Some("three"));
            let opened = studio(start, "");
            assert_eq!(from(&opened)?.as_deref(), Some("two"));
            assert_eq!(again()?, None);
            let missing = lost()?;
            assert_eq!(missing.paths, FILES.map(PathBuf::from));
            assert!(missing.as_synced);
            let told = missing.told();
            assert!(
                told.ends_with("instances/ReplicatedStorage.renium. `rbx ps` sends it again."),
                "{told}"
            );
            write("edited since")?;
            assert!(!lost()?.as_synced);
            for left in [&FILES[..1], &[]] {
                fs::remove_file(root.join(FILES[left.len()]))?;
                let left = left.iter().map(PathBuf::from).collect::<Vec<_>>();
                assert_eq!(lost()?.paths, left);
            }
            write("two")?;
            assert!(lost()?.paths.is_empty());
            write("three")?;
            sync(&opened)?;
            assert!(lost()?.paths.is_empty());
            let said = [again()?.unwrap(), again()?.unwrap_or_default()];
            assert!(
                FILES.iter().all(|file| said[0].contains(file)) && said[1].is_empty(),
                "{said:?}"
            );
            assert_eq!(from(&opened)?.as_deref(), Some("three"));
        }

        touch(b"", 1340)?;
        write("Studio's side of a pull that keeps the files")?;
        sync(&studio(1350, ""))?;
        assert_eq!(again()?, None);

        let saved_at_once = studio(1400, "");
        at(1500)?;
        assert_eq!(from(&saved_at_once)?.as_deref(), Some("two"));
        write("four")?;
        sync(&saved_at_once)?;
        assert_eq!(from(&studio(1600, ""))?.as_deref(), Some("two"));

        at(1700)?;
        let states = crate::snapshot::export::collect_publish_hashes(
            &root,
            &["src", "instances"].map(PathBuf::from),
        )?;
        remember_place(
            &root,
            &place,
            &["src", "instances"].map(PathBuf::from),
            &states,
        )?;
        let started = [from(&studio(1600, ""))?, from(&studio(1800, ""))?];
        assert_eq!(started, ["two", "four"].map(|text| Some(text.to_string())));

        // A push through the place file ends with a Studio that opened it.
        write("five")?;
        sync(&studio(1800, ""))?;
        look(&studio(1900, ""))?;
        at(2000)?;
        sync(&studio(2001, ""))?;
        let said = after_push(&context, &identity, true)?.concat();
        write("six")?;
        assert_eq!(
            (
                said.contains(" Sent again: src/"),
                lost()?.paths.len(),
                from(&studio(2100, ""))?.as_deref()
            ),
            (true, 0, Some("five")),
            "{said}"
        );
        Ok(())
    }

    #[test]
    fn a_first_sync_tells_what_the_place_file_holds_of_the_files() -> Result<()> {
        let root = crate::tests::support::project_dir("first-sync");
        let _cleanup = OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        let place = root.join("place.rbxl");
        fs::write(&place, "saved")?;
        let built = ["src", "instances"].map(PathBuf::from);
        remember_place(&root, &place, &built, &BTreeMap::new())?;
        let state = PlaceState::of(&root, place.to_str())?.unwrap();
        let held = state.held()?;
        let mut last = SyncedFiles::default();
        Arc::make_mut(&mut last.hashes).insert("src/Teams/Sent.luau".into(), "sent".into());
        let found = [
            "instances/Lighting.renium",
            "instances/Teams.renium",
            "src/Lighting/Made.luau",
        ]
        .map(PathBuf::from);
        let unknown = |state: &PlaceState| -> Result<Vec<PathBuf>> {
            let unknown = state.unknown(&context_at(&root), &last, found.iter())?;
            Ok(unknown.into_iter().cloned().collect())
        };
        assert_eq!(unknown(&state)?, found[..1]);
        let anywhere = PlaceState {
            known: None,
            ..state
        };
        assert_eq!(
            unknown(&anywhere)?,
            [found[0].clone(), found[2].clone()],
            "a place Renium did not build"
        );
        anywhere.learn(SyncedFiles {
            path: held.path.clone(),
            hashes: Arc::new([(found[0].clone(), "new".into())].into()),
        })?;
        assert!(unknown(&anywhere)?.contains(&found[2]));
        assert!(!unknown(&anywhere)?.contains(&found[0]));

        // A file nothing was sent of is none that Studio opened without.
        let made = &found[2];
        anywhere.learn(SyncedFiles {
            path: held.path.clone(),
            hashes: Arc::new([(made.clone(), "new".into())].into()),
        })?;
        fs::create_dir_all(root.join(made).parent().unwrap())?;
        fs::write(root.join(made), "mine")?;
        let lost = || missing(&context_at(&root), &last, &anywhere.held()?);
        assert!(lost()?.is_empty());
        fs::remove_file(root.join(made))?;
        assert!(lost()?.keys().eq([made]));

        // Studio's own instances are none the files deleted.
        let store = |names: &[&str]| -> Result<Vec<u8>> {
            let instance = |name: &str, parent: Option<usize>| {
                let class = if parent.is_some() { "Folder" } else { "Teams" };
                SettingsBytecodeInstance::new(name.into(), name.into(), class.into(), parent)
            };
            let below = names.iter().map(|name| instance(name, Some(0)));
            encode_settings_bytecode(&SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances: std::iter::once(instance("Teams", None))
                    .chain(below)
                    .collect(),
            })
        };
        let files = SnapshotEntry::File(store(&["Both", "New"])?);
        let both = instances_of_both(&files, &store(&["Own", "Both"])?)?;
        assert_eq!(both, Some(store(&["Both"])?));
        Ok(())
    }
}
