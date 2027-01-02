//! A place file holds what its Studio saved last, and a Studio that opens it
//! starts from that, whatever an earlier one had taken since. Each place file
//! a project syncs with has what its last save held beside the last sync, so
//! that work lost with a crash or an unsaved close is known to be missing.

use std::borrow::Cow;
use std::thread::JoinHandle;

use super::common_state::with_ids_since;
use super::lost_stores::{folders_of, gone_with_stores};
use super::*;
use crate::bytecode::references::PlacedStores;
use crate::project::storage;
use crate::settings::bytecode::blocks::same_structure_frame;
use crate::settings::bytecode::{
    for_each_reference, for_each_reference_mut, strict_reference_path, visit_reference_objects_mut,
};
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
    /// The paths at which `held` is what the file holds, but for stores that
    /// it lacks: the file was built from them or imported into them, or a sync
    /// has compared both sides there since the last save.
    scopes: BTreeSet<PathBuf>,
    /// What a Studio opened without, of the files synced before, each with
    /// its digest at that sync; none for one that was deleted.
    lost: PathMap<Option<String>>,
    /// The digest of the file as Renium made it.
    #[serde(default)]
    made: Option<u64>,
    /// What `held` has of these is Studio's side of a sync, which may have been
    /// ahead of the file.
    #[serde(default)]
    assumed: BTreeMap<PathBuf, Assumed>,
    /// The instances that pulls of some services took out of the files since:
    /// Studio may have moved one to a service they did not read, where a sync
    /// of all has yet to find it.
    #[serde(default)]
    elsewhere: BTreeSet<String>,
    /// The instances of `assumed` stores that moved to others since the save:
    /// `held` has what the last sync before it had of them, and what the place
    /// file has otherwise is Studio's own.
    #[serde(default)]
    left: BTreeSet<String>,
    /// The digests of the stores that `held` had before they were `assumed`:
    /// what the place file has as these do is no change of Studio.
    #[serde(default)]
    saved: PathMap<String>,
    /// The digests that the last sync had of files that were gone from there
    /// when Studio opened without them.
    #[serde(default)]
    went: PathMap<String>,
}

/// What the files had of Studio after that sync.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
enum Assumed {
    /// All of it: what the place file has more was gone from Studio by then.
    All,
    /// Not all: the others are Studio's own.
    Some,
}

/// A place file and its state on disk: `held` is what its last save held.
struct PlaceState {
    root: PathBuf,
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
        let known = reach(Self::known_path(&held), |at| unless_gone(fs::read(at)))?
            .and_then(|bytes| rmp_serde::from_slice::<OpenPlace>(&bytes).ok());
        let file = SavedFile::of(place, known.as_ref().map(|open| &open.file))?;
        Ok(file.map(|file| Self {
            root: root.into(),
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
        open.scopes.clear();
        open.elsewhere.clear();
        open.left.clear();
        open.saved.clear();
        if let Some(last) = last {
            last.copy_to(&self.held)?;
            open.assumed.clear();
        }
        Ok(())
    }

    /// What the last save held, read out of the place file where that was only
    /// assumed. Of a file saved again since, that stays unknown.
    fn settled(
        &self,
        context: &BoundContext,
        open: &mut OpenPlace,
        last: Option<&SyncedFiles>,
    ) -> Result<SyncedFiles> {
        let mut held = self.held()?;
        let assumed = std::mem::take(&mut open.assumed);
        let left = std::mem::take(&mut open.left);
        let saved = std::mem::take(&mut open.saved);
        if assumed.is_empty() {
            return Ok(held);
        }
        open.scopes.clear();
        let started = Instant::now();
        let read = match open.file.digest == self.file.digest {
            true => self.read(context, (&held, last), (&assumed, &left, &saved)),
            false => Ok(Default::default()),
        };
        let (read, renamed) = read.unwrap_or_else(|error| {
            let place = self.place.display();
            log_global(2, format_args!("[renium] {place} was not read: {error:#}"));
            Default::default()
        });
        let mut hashes = Arc::unwrap_or_clone(std::mem::take(&mut held.hashes));
        hashes.retain(|path, _| !assumed.contains_key(path) && !renamed.contains(path));
        for (path, digest) in read {
            hashes.or_insert(path, digest);
        }
        held.hashes = Arc::new(hashes);
        log_reconcile_timing("place file read", started);
        held.copy_to(&self.held)
    }

    /// What the place file holds of what `held` was `assumed` to, and the files
    /// of the scripts of it that had another name there. The instances `left`
    /// keep the values of `held`, but for those that are as its store was
    /// `saved`.
    fn read(
        &self,
        context: &BoundContext,
        (held, last): (&SyncedFiles, Option<&SyncedFiles>),
        (assumed, left, saved): (
            &BTreeMap<PathBuf, Assumed>,
            &BTreeSet<String>,
            &PathMap<String>,
        ),
    ) -> Result<(PathMap<String>, HashSet<PathBuf>)> {
        let services = services_for_snapshot_paths(context, &assumed.keys().cloned().collect());
        // What the files cannot say of the place is of no sync.
        let as_held = SyncedFiles {
            path: self.held.with_file_name("place.pull.rmp"),
            hashes: Arc::clone(&held.hashes),
            ..Default::default()
        };
        let place = crate::snapshot::place_import::place_files(
            (
                Path::new(&context.root),
                &bound_context::source_dir(context)?,
            ),
            &self.place,
            &services,
            Some(as_held.clone()),
        );
        Aside::default().write(&as_held.path)?;
        let place = place?;
        // A script with children there alone has the other form of its file.
        let file = |path: &Path| {
            let entry =
                (place.entries.get(path)).or_else(|| place.entries.get(&other_file_form(path)?));
            match entry {
                Some(SnapshotEntry::File(bytes)) => Some(bytes),
                _ => None,
            }
        };
        // The files may have a script in the other form of its file since. It
        // goes by theirs, or they would seem to have another one.
        let is_file = |path: &Path| Path::new(&context.root).join(path).is_file();
        let as_filed = |script: &Path| {
            let other = other_file_form(script);
            let other = other.filter(|other| !is_file(script) && is_file(other));
            other.unwrap_or_else(|| script.to_path_buf())
        };
        let (mut read, mut renamed) = (PathMap::new(), HashSet::new());
        let (mut stores, mut named) = (PathMap::new(), HashSet::new());
        for (path, how) in assumed {
            let Some(bytes) = file(path) else {
                continue;
            };
            if !is_store_path(path) {
                if is_source_path(path) {
                    let script = as_filed(path);
                    if script != *path {
                        renamed.insert(path.clone());
                    }
                    read.insert(script, crate::system::files::sha256_hex(bytes));
                } else {
                    read.insert(path.clone(), held.keep(path, bytes.clone())?);
                }
                continue;
            }
            let Some(known) = held.kept(path).map(SnapshotEntry::file) else {
                continue;
            };
            let known = settings_document(Some(&known))?;
            let now = Path::new(&context.root).join(path);
            let now = match now.is_file() {
                true => SettingsBytecode::read_structure_file(&now)?.instances,
                false => Vec::new(),
            };
            let now = now.into_iter().map(|row| row.settings_id).collect();
            let Some(opened) = as_opened(&known, (bytes, &now), *how)? else {
                continue;
            };
            let scripts = source_paths_by_settings_index(&known, path)?;
            let scripts = known.instances.iter().zip(scripts);
            let scripts = scripts.filter(|(_, script)| {
                script
                    .as_ref()
                    .is_some_and(|script| assumed.contains_key(script))
            });
            named.extend(scripts.map(|(row, _)| row.settings_id.clone()));
            stores.insert(path.clone(), (known, opened));
        }
        let others = changed_since(&stores, (held, last))?;
        name_moved(&mut stores, &others);
        let synced = |script: &Path| {
            let had = |file: &Path| assumed.contains_key(file) || held.hashes.contains_key(file);
            had(script) || other_file_form(script).is_some_and(|other| had(&other))
        };
        for (path, (known, opened)) in &mut stores {
            leave_own((known, opened), (path, assumed[path], left), &synced)?;
        }
        name_targets(Path::new(&context.root), &mut stores, held)?;
        for (path, (known, mut opened)) in stores {
            align_equivalent_values(&known, &mut opened);
            let scripts = source_paths_by_settings_index(&opened, &path)?;
            let there = opened.instances.iter().zip(&scripts);
            let there = there.filter(|(row, _)| named.contains(&row.settings_id));
            renamed.extend(there.filter_map(|(_, script)| script.clone()));
            for script in scripts.into_iter().flatten() {
                let Some(text) = file(&script) else {
                    continue;
                };
                let filed = as_filed(&script);
                if filed != script {
                    renamed.insert(script);
                }
                read.insert(filed, crate::system::files::sha256_hex(text));
            }
            let there = opened.instances.iter().map(|row| &row.settings_id);
            let left = there.filter(|id| left.contains(*id)).cloned().collect();
            let saved = saved.get(&path).filter(|_| !HashSet::is_empty(&left));
            let saved = saved.and_then(|digest| held.kept_as(&path, digest));
            let saved = saved.map(|store| settings_document(Some(&SnapshotEntry::File(store))));
            let as_saved = match saved.transpose()? {
                Some(saved) => values_as_saved([&saved, &known, &opened], &left),
                None => Vec::new(),
            };
            put_back(&known, &mut opened, &left);
            for (row, values) in as_saved {
                let row = &mut opened.instances[row];
                for (of, values) in [&mut row.properties, &mut row.attributes]
                    .into_iter()
                    .zip(values)
                {
                    for (name, value) in values {
                        match value {
                            Some(value) => of.insert(name, value),
                            None => of.remove(&name),
                        };
                    }
                }
            }
            let digest = held.keep(&path, &encode_settings_bytecode(&opened)?)?;
            read.insert(path, digest);
        }
        Ok((read, renamed))
    }

    /// Gives what `held` had to name itself the ids it has since the `last` sync.
    fn name_as(&self, held: &mut SyncedFiles, last: &SyncedFiles) -> Result<()> {
        let mut named = Vec::new();
        for (path, digest) in held.hashes.iter().filter(|(path, _)| is_store_path(path)) {
            if last.hashes.get(path) != Some(digest)
                && let (Some(store), Some(now)) = (held.kept(path), last.kept(path))
                && let Some(store) = with_ids_since(&store, &now)?
            {
                named.push((path.clone(), held.keep(path, &store)?));
            }
        }
        if !named.is_empty() {
            Arc::make_mut(&mut held.hashes).extend(named);
            held.copy_to(&self.held)?;
        }
        Ok(())
    }

    /// Forgets as missing what a sync found in Studio as the files have it:
    /// Studio makes some of it itself where it opens a place.
    fn leave_found(&mut self, studio: &ProjectSnapshot, files: &ProjectSnapshot) -> Result<()> {
        let Some(open) = &mut self.known else {
            return Ok(());
        };
        let lost = open.lost.len();
        open.lost.retain(|path, _| {
            let sides = [studio, files].map(|side| side.entries.get(path));
            sides == [None; 2]
                || !snapshot_entry_equivalent(path, sides[0], sides[1], None).unwrap_or(false)
        });
        if open.lost.len() == lost {
            return Ok(());
        }
        let open = open.clone();
        self.write(&open)
    }

    /// The instances that `held` had in its store at `path` where one of them
    /// moved since the save, in the files to another store or in Studio
    /// `elsewhere`, and that store beside the one of `digest` that `files`
    /// synced since. This lacks them, but the place file has them there still,
    /// with what Studio had done to them by then.
    fn moved(
        &self,
        held: &SyncedFiles,
        (files, path, digest): (&SyncedFiles, &Path, &str),
        elsewhere: &BTreeSet<String>,
    ) -> Result<Option<(HashSet<String>, [FileBytes; 2])>> {
        let Some((was, now)) = held.kept(path).zip(files.kept_as(path, digest)) else {
            return Ok(None);
        };
        let gone = gone_between([was.clone(), now.clone()])?;
        // A push that left the store alone tells the last sync nothing of it.
        let moved = !gone.is_empty()
            && (gone.iter().any(|id| elsewhere.contains(id)) || self.others_have(path, &gone)?);
        Ok(moved.then_some((gone, [was, now])))
    }

    /// Whether the files have one of `ids` in another store than that at `path`.
    fn others_have(&self, path: &Path, ids: &HashSet<String>) -> Result<bool> {
        let own = self.root.join(path);
        let others = storage::store_files(&self.root)?.into_iter();
        for store in others.filter(|store| *store != own) {
            if !ids.is_disjoint(&ids_in(SettingsBytecode::read_structure_file(&store)?)) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Takes what went `elsewhere` out of `held` where no file has it since: it
    /// is in the place file as before, and nobody removed it. Of one that holds
    /// something the files have at another place, only that it stood there stays.
    fn leave_elsewhere(&self, held: &mut SyncedFiles, elsewhere: &BTreeSet<String>) -> Result<()> {
        let mut left = elsewhere.iter().cloned().collect::<HashSet<_>>();
        let mut there = HashSet::new();
        for store in storage::store_files(&self.root)? {
            there.extend(ids_in(SettingsBytecode::read_structure_file(&store)?));
        }
        left.retain(|id| !there.contains(id));
        let mut changed = Digests::new();
        let stores = held.hashes.keys().filter(|path| is_store_path(path));
        for path in stores.filter(|_| !left.is_empty()) {
            let Some(store) = held.kept(path) else {
                continue;
            };
            if ids_in(SettingsBytecode::decode_structure(&store)?).is_disjoint(&left) {
                continue;
            }
            let mut store = settings_document(Some(&SnapshotEntry::File(store)))?;
            let before = script_paths_of(&store, path)?;
            let mut holds = HashSet::new();
            for row in store
                .instances
                .iter()
                .filter(|row| there.contains(&row.settings_id))
            {
                let mut above = row.parent_index;
                while let Some(row) = above.filter(|row| holds.insert(*row)) {
                    above = store.instances[row].parent_index;
                }
            }
            let mut bare = HashSet::new();
            for row in holds {
                let row = &mut store.instances[row];
                if left.contains(&row.settings_id) {
                    row.properties.clear();
                    row.attributes.clear();
                    bare.insert(row.settings_id.clone());
                }
            }
            remove_others(&mut store, |id| !left.contains(id) || bare.contains(id))?;
            let after = script_paths_of(&store, path)?;
            let gone =
                (before.iter()).filter(|(id, _)| !after.contains_key(*id) || bare.contains(*id));
            changed.extend(
                gone.flat_map(|(_, script)| [Some(script.clone()), other_file_form(script)])
                    .flatten()
                    .map(|script| (script, None)),
            );
            let digest = held.keep(path, &encode_settings_bytecode(&store)?)?;
            changed.insert(path.clone(), Some(digest));
        }
        if !changed.is_empty() {
            take_digests(Arc::make_mut(&mut held.hashes), changed);
            held.copy_to(&self.held)?;
        }
        Ok(())
    }

    /// Takes `changed`, what `files` last synced from Studio, for what the
    /// place file holds there, or `assumed` to. Where a sync has compared both
    /// sides since the last save the file has none of it. `compared` are the
    /// paths at which this one did, and `replaced` says that it had Studio hold
    /// the files alone.
    fn learn(
        &self,
        files: &SyncedFiles,
        mut changed: Digests,
        (compared, replaced): (Vec<PathBuf>, bool),
        assumed: impl FnOnce() -> Option<Assumed>,
    ) -> Result<()> {
        let mut open = self.known.clone().unwrap_or_default();
        let mut held = SyncedFiles::default();
        if !changed.is_empty() {
            held = self.held()?;
            let known = ScopeSet::new(&open.scopes);
            changed.retain(|path, _| {
                !known.contains(path) || is_store_path(path) && !held.hashes.contains_key(path)
            });
        }
        // It asks Studio, so only where something is left to tell.
        let assumed = (!changed.is_empty()).then(assumed).flatten();
        let all = assumed == Some(Assumed::All);
        if !changed.is_empty() {
            let (mut moved, mut left) = (PathMap::new(), BTreeSet::new());
            for (path, digest) in changed.iter().filter(|(path, _)| is_store_path(path)) {
                if let Some(digest) = digest
                    && let Some((gone, stores)) =
                        self.moved(&held, (files, path, digest), &open.elsewhere)?
                {
                    let gone_over = if replaced { &compared[..] } else { &[] };
                    let store = with_moved(stores, &gone, (files, &changed), gone_over)?;
                    moved.insert(path.clone(), store);
                    if !replaced {
                        let taken = match all {
                            true => taken_beside(
                                path,
                                &gone.iter().cloned().collect(),
                                (&held, files, &changed),
                            )?,
                            false => HashSet::new(),
                        };
                        left.extend(gone.into_iter().filter(|id| !taken.contains(id)));
                    }
                }
            }
            if all && !open.left.is_empty() {
                let taken = taken_beside(
                    Path::new(""),
                    &open.left,
                    (&Default::default(), files, &changed),
                )?;
                open.left.retain(|id| !taken.contains(id));
            }
            open.left.extend(left);
            for (path, store) in moved {
                let digest = files.keep(&path, &store)?;
                changed.insert(path, Some(digest));
            }
        }
        if !open.elsewhere.is_empty() {
            let services = compared
                .iter()
                .filter_map(|path| storage::service_of_store(path));
            let services = services.collect::<HashSet<_>>();
            if (sync_services().iter()).all(|service| services.contains(service)) {
                open.elsewhere.clear();
            }
        }
        open.scopes.extend(compared);
        if !changed.is_empty() {
            match assumed {
                Some(assumed) => {
                    let first = (changed.keys())
                        .filter(|path| is_store_path(path) && !open.assumed.contains_key(*path));
                    let first = first
                        .filter_map(|path| Some((path.clone(), held.hashes.get(path)?.clone())));
                    open.saved.extend(first);
                    let paths = changed.keys();
                    (open.assumed).extend(paths.map(|path| (path.clone(), assumed)));
                }
                None => {
                    open.assumed.retain(|path, _| !changed.contains_key(path));
                    open.saved.retain(|path, _| !changed.contains_key(path));
                }
            }
        }
        if self.known.as_ref() != Some(&open) {
            self.write(&open)?;
        }
        if changed.is_empty() {
            return Ok(());
        }
        let mut hashes = Arc::unwrap_or_clone(held.hashes);
        take_digests(&mut hashes, changed);
        SyncedFiles {
            path: files.path.clone(),
            hashes: Arc::new(hashes),
            ..Default::default()
        }
        .copy_to(&self.held)?;
        Ok(())
    }
}

/// Files by their digests, none for one that is gone.
pub(super) type Digests = PathMap<Option<String>>;

/// The store of Studio that is `now` as the place file has it, which was saved
/// before the instances `gone` moved out of it. What Studio had done to these
/// by then is in the other stores of `changed`.
fn with_moved(
    [was, now]: [FileBytes; 2],
    gone: &HashSet<String>,
    changed: (&SyncedFiles, &Digests),
    compared: &[PathBuf],
) -> Result<Vec<u8>> {
    let was = settings_document(Some(&SnapshotEntry::File(was)))?;
    let mut now = settings_document(Some(&SnapshotEntry::File(now)))?;
    put_back(&was, &mut now, gone);
    for sides in own_in_studio(changed, compared)? {
        take_own(sides, &mut now, gone);
    }
    encode_settings_bytecode(&now)
}

/// Puts the instances of `ids` that `was` had into `now`, with what refers to
/// them. Those it has stay where they are and get their values.
fn put_back(was: &SettingsBytecode, now: &mut SettingsBytecode, ids: &HashSet<String>) {
    let ours = |row: &SettingsBytecodeInstance| ids.contains(&row.settings_id);
    let there = now.instances.len();
    let rows = now.instances.iter().enumerate();
    let mut at = rows
        .map(|(row, instance)| (instance.settings_id.clone(), row))
        .collect::<HashMap<_, _>>();
    for instance in was.instances.iter().filter(|row| ours(row)) {
        if let Some(row) = at.get(&instance.settings_id) {
            let row = &mut now.instances[*row];
            row.properties.clone_from(&instance.properties);
            row.attributes.clone_from(&instance.attributes);
        } else {
            at.insert(instance.settings_id.clone(), now.instances.len());
            now.instances.push(instance.clone());
        }
    }
    let named = |reference: &Map<String, Value>| {
        let row = reference.get("instanceIndex")?.as_u64()?.checked_sub(1)?;
        was.instances.get(usize::try_from(row).ok()?)
    };
    for instance in &was.instances {
        let Some(row) = at.get(&instance.settings_id).copied() else {
            continue;
        };
        let new = ours(instance);
        if row >= there {
            let parent = (instance.parent_index).map(|parent| &was.instances[parent].settings_id);
            now.instances[row].parent_index = parent.and_then(|parent| at.get(parent).copied());
        }
        for (name, value) in &instance.properties {
            let mut leads = false;
            for_each_reference(value, &mut |reference| {
                leads |= named(reference).is_some_and(|target| new || ours(target));
            });
            if !leads {
                continue;
            }
            let mut value = value.clone();
            for_each_reference_mut(&mut value, &mut |reference| {
                let target = named(reference).and_then(|target| at.get(&target.settings_id));
                if let Some(row) = target {
                    reference.insert("instanceIndex".to_string(), json!(row + 1));
                }
            });
            now.instances[row].properties.insert(name.clone(), value);
        }
    }
}

/// Values by their names, none for one that is missing.
type NamedValues = Vec<(String, Option<Value>)>;

/// The values of the properties and of the attributes that the instances of `ids` have in `opened` as they were `saved`,
/// each with its row. Those may have others in `known`, a later sync.
fn values_as_saved(
    [saved, known, opened]: [&SettingsBytecode; 3],
    ids: &HashSet<String>,
) -> Vec<(usize, [NamedValues; 2])> {
    let [had, has] = [saved, known].map(|store| {
        let rows = (store.instances.iter()).filter(|row| ids.contains(&row.settings_id));
        rows.map(|row| (row.settings_id.as_str(), row))
            .collect::<HashMap<_, _>>()
    });
    let mut aligned = opened.clone();
    align_equivalent_values(saved, &mut aligned);
    let rows = opened.instances.iter().zip(&aligned.instances).enumerate();
    rows.filter_map(|(at, (row, aligned))| {
        let had = had.get(row.settings_id.as_str())?;
        let has = has.get(row.settings_id.as_str())?;
        let values = [
            [
                &had.properties,
                &has.properties,
                &aligned.properties,
                &row.properties,
            ],
            [
                &had.attributes,
                &has.attributes,
                &aligned.attributes,
                &row.attributes,
            ],
        ];
        let values = values.map(|[had, has, aligned, row]| {
            let names = had.keys().chain(has.keys()).collect::<BTreeSet<_>>();
            let same = (names.into_iter()).filter(|name| had.get(*name) == aligned.get(*name));
            same.map(|name| (name.clone(), row.get(name).cloned()))
                .collect()
        });
        Some((at, values))
    })
    .collect()
}

/// The stores of Studio among `changed` that a sync `compared` and the last
/// sync has otherwise, each with that one.
fn own_in_studio(
    (files, changed): (&SyncedFiles, &Digests),
    compared: &[PathBuf],
) -> Result<Vec<[SettingsBytecode; 2]>> {
    let within = ScopeSet::new(compared);
    let stores = changed.iter().filter_map(|(path, digest)| {
        let digest = digest.as_ref()?;
        (is_store_path(path) && within.contains(path)).then_some((path, digest))
    });
    let last = SyncedFiles::read(files.path.clone())?.unwrap_or_default();
    let mut own = Vec::new();
    for (path, digest) in stores {
        if last.hashes.get(path) != Some(digest)
            && let Some((studio, last)) = files.kept_as(path, digest).zip(last.kept(path))
        {
            let store = |bytes| settings_document(Some(&SnapshotEntry::File(bytes)));
            own.push([store(studio)?, store(last)?]);
        }
    }
    Ok(own)
}

/// Gives the instances of `ids` in `now` the values that Studio alone has.
fn take_own(
    [studio, last]: [SettingsBytecode; 2],
    now: &mut SettingsBytecode,
    ids: &HashSet<String>,
) {
    let synced = (last.instances.iter())
        .map(|row| (row.settings_id.as_str(), row))
        .collect::<HashMap<_, _>>();
    let changed = (studio.instances.iter())
        .filter(|row| ids.contains(&row.settings_id))
        .filter_map(|row| Some((row, *synced.get(row.settings_id.as_str())?)));
    for (row, synced) in changed {
        let Some(now) = (now.instances.iter_mut()).find(|it| it.settings_id == row.settings_id)
        else {
            continue;
        };
        for (name, value) in &row.properties {
            let mut leads = false;
            for_each_reference(value, &mut |_| leads = true);
            if !leads && synced.properties.get(name) != Some(value) {
                now.properties.insert(name.clone(), value.clone());
            }
        }
        for (name, value) in &row.attributes {
            if synced.attributes.get(name) != Some(value) {
                now.attributes.insert(name.clone(), value.clone());
            }
        }
    }
}

/// Those of `ids` that a sync took from Studio in another store than that at
/// `path`: one of `changed`, or as `held` has it.
fn taken_beside(
    path: &Path,
    ids: &BTreeSet<String>,
    (held, files, changed): (&SyncedFiles, &SyncedFiles, &Digests),
) -> Result<HashSet<String>> {
    let mut taken = HashSet::new();
    let others = held.hashes.keys().chain(changed.keys());
    let others = others.filter(|other| is_store_path(other) && *other != path);
    for other in others.collect::<BTreeSet<_>>() {
        let store = match changed.get(other) {
            Some(digest) => (digest.as_ref()).and_then(|digest| files.kept_as(other, digest)),
            None => held.kept(other),
        };
        if let Some(store) = store {
            let there = ids_in(SettingsBytecode::decode_structure(&store)?);
            taken.extend(there.into_iter().filter(|id| ids.contains(id)));
        }
        if taken.len() == ids.len() {
            break;
        }
    }
    Ok(taken)
}

fn take_digests(hashes: &mut PathMap<String>, changed: Digests) {
    for (path, digest) in changed {
        match digest {
            Some(digest) => hashes.insert(path, digest),
            None => hashes.remove(&path),
        };
    }
}

fn ids_in(store: SettingsBytecode) -> HashSet<String> {
    let rows = store.instances.into_iter();
    rows.map(|row| row.settings_id).collect()
}

/// The instances that a store had and has no more.
fn gone_between([was, now]: [FileBytes; 2]) -> Result<HashSet<String>> {
    if same_structure_frame(&was, &now) {
        return Ok(HashSet::new());
    }
    let now = ids_in(SettingsBytecode::decode_structure(&now)?);
    let mut gone = ids_in(SettingsBytecode::decode_structure(&was)?);
    gone.retain(|id| !now.contains(id));
    Ok(gone)
}

/// Where `now` differs from `last`.
pub(super) fn changed_digests(last: &PathMap<String>, now: &PathMap<String>) -> Digests {
    (last.beside(now))
        .filter(|(_, [last, now])| last != now)
        .map(|(path, [_, now])| (path.clone(), now.cloned()))
        .collect()
}

/// What the ids begin with that `as_opened` gives.
pub(super) const OPENED_ID: &str = "opened:";

/// The store of a place file as Studio opens it, under the ids of the
/// instances that a sync `known` since has. The import gave it those the files
/// have `now`, and new ones, which may be of others in `known`.
fn as_opened(
    known: &SettingsBytecode,
    (place, now): (&[u8], &HashSet<String>),
    assumed: Assumed,
) -> Result<Option<SettingsBytecode>> {
    let mut opened = settings_document(Some(&SnapshotEntry::file(place.to_vec())))?;
    let ids = known.instances.iter().map(|row| row.settings_id.as_str());
    let ids = ids.collect::<HashSet<_>>();
    let mut free = (0_usize..)
        .map(|number| format!("{OPENED_ID}{number:x}"))
        .filter(|id| !ids.contains(id.as_str()));
    let mut give = |row: &mut SettingsBytecodeInstance, id: Option<String>| {
        let id = id.or_else(|| free.next()).expect("the numbers do not end");
        (std::mem::replace(&mut row.settings_id, id.clone()), id)
    };
    let new = (opened.instances.iter_mut())
        .filter(|row| !now.contains(&row.settings_id))
        .map(|row| give(row, None))
        .collect();
    refer_by_new_ids(&mut opened, &new);
    if assumed == Assumed::All {
        let moved = moved_by_name(known, &opened);
        let taken = moved.values().collect::<HashSet<_>>();
        let renamed = (opened.instances.iter_mut())
            .filter_map(|row| match moved.get(&row.settings_id) {
                Some(id) => Some(give(row, Some(id.clone()))),
                None if taken.contains(&row.settings_id) => Some(give(row, None)),
                None => None,
            })
            .collect();
        refer_by_new_ids(&mut opened, &renamed);
    }
    let given = opened.instances.iter().map(|row| row.settings_id.clone());
    let given = given.collect::<Vec<_>>();
    if !align_settings_ids_to_reference(known, &mut opened) {
        return Ok(None);
    }
    let mut left = (known.instances.iter())
        .map(|row| (row.settings_id.as_str(), row.class_name.as_str()))
        .collect::<HashMap<_, _>>();
    for row in &opened.instances {
        left.remove(row.settings_id.as_str());
    }
    // The import tells an instance that has another name now, where the
    // alignment leaves it alone. Studio may still have it where the files had
    // not all.
    let mut renamed = HashMap::new();
    for (row, given) in opened.instances.iter_mut().zip(given) {
        if ids.contains(row.settings_id.as_str()) {
            continue;
        }
        let same = left.get(given.as_str()) == Some(&row.class_name.as_str());
        if assumed == Assumed::All && same {
            left.remove(given.as_str());
            renamed.extend([give(row, Some(given))]);
        } else if !row.settings_id.starts_with(OPENED_ID) {
            renamed.extend([give(row, None)]);
        }
    }
    refer_by_new_ids(&mut opened, &renamed);
    // Studio makes these itself where a place file has none.
    for (row, instance) in known.instances.iter().enumerate() {
        let parent = instance
            .parent_index
            .map(|parent| &known.instances[parent].settings_id);
        if left.contains_key(instance.settings_id.as_str())
            && super::push_flow::is_native_container(known, row)
            && let Some(parent) =
                (opened.instances.iter()).position(|row| Some(&row.settings_id) == parent)
        {
            opened.instances.push(SettingsBytecodeInstance {
                parent_index: Some(parent),
                ..instance.clone()
            });
        }
    }
    Ok(Some(opened))
}

/// The ids in `known` of the instances that a place file has elsewhere, by
/// those in `opened`: one that alone has the name of one the files have is that
/// one, and not what stands in its place, which the import takes for it.
fn moved_by_name(known: &SettingsBytecode, opened: &SettingsBytecode) -> HashMap<String, String> {
    let named = |store: &SettingsBytecode| {
        let rows = store.instances.iter();
        let named = rows.map(|row| {
            let name = (row.name.clone(), row.class_name.clone());
            (row.settings_id.clone(), name)
        });
        named.collect::<HashMap<_, _>>()
    };
    let (had, has) = (named(known), named(opened));
    let elsewhere =
        |row: &&SettingsBytecodeInstance| has.get(&row.settings_id) != had.get(&row.settings_id);
    let was = ids_by_name(known.instances.iter().filter(elsewhere));
    let new = |row: &&SettingsBytecodeInstance| !had.contains_key(&row.settings_id);
    let is = ids_by_name(opened.instances.iter().filter(new));
    let moved = is.into_iter().filter_map(|(name, id)| {
        let known = was.get(&name).copied()??;
        Some((id?.to_string(), known.to_string()))
    });
    moved.collect()
}

/// The ids of the `rows` by their names and classes, none for those that more
/// than one has.
fn ids_by_name<'a>(
    rows: impl Iterator<Item = &'a SettingsBytecodeInstance>,
) -> HashMap<(&'a str, &'a str), Option<&'a str>> {
    let mut ids = HashMap::new();
    for row in rows {
        (ids.entry((row.name.as_str(), row.class_name.as_str())))
            .and_modify(|id| *id = None)
            .or_insert(Some(row.settings_id.as_str()));
    }
    ids
}

fn refer_by_new_ids(store: &mut SettingsBytecode, renamed: &HashMap<String, String>) {
    if renamed.is_empty() {
        return;
    }
    let service = store_service(store).map(str::to_string);
    for row in &mut store.instances {
        for values in [&mut row.properties, &mut row.attributes] {
            remap_record_reference_ids(values, renamed, service.as_deref());
        }
    }
}

/// Takes out of a store that a Studio `opened` what is Studio's own there. Of
/// a sync that had `assumed` all, that is a script that was not `synced` and
/// went to another store with the one above it, and all that did with one that
/// `left`.
fn leave_own(
    (known, opened): (&SettingsBytecode, &mut SettingsBytecode),
    (path, assumed, left): (&Path, Assumed, &BTreeSet<String>),
    synced: &dyn Fn(&Path) -> bool,
) -> Result<()> {
    if assumed == Assumed::Some {
        return remove_others(opened, |id| !id.starts_with(OPENED_ID));
    }
    let ids = known.instances.iter().map(|row| row.settings_id.as_str());
    let ids = ids.collect::<HashSet<_>>();
    let rows = &opened.instances;
    let is_new = |row: &SettingsBytecodeInstance| row.settings_id.starts_with(OPENED_ID);
    let went = |row: usize| left.contains(&rows[row].settings_id);
    let moved = |row: usize| {
        went(row) || !is_new(&rows[row]) && !ids.contains(rows[row].settings_id.as_str())
    };
    if !(0..rows.len()).any(moved) {
        return Ok(());
    }
    let below = |row: &SettingsBytecodeInstance, is: &dyn Fn(usize) -> bool| {
        std::iter::successors(row.parent_index, |above| rows[*above].parent_index).any(is)
    };
    let scripts = source_paths_by_settings_index(opened, path)?;
    let own = (rows.iter().zip(scripts))
        .filter(|(row, script)| {
            is_new(row)
                && match script {
                    Some(script) => below(row, &moved) && !synced(script),
                    None => below(row, &went),
                }
        })
        .map(|(row, _)| row.settings_id.clone())
        .collect::<HashSet<_>>();
    remove_others(opened, |id| !own.contains(id))
}

fn unique_id(row: &SettingsBytecodeInstance) -> Option<&str> {
    row.properties.get("UniqueId")?.get("value")?.as_str()
}

/// What the `last` sync and `held` have of the stores that differ there and
/// are none of these, where one of these has instances without a known id.
fn changed_since(
    stores: &PathMap<(SettingsBytecode, SettingsBytecode)>,
    (held, last): (&SyncedFiles, Option<&SyncedFiles>),
) -> Result<Vec<(SettingsBytecode, SettingsBytecode)>> {
    let mut opened = stores.values().flat_map(|(_, opened)| &opened.instances);
    let unnamed =
        opened.any(|row| row.settings_id.starts_with(OPENED_ID) && unique_id(row).is_some());
    let last = last.filter(|_| unnamed);
    let changed = last.into_iter().flat_map(|last| {
        let stores = (last.hashes.iter())
            .filter(|(path, _)| is_store_path(path) && !stores.contains_key(*path))
            .filter(|(path, digest)| held.hashes.get(*path) != Some(digest));
        stores
            .map(move |(path, _)| [last, held].map(|side| side.kept(path).map(SnapshotEntry::File)))
    });
    changed
        .map(|[last, held]| {
            Ok((
                settings_document(last.as_ref())?,
                settings_document(held.as_ref())?,
            ))
        })
        .collect()
}

/// Gives the instances that `as_opened` had to name the ids they were known by
/// in another store, also one of the `others`, that has them no more, as their
/// UniqueIds tell.
fn name_moved(
    stores: &mut PathMap<(SettingsBytecode, SettingsBytecode)>,
    others: &[(SettingsBytecode, SettingsBytecode)],
) {
    let ids = |store: &SettingsBytecode| {
        let ids = store.instances.iter().map(|row| row.settings_id.clone());
        ids.collect::<HashSet<_>>()
    };
    let mut gone = HashMap::<_, Vec<_>>::new();
    for (known, opened) in stores.values().chain(others) {
        let there = ids(opened);
        let left = (known.instances.iter()).filter(|row| !there.contains(&row.settings_id));
        for (unique, row) in left.filter_map(|row| Some((unique_id(row)?.to_string(), row))) {
            let was = (row.settings_id.clone(), row.class_name.clone());
            gone.entry(unique).or_default().push(was);
        }
    }
    for (_, opened) in stores.values_mut().filter(|_| !gone.is_empty()) {
        let there = ids(opened);
        let mut renamed = HashMap::new();
        for row in &mut opened.instances {
            let was = unique_id(row).and_then(|unique| gone.get(unique));
            if let Some([(id, class)]) = was.map(Vec::as_slice)
                && row.settings_id.starts_with(OPENED_ID)
                && *class == row.class_name
                && !there.contains(id)
            {
                renamed.insert(
                    std::mem::replace(&mut row.settings_id, id.clone()),
                    id.clone(),
                );
            }
        }
        refer_by_new_ids(opened, &renamed);
    }
}

/// Gives the references of the `opened` stores that name an instance of
/// another store by its path alone, as an import writes them, the id a sync
/// knows it by there. The other stores are as `held` has them.
fn name_targets(
    root: &Path,
    opened: &mut PathMap<(SettingsBytecode, SettingsBytecode)>,
    held: &SyncedFiles,
) -> Result<()> {
    let Some(first) = opened.keys().next() else {
        return Ok(());
    };
    let placed = PlacedStores::beside(&root.join(first));
    let key = |path: &Path| storage::store_key(&root.join(path));
    let leads = |reference: &Map<String, Value>| {
        if reference.contains_key("settingsId") {
            return None;
        }
        let (names, ordinals) = strict_reference_path(reference).ok()??;
        Some((placed.led_into(&names).0, (names, ordinals?)))
    };
    let mut wanted = HashMap::<_, HashSet<_>>::new();
    for (path, (_, store)) in &*opened {
        let own = key(path);
        for value in (store.instances.iter()).flat_map(|row| row.properties.values()) {
            for_each_reference(value, &mut |reference| {
                if let Some((into, (mut names, _))) = leads(reference)
                    && Some(&into) != own.as_ref()
                {
                    wanted.entry(into).or_default().extend(names.pop());
                }
            });
        }
    }
    let mut targets = HashMap::new();
    let others = held.hashes.keys().filter(|path| is_store_path(path));
    for path in opened.keys().chain(others).collect::<BTreeSet<_>>() {
        let Some((key, names)) = key(path).and_then(|key| wanted.remove_entry(&key)) else {
            continue;
        };
        let kept = match opened.get(path) {
            Some((_, store)) => Cow::Borrowed(store),
            None => {
                let kept = held.kept(path).map(SnapshotEntry::file);
                Cow::Owned(settings_document(kept.as_ref())?)
            }
        };
        let rows = (kept.instances.iter().enumerate())
            .filter(|(_, instance)| names.contains(&instance.name))
            .map(|(row, _)| row)
            .collect::<Vec<_>>();
        let paths = placed.paths(&kept, &key, &rows).into_iter();
        targets.extend(paths.filter_map(|(row, path)| {
            let id = kept.instances[row].settings_id.clone();
            let target = (key.clone(), (path.path_segments, path.path_ordinals));
            (!id.starts_with(OPENED_ID)).then_some((target, id))
        }));
    }
    for (_, store) in opened.values_mut() {
        for row in &mut store.instances {
            visit_reference_objects_mut(&mut row.properties, |reference| {
                if let Some(id) = leads(reference).and_then(|target| targets.get(&target)) {
                    reference.insert("settingsId".to_string(), json!(id));
                }
            });
        }
    }
    Ok(())
}

/// Removes the instances that are not to `stay` by their ids.
fn remove_others(document: &mut SettingsBytecode, stay: impl Fn(&str) -> bool) -> Result<()> {
    let others = (document.instances.iter().enumerate())
        .filter(|(_, instance)| instance.parent_index.is_some())
        .filter(|(_, instance)| !stay(&instance.settings_id))
        .map(|(row, _)| row)
        .collect::<Vec<_>>();
    if !others.is_empty() {
        crate::settings::instance::remove_instances_at_indices(document, &others, true)?;
    }
    Ok(())
}

/// Studio's store with each value that means the same as the files write it,
/// and without `all` with the instances alone that the files' one has too: the
/// others are Studio's own, and the files never deleted them.
pub(super) fn studio_store(
    files: Option<&SnapshotEntry>,
    studio: Vec<u8>,
    all: bool,
) -> Result<Option<Vec<u8>>> {
    let studio = SnapshotEntry::file(studio);
    let unlike = super::unlike_rows::unlike_rows([None, files, Some(&studio)], None, None)?;
    let (files, mut held, rows) = match unlike {
        Some(([_, files, held], rows)) => (files, held, Some(rows)),
        None => (
            settings_document(files)?,
            settings_document(Some(&studio))?,
            None,
        ),
    };
    if rows.is_none() && !align_settings_ids_to_reference(&files, &mut held) {
        return Ok(None);
    }
    let own = rows.is_some().then(|| held.clone());
    if !all {
        let ids = files.instances.iter().map(|row| row.settings_id.as_str());
        let ids = ids.collect::<HashSet<_>>();
        remove_others(&mut held, |id| ids.contains(id))?;
    }
    align_equivalent_values(&files, &mut held);
    let store = match rows {
        Some(rows) => rows.studio.encoded(held, own.as_ref())?,
        None => encode_settings_bytecode(&held)?,
    };
    Ok(Some(store))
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
    let path = pull_state_path(root, key);
    let mut hashes = baseline.file_digests(|_| true).collect();
    Aside::read(&path).ok()?.put_back(&mut hashes);
    Some(SyncedFiles {
        path,
        hashes: Arc::new(hashes),
        ..Default::default()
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
    /// Held for each pair while a request follows it: the first one after a
    /// Studio opened may read its place file.
    static FOLLOWED: Mutex<BTreeMap<String, Arc<Mutex<()>>>> = Mutex::new(BTreeMap::new());
    let key = identity.pair_key();
    let followed = Arc::clone(FOLLOWED.lock_recover().entry(key.clone()).or_default());
    let _followed = followed.lock_recover();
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
        let _selection = bound_context::select_for_thread(context);
        let mut held = state.settled(context, &mut open, last.as_ref())?;
        if let Some(last) = &last {
            state.name_as(&mut held, last)?;
        }
        if !open.elsewhere.is_empty() {
            state.leave_elsewhere(&mut held, &std::mem::take(&mut open.elsewhere))?;
        }
        if last.as_ref().is_none_or(|last| last.hashes != held.hashes) {
            if let Some(last) = &last {
                open.lost.extend(missing(context, last, &held)?);
                open.went = went(context, last, &held);
            }
            last = Some(held.copy_to(&pull_state_path(Path::new(&context.root), &key))?);
        }
    }
    if saved && !saved_before || known.is_none() {
        state.saved(&mut open, last.as_ref())?;
    }
    if known.is_none() {
        open.assumed = (last.iter())
            .flat_map(|last| last.hashes.keys())
            .map(|path| (path.clone(), Assumed::Some))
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
) -> Result<PathMap<Option<String>>> {
    let differing = (last.hashes.unlike(&held.hashes))
        .filter(|path| {
            let file = file_digest(context, path);
            file.as_ref() != held.hashes.get(path)
                && (file.is_none() || last.hashes.contains_key(path))
        })
        .cloned();
    let (stores, mut missing) =
        differing.partition::<HashSet<_>, _>(|path: &PathBuf| is_store_path(path));
    let copies = |files: &SyncedFiles| ProjectSnapshot {
        entries: (stores.iter())
            .filter_map(|path| Some((path.clone(), SnapshotEntry::file(files.kept(path)?))))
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

/// The files of the last sync that `held` has not and the disk neither.
fn went(context: &BoundContext, last: &SyncedFiles, held: &SyncedFiles) -> PathMap<String> {
    let root = Path::new(&context.root);
    (last.hashes.unlike(&held.hashes))
        .filter(|path| !is_store_path(path) && !held.hashes.contains_key(path))
        .filter(|path| !root.join(path).is_file())
        .filter_map(|path| Some((path.clone(), last.hashes.get(path)?.clone())))
        .collect()
}

fn file_digest(context: &BoundContext, path: &Path) -> Option<String> {
    let root = Path::new(&context.root);
    let part = config::ProjectParts::default().read(root, path).ok()?;
    let bytes = part.or_else(|| fs::read(root.join(path)).ok())?;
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

/// A store as `studio_store` gives it, worked out beside the sync.
type WorkedOut = JoinHandle<Result<Option<Vec<u8>>>>;

/// What Studio held as a sync began, which its place file is taken to hold
/// once that sync is through.
#[derive(Default)]
pub(super) struct Learned {
    /// The digest of the place file then.
    file: u64,
    changed: Digests,
    /// Those of `changed` that the files have no more.
    gone: HashSet<PathBuf>,
    /// The stores that the files do not have so.
    stores: Vec<(PathBuf, WorkedOut)>,
    /// The stores and the files that describe instances among `changed`: the
    /// last sync may keep others.
    contents: Vec<(PathBuf, FileBytes)>,
    compared: Vec<PathBuf>,
    /// Whether the sync had Studio hold the files alone.
    pub(super) replaced: bool,
    assumed: Option<Assumed>,
}

impl Learned {
    /// Keeps it after a push, of what the last sync has now: a file that the
    /// push left alone was never the same on both sides.
    pub(super) fn keep_synced(
        mut self,
        context: &BoundContext,
        bridge: &BridgeServer,
    ) -> Result<()> {
        if self.changed.is_empty() && self.stores.is_empty() {
            return Ok(());
        }
        let last = synced_files(context, bridge)?;
        let synced = |path: &Path| last.hashes.contains_key(path);
        (self.changed)
            .retain(|path, digest| digest.is_none() || self.gone.contains(path) || synced(path));
        self.stores.retain(|(path, _)| synced(path));
        self.keep(context, bridge)
    }

    pub(super) fn keep(mut self, context: &BoundContext, bridge: &BridgeServer) -> Result<()> {
        let identity = PairIdentity::from_context(context, bridge)?;
        let state = state_of(context, &identity)?;
        let Some(state) = state.filter(|state| state.file.digest == self.file) else {
            return Ok(());
        };
        let files = SyncedFiles {
            path: pull_state_path(Path::new(&context.root), &identity.pair_key()),
            ..Default::default()
        };
        for (path, store) in self.stores {
            if let Some(store) = store.join().expect("Learning a store panicked")? {
                files.keep(&path, &store)?;
                (self.changed).insert(path, Some(crate::system::files::sha256_hex(&store)));
            }
        }
        for (path, store) in self.contents {
            if self.changed.contains_key(&path) {
                files.keep(&path, &store)?;
            }
        }
        let compared = (self.compared, self.replaced);
        state.learn(&files, self.changed, compared, || self.assumed)
    }
}

/// What differs between the sides of a push that has Studio hold the files
/// alone, each as Studio's own change too.
pub(super) fn replaced_in_studio([files, studio]: [&ProjectSnapshot; 2]) -> MergeChanges {
    let differing = files.unlike(studio).cloned().collect::<HashSet<_>>();
    MergeChanges {
        editor: differing.clone(),
        studio: differing,
        ..Default::default()
    }
}

/// What a sync that leaves `files` in the project learns of the place file
/// from what `studio` holds before it. One that `compared` paths left the files
/// with all that Studio has there, as the merge says. Of another, only what it
/// synced first counts: Studio keeps some of its own.
pub(super) fn learn_studio(
    context: &BoundContext,
    bridge: &BridgeServer,
    (studio, files): (&ProjectSnapshot, &ProjectSnapshot),
    compared: Option<(&[PathBuf], &MergeChanges)>,
) -> Result<Learned> {
    let identity = PairIdentity::from_context(context, bridge)?;
    let last = follow_place(context, bridge, &identity)?.unwrap_or_default();
    let Some(mut state) = state_of(context, &identity)? else {
        return Ok(Learned::default());
    };
    state.leave_found(studio, files)?;
    let known = ScopeSet::new(state.known.iter().flat_map(|open| &open.scopes));
    let scopes = compared.map_or(&[][..], |(paths, _)| paths);
    let within = ScopeSet::new(scopes);
    let has_file = |path: &Path| files.entries.contains_key(path);
    let own = (studio.entries.keys())
        .filter(|path| !last.hashes.contains_key(*path) && !is_store_path(path));
    let gone = (last.hashes.keys().chain(own))
        .filter(|path| within.contains(path) && !has_file(path))
        .collect::<Vec<_>>();
    // Of a store that they lost the files say nothing.
    let lost = gone.iter().filter(|path| is_store_path(path));
    let lost = lost.map(|path| (*path).clone()).collect::<Vec<_>>();
    let with_lost = gone_with_stores(&lost, gone.iter().copied(), &has_file);
    let with_lost = with_lost.chain(&lost).collect::<HashSet<_>>();
    let gone = (gone.iter().copied()).filter(|path| !with_lost.contains(path));
    let digest = |bytes: &[u8]| Some(crate::system::files::sha256_hex(bytes));
    // With its first child in Studio, or without its last, a script has the
    // other form of its file there.
    let forms = (gone.clone().filter_map(|path| other_file_form(path)))
        .filter(|path| !has_file(path))
        .filter_map(|path| match studio.entries.get(&path) {
            Some(SnapshotEntry::File(bytes)) => Some((path, digest(bytes))),
            _ => None,
        });
    let forms = forms.collect::<Digests>();
    // What Studio did to one that moved in the files is told where it is there.
    let left_edited = |path: &Path| match (studio.entries.get(path), files.entries.get(path)) {
        (Some(SnapshotEntry::File(bytes)), None) => digest(bytes).as_ref() != last.hashes.get(path),
        (Some(studio), Some(files)) => is_store_path(path) && studio != files,
        _ => false,
    };
    let paths = (files.entries.iter())
        .filter(|(_, entry)| matches!(entry, SnapshotEntry::File(_)))
        .map(|(path, _)| path)
        .chain(gone)
        .filter(|path| {
            let new = !last.hashes.contains_key(*path);
            (!known.contains(path) || new && is_store_path(path))
                && match compared {
                    Some((_, by)) => {
                        new || !by.studio.contains(*path)
                            || by.editor.contains(*path)
                            || by.decided
                            || left_edited(path)
                    }
                    None => new,
                }
        })
        .collect::<Vec<_>>();
    let found = (paths.par_iter())
        .map(|path| {
            let file = match files.entries.get(*path) {
                Some(SnapshotEntry::File(bytes)) => Some(bytes),
                _ => None,
            };
            let now = file.and_then(|bytes| digest(bytes));
            let was = last.hashes.get(*path);
            let held = match studio.entries.get(*path) {
                Some(SnapshotEntry::File(bytes)) => Some(bytes),
                _ => None,
            };
            let same = compared.is_some_and(|(_, by)| {
                ![&by.editor, &by.studio].iter().any(|by| by.contains(*path))
            });
            if same && now.as_ref() == was || was.is_none() && held.is_none() {
                return None;
            }
            Some(match (held, same || held == file) {
                (Some(held), false) if is_store_path(path) => ((*path).clone(), Err(held.clone())),
                (Some(held), false) => ((*path).clone(), Ok((digest(held), Some(held)))),
                (held, _) => ((*path).clone(), Ok((now.filter(|_| held.is_some()), file))),
            })
        })
        .collect::<Vec<_>>();
    let folders = folders_of(&lost);
    let told = |path: &&PathBuf| !lost.contains(path) && !folders.contains(path);
    let mut learned = Learned {
        file: state.file.digest,
        changed: forms,
        compared: scopes.iter().filter(told).cloned().collect(),
        ..Default::default()
    };
    for (path, held) in found.into_iter().flatten() {
        match held {
            Ok((digest, held)) => {
                if let Some(held) = held.filter(|_| digest.is_some() && !is_source_path(&path)) {
                    learned.contents.push((path.clone(), held.clone()));
                }
                learned.changed.insert(path, digest);
            }
            Err(held) => {
                let (known, all) = (files.entries.get(&path).cloned(), compared.is_some());
                let store =
                    std::thread::spawn(move || studio_store(known.as_ref(), held.to_vec(), all));
                learned.stores.push((path, store));
            }
        }
    }
    let gone = learned.changed.keys().filter(|path| !has_file(path));
    learned.gone = gone.cloned().collect();
    if !learned.changed.is_empty() || !learned.stores.is_empty() {
        let files = compared.map_or(Assumed::Some, |_| Assumed::All);
        learned.assumed = unless_saved(context, bridge, files);
    }
    Ok(learned)
}

/// `assumed` where Studio may hold what its place file does not.
fn unless_saved(
    context: &BoundContext,
    bridge: &BridgeServer,
    assumed: Assumed,
) -> Option<Assumed> {
    let unsaved = |runtime: &String| crate::automation::runtime::has_unsaved_edits(runtime, bridge);
    (context.runtime_id.as_ref())
        .is_none_or(unsaved)
        .then_some(assumed)
}

/// The stores that a pull changes in the `last` sync, as this had them. Their
/// copies go once the pull is remembered.
pub(crate) fn stores_before(
    last: &SyncedFiles,
    pulled: &crate::snapshot::export::PublishedProjectChanges,
) -> Vec<(PathBuf, FileBytes)> {
    let read = ScopeSet::new(&pulled.publish_paths);
    let changed = (last.hashes.iter()).filter(|(path, digest)| {
        is_store_path(path)
            && read.contains(path)
            && publish_digest(pulled.settled.get(*path)) != Some(digest)
    });
    changed
        .filter_map(|(path, _)| Some((path.clone(), last.kept(path)?)))
        .collect()
}

/// Takes what a pull changed in the last sync, which was `last`, for what the
/// place file holds. What Studio no longer had in the stores that were `before`
/// may be in a service that the pull did not read, or where it did not take it:
/// one that read `all` tells which. Of a service that is none of the `services`
/// read it tells nothing, though it may have written a reference there anew.
pub(crate) fn learn_pulled(
    context: &BoundContext,
    bridge: &BridgeServer,
    last: &SyncedFiles,
    pulled: &crate::snapshot::export::PublishedProjectChanges,
    (services, all, before): (&[String], bool, Vec<(PathBuf, FileBytes)>),
) -> Result<()> {
    let identity = PairIdentity::from_context(context, bridge)?;
    let now = last_synced(context, &identity.pair_key())?.unwrap_or_default();
    let read = |path: &Path| {
        !is_store_path(path)
            || storage::service_of_store(path).is_none_or(|service| services.contains(&service))
    };
    let mut changed = changed_digests(&last.hashes, &now.hashes);
    changed.retain(|path, _| read(path));
    let mut gone = HashSet::new();
    for (path, was) in before {
        if let Some(now) = now.kept(&path) {
            let mut left = gone_between([was.clone(), now])?;
            leave_removed(
                &mut left,
                Path::new(&context.root),
                (&path, was),
                (pulled, &changed),
            )?;
            gone.extend(left);
        }
    }
    if (all || !gone.is_empty())
        && let Some(state) = state_of(context, &identity)?
        && let Some(known) = &state.known
    {
        let mut open = known.clone();
        open.elsewhere.extend(gone);
        let mut conflicts = pulled.conflicts.iter().filter(|path| is_store_path(path));
        if all
            && !open.elsewhere.is_empty()
            && pulled.unheld.is_empty()
            && conflicts.all(|store| pulled.unlike.contains_key(store))
        {
            let mut there = HashSet::new();
            for store in pulled.unlike.values() {
                there.extend(ids_in(SettingsBytecode::decode_structure(store)?));
            }
            open.elsewhere.retain(|id| there.contains(id));
        }
        if open != *known {
            state.write(&open)?;
        }
    }
    let kept = [&pulled.preserved, &pulled.gone, &pulled.conflicts];
    let mut compared = match kept.iter().all(|kept| kept.is_empty()) {
        true => pulled.publish_paths.clone(),
        false => Vec::new(),
    };
    compared.retain(|path| read(path));
    let kept = [&pulled.conflicts[..], &pulled.preserved];
    learn_taken(context, bridge, &identity, (changed, compared, kept))
}

/// Takes the instances that the files had removed themselves before a pull out
/// of `gone`, those that it no longer found in Studio of the store that `was` at
/// `path`.
fn leave_removed(
    gone: &mut HashSet<String>,
    root: &Path,
    (path, was): (&Path, FileBytes),
    (pulled, changed): (&crate::snapshot::export::PublishedProjectChanges, &Digests),
) -> Result<()> {
    let Some(replaced) = pulled.previous.as_ref().filter(|_| !gone.is_empty()) else {
        return Ok(());
    };
    let replaced = |path: &Path| replaced.root().join(path);
    let mut store = replaced(path);
    if !store.exists() {
        // Of a store that they lost the files say nothing.
        store = root.join(path);
        if (pulled.changed_roots.iter()).any(|changed| path.starts_with(changed)) || !store.exists()
        {
            return Ok(());
        }
    }
    let had = reach(&store, |at| fs::read(at))?;
    if !same_structure_frame(&was, &had) {
        let had = ids_in(SettingsBytecode::decode_structure(&had)?);
        gone.retain(|id| had.contains(id));
    }
    let removed = (changed.iter())
        .filter(|(script, digest)| digest.is_none() && is_source_path(script))
        .map(|(script, _)| script)
        .filter(|script| {
            let forms = [Some((*script).clone()), other_file_form(script)];
            !forms
                .iter()
                .flatten()
                .any(|script| replaced(script).exists())
        })
        .collect::<HashSet<_>>();
    if !gone.is_empty() && !removed.is_empty() {
        let was = settings_document(Some(&SnapshotEntry::File(was)))?;
        for (id, script) in script_paths_of(&was, path)? {
            if removed.contains(&script) {
                gone.remove(&id);
            }
        }
    }
    Ok(())
}

/// The stores beside these `stores` where the `last` sync has one of the scripts
/// `contested` that the files moved to them.
fn stores_it_left(
    root: &Path,
    stores: &[PathBuf],
    (contested, last): (&HashSet<PathBuf>, &SyncedFiles),
) -> Result<Vec<PathBuf>> {
    let mut moved = contested.iter();
    if !moved.any(|path| is_source_path(path) && !last.hashes.contains_key(path)) {
        return Ok(Vec::new());
    }
    let mut ids = HashSet::new();
    for path in stores {
        if let Some(store) = reach(root.join(path), |at| unless_gone(fs::read(at)))? {
            let store = settings_document(Some(&SnapshotEntry::file(store)))?;
            let scripts = script_paths_of(&store, path)?.into_iter();
            ids.extend(
                scripts.filter_map(|(id, script)| contested.contains(&script).then_some(id)),
            );
        }
    }
    let mut left = Vec::new();
    for path in last.hashes.keys().filter(|path| is_store_path(path)) {
        if !stores.contains(path)
            && let Some(store) = last.kept(path)
            && !ids.is_disjoint(&ids_in(SettingsBytecode::decode_structure(&store)?))
        {
            left.push(path.clone());
        }
    }
    Ok(left)
}

/// Takes `changed`, what a sync took from Studio, for what the place file of
/// `identity` holds. In a service with one of `conflicts` Studio has more that
/// the files never had, and an unsaved one does not tell which of it is saved.
/// A conflict goes by the file from before the pull, and what the pull `kept` of
/// the files by the one from after it.
pub(super) fn learn_taken(
    context: &BoundContext,
    bridge: &BridgeServer,
    identity: &PairIdentity,
    (mut changed, mut compared, [conflicts, kept]): (Digests, Vec<PathBuf>, [&[PathBuf]; 2]),
) -> Result<()> {
    if changed.is_empty() && compared.is_empty() {
        return Ok(());
    }
    let Some(state) = state_of(context, identity)?.filter(|state| state.known.is_some()) else {
        return Ok(());
    };
    let files = SyncedFiles {
        path: pull_state_path(Path::new(&context.root), &identity.pair_key()),
        ..Default::default()
    };
    let assumed = std::cell::LazyCell::new(|| unless_saved(context, bridge, Assumed::All));
    if !conflicts.is_empty() && assumed.is_some() {
        // Studio may have one in another service: no file is there.
        let in_studio = (changed.iter())
            .filter(|(path, digest)| digest.is_some() && is_source_path(path))
            .map(|(path, _)| path)
            .filter(|path| !Path::new(&context.root).join(path).exists());
        let conflicts = conflicts.iter().chain(in_studio).cloned().collect();
        let mut stores = supporting_settings_scopes(context, &conflicts)?;
        let last = last_synced(context, &identity.pair_key())?.unwrap_or_default();
        stores.extend(stores_it_left(
            Path::new(&context.root),
            &stores,
            (&conflicts, &last),
        )?);
        let folders = script_folders(Path::new(&context.root), &stores).into_iter();
        let folders = folders.map(|(_, folder)| folder).collect::<Vec<_>>();
        let apart = ScopeSet::new(stores.iter().chain(&folders));
        let kept = kept.iter().map(PathBuf::as_path).collect::<HashSet<_>>();
        // Of a script that the files took, the place file itself tells.
        let is_taken = |path: &Path, digest: &Option<String>| {
            digest.is_some()
                && is_source_path(path)
                && !conflicts.contains(path)
                && !kept.contains(path)
        };
        changed.retain(|path, digest| is_taken(path, digest) || !apart.contains(path));
        compared.retain(|path| !apart.contains(path));
    }
    state.learn(&files, changed, (compared, false), || *assumed)
}

/// Remembers the files `place` was just built from or imported into.
pub(crate) fn remember_place(
    root: &Path,
    place: &Path,
    scopes: &[PathBuf],
    files: &PathMap<PublishEntryState>,
) -> Result<()> {
    let Some(state) = PlaceState::of(root, place.to_str())? else {
        return Ok(());
    };
    state.held()?.remember(scopes, &[], files, PathMap::new())?;
    let known = state.known.clone().unwrap_or_default();
    let (mut built, mut assumed, mut saved) = (known.scopes, known.assumed, known.saved);
    built.extend(scopes.iter().cloned());
    let within = ScopeSet::new(scopes);
    assumed.retain(|path, _| !within.contains(path));
    saved.retain(|path, _| !within.contains(path));
    state.write(&OpenPlace {
        file: state.file.clone(),
        scopes: built,
        made: Some(state.file.digest),
        assumed,
        elsewhere: known.elsewhere,
        left: known.left,
        saved,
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
) -> Result<Vec<(String, FileBytes)>> {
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

/// Whether nothing but `lost` waits in the files and most of the place is in
/// the services of these: a push of the whole project then sends the same and
/// reads hardly more, and the next command finds all it read.
pub(crate) fn waits_alone(
    context: &BoundContext,
    bridge: &BridgeServer,
    lost: &LostWork,
) -> Result<bool> {
    is_all_that_waits(context, &PairIdentity::from_context(context, bridge)?, lost)
}

/// The digests of the files that a Studio opened its place without, as the
/// sync before had them, but for those that went and are `synced` again.
pub(crate) fn lost_digests(root: &Path, synced: &SyncedFiles) -> PathMap<String> {
    let mut digests = PathMap::new();
    for open in open_places(&root.join(".renium").join(RECORD_DIR)) {
        let went = open.went.into_iter();
        digests.extend(went.filter(|(path, _)| !synced.hashes.contains_key(path)));
        let lost = open.lost.into_iter();
        digests.extend(lost.filter_map(|(path, digest)| Some((path, digest?))));
    }
    digests
}

/// The digests of the stores that the state of a place in `states` names
/// beside what it holds.
pub(crate) fn saved_digests(states: &Path) -> impl Iterator<Item = String> + use<> {
    open_places(states).flat_map(|open| open.saved.values().cloned().collect::<Vec<_>>())
}

fn open_places(states: &Path) -> impl Iterator<Item = OpenPlace> + use<> {
    let notes = fs::read_dir(states).into_iter().flatten().flatten();
    notes
        .map(|note| note.path())
        .filter(|note| note.extension().is_some_and(|kind| kind == "open"))
        .filter_map(|note| rmp_serde::from_slice(&fs::read(note).ok()?).ok())
}

fn is_all_that_waits(
    context: &BoundContext,
    identity: &PairIdentity,
    lost: &LostWork,
) -> Result<bool> {
    let root = Path::new(&context.root);
    let last = last_synced(context, &identity.pair_key())?.unwrap_or_default();
    let lost = lost.paths.iter().cloned().collect::<HashSet<_>>();
    let source = bound_context::source_dir(context)?;
    let roots = crate::snapshot::export::service_publish_paths(root, &source, &sync_services())?;
    let files = crate::snapshot::export::collect_publish_hashes(root, &roots)?;
    let mut sizes = BTreeMap::new();
    for (path, state) in &files {
        match state {
            PublishEntryState::Directory => {}
            PublishEntryState::File { sha256, length }
                if lost.contains(path) || last.hashes.get(path) == Some(sha256) =>
            {
                if is_store_path(path) {
                    sizes.insert(path.clone(), *length);
                }
            }
            _ => return Ok(false),
        }
    }
    let mut synced = last.hashes.keys();
    if synced.any(|path| !files.contains_key(path) && !lost.contains(path)) {
        return Ok(false);
    }
    let services = services_for_snapshot_paths(context, &lost);
    let read = sizes.iter().filter(|(path, _)| {
        let of = services_for_snapshot_paths(context, &HashSet::from([path.to_path_buf()]));
        of.iter().any(|service| services.contains(service))
    });
    Ok(2 * read.map(|(_, length)| length).sum::<u64>() >= sizes.values().sum::<u64>())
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

    fn waits_until_another_file_does(root: &Path, alone: impl Fn() -> Result<bool>) -> Result<()> {
        let other = root.join("src/ReplicatedStorage/Other.luau");
        let before = alone()?;
        fs::write(&other, "return 1")?;
        let beside = alone()?;
        fs::remove_file(&other)?;
        assert_eq!([before, beside, alone()?], [true, false, true]);
        Ok(())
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
            last.advance(&scopes, &[], digests, PathMap::new())
                .map(drop)
        };
        let from = |studio: &OpenStudio| -> Result<Option<String>> {
            let last = look(studio)?.unwrap();
            let store = last.kept(Path::new(FILES[1])).map(SnapshotEntry::file);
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
            waits_until_another_file_does(&root, || {
                is_all_that_waits(&context, &identity, &missing)
            })?;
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
        remember_place(&root, &place, &built, &PathMap::new())?;
        let state = PlaceState::of(&root, place.to_str())?.unwrap();
        let last = SyncedFiles::default();
        let found = ["instances/Lighting.renium", "src/Lighting/Made.luau"].map(PathBuf::from);
        let learn = |synced: &str, assumed: Option<Assumed>, compared: &[PathBuf]| {
            let state = PlaceState::of(&root, place.to_str())?.unwrap();
            let changed = found.clone().map(|path| (path, Some(synced.to_string())));
            let compared = (compared.to_vec(), false);
            state.learn(&state.held()?, changed.into(), compared, || assumed)?;
            let state = PlaceState::of(&root, place.to_str())?.unwrap();
            let held = state.held()?.hashes;
            let held = found.clone().map(|path| held.get(&path).cloned());
            let assumed = state.known.unwrap().assumed;
            Ok::<_, anyhow::Error>((held, assumed.into_values().collect::<Vec<_>>()))
        };
        let [new, newer] = ["new", "newer"].map(|text| Some(text.to_string()));
        assert_eq!(
            learn("new", None, &[])?,
            ([new.clone(), None], vec![]),
            "Studio adds a store that the files a place was built from lack"
        );
        state.write(&OpenPlace::default())?;
        assert_eq!(
            learn("newer", Some(Assumed::All), &built)?,
            ([newer.clone(), newer.clone()], vec![Assumed::All; 2]),
            "nothing compared the two since the last save"
        );
        assert_eq!(learn("since", None, &[])?.0, [newer.clone(), newer]);
        let state = PlaceState::of(&root, place.to_str())?.unwrap();
        let known = found.clone().map(|path| (path, Some("since".into())));
        let compared = (Vec::new(), false);
        state.learn(&state.held()?, known.into(), compared, || {
            panic!("Studio is asked about files that are known")
        })?;

        // A file nothing was sent of is none that Studio opened without.
        let made = &found[1];
        fs::create_dir_all(root.join(made).parent().unwrap())?;
        fs::write(root.join(made), "mine")?;
        let held = SyncedFiles {
            hashes: Arc::new([(made.clone(), "new".into())].into()),
            ..Default::default()
        };
        let lost = || missing(&context_at(&root), &last, &held);
        assert!(lost()?.is_empty());
        fs::remove_file(root.join(made))?;
        assert!(lost()?.keys().eq([made]));

        // A part of the project file is told by what the project says there.
        let part = PathBuf::from("default.project.json/Lighting");
        let project = r#"{"name":"P","tree":{"$className":"DataModel","Lighting":{"$properties":{"ClockTime":3}}}}"#;
        fs::write(root.join("default.project.json"), project)?;
        let bytes = config::ProjectParts::default().read(&root, &part)?.unwrap();
        let digest = crate::system::files::sha256_hex(&bytes);
        let files = |digest: &str| SyncedFiles {
            hashes: Arc::new([(part.clone(), digest.to_string())].into()),
            ..Default::default()
        };
        let lost = |held: &str| missing(&context_at(&root), &files(&digest), &files(held));
        assert!(
            lost("older")?
                .into_iter()
                .eq([(part.clone(), Some(digest.clone()))])
        );
        assert_eq!(file_digest(&context_at(&root), &part), Some(digest));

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
        let files = SnapshotEntry::file(store(&["Both", "New"])?);
        let both = studio_store(Some(&files), store(&["Own", "Both"])?, false)?;
        assert_eq!(both, Some(store(&["Both"])?));
        Ok(())
    }

    #[test]
    fn a_place_file_tells_what_unsaved_work_renamed_and_deleted() -> Result<()> {
        let store = |below: &[(&str, &str, &str)]| {
            let instance = |(id, name, class): (&str, &str, &str), parent| {
                SettingsBytecodeInstance::new(id.into(), name.into(), class.into(), parent)
            };
            let root = instance(("1", "TextChatService", "TextChatService"), None);
            let below = below.iter().map(|row| instance(*row, Some(0)));
            SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances: std::iter::once(root).chain(below).collect(),
            }
        };
        let known = store(&[
            ("debug:2", "Renamed", "Folder"),
            ("debug:3", "Made", "Part"),
            ("debug:4", "ChatWindow", "ChatWindowConfiguration"),
        ]);
        let place = encode_settings_bytecode(&store(&[
            ("debug:2", "Old", "Folder"),
            ("5", "Deleted", "Model"),
        ]))?;
        for (assumed, names) in [
            (Assumed::All, &["Old", "Deleted", "ChatWindow"][..]),
            // Studio's own, which it may hold beside those of the files.
            (Assumed::Some, &["ChatWindow"]),
        ] {
            let now = ["1", "debug:2"].map(str::to_string).into();
            let mut opened = as_opened(&known, (&place, &now), assumed)?.unwrap();
            if assumed == Assumed::Some {
                remove_others(&mut opened, |id| !id.starts_with(OPENED_ID))?;
            }
            let below = &opened.instances[1..];
            let found = below.iter().map(|row| row.name.as_str());
            assert_eq!(found.collect::<Vec<_>>(), names, "{assumed:?}");
            if assumed == Assumed::All {
                assert_eq!(below[0].settings_id, "debug:2");
                assert!(below[1].settings_id.starts_with(OPENED_ID));
                let since = store(&[
                    ("debug:2", "Old", "Folder"),
                    ("editor:7", "Deleted", "Model"),
                ]);
                let without = store(&[("debug:2", "Old", "Folder")]);
                let stores = [&opened, &since, &without].map(encode_settings_bytecode);
                let [opened, since, without] = stores;
                let opened = opened?;
                assert_eq!(with_ids_since(&opened, &without?)?, None);
                let named = with_ids_since(&opened, &since?)?.unwrap();
                let named = decode_settings_bytecode(&named)?;
                let ids = named.instances[1..].iter().map(|row| &*row.settings_id);
                let ids = ids.collect::<Vec<_>>();
                assert_eq!(ids, ["debug:2", "editor:7", "debug:4"]);
            }
        }
        Ok(())
    }

    #[test]
    fn a_place_file_tells_what_unsaved_work_moved_from_what_it_replaced() -> Result<()> {
        let store = |below: &[(&str, &str, usize)]| {
            let root = SettingsBytecodeInstance::new(
                "1".into(),
                "ServerStorage".into(),
                "ServerStorage".into(),
                None,
            );
            let below = below.iter().map(|(id, name, parent)| {
                let (id, name) = ((*id).into(), (*name).into());
                SettingsBytecodeInstance::new(id, name, "Folder".into(), Some(*parent))
            });
            SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances: std::iter::once(root).chain(below).collect(),
            }
        };
        let known = store(&[("2", "Shop", 0), ("3", "Price", 0)]);
        // The import takes the one new child for the one that is gone.
        let place = store(&[("2", "Shop", 0), ("3", "Deleted", 0), ("4", "Price", 1)]);
        let place = encode_settings_bytecode(&place)?;
        let now = ["1", "2", "3"].map(str::to_string).into();
        let opened = as_opened(&known, (&place, &now), Assumed::All)?.unwrap();
        let id = |name: &str| {
            let mut rows = opened.instances.iter();
            rows.find(|row| row.name == name)
                .map(|row| row.settings_id.as_str())
        };
        assert_eq!(id("Price"), Some("3"));
        assert!(id("Deleted").is_some_and(|id| id.starts_with(OPENED_ID)));
        Ok(())
    }

    fn rows_of(rows: &[(&str, &str, &str, Option<usize>)]) -> SettingsBytecode {
        let rows = rows.iter().map(|(id, name, class, parent)| {
            SettingsBytecodeInstance::new((*id).into(), (*name).into(), (*class).into(), *parent)
        });
        SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: rows.collect(),
        }
    }

    fn row_of<'a>(store: &'a mut SettingsBytecode, id: &str) -> &'a mut SettingsBytecodeInstance {
        let mut rows = store.instances.iter_mut();
        rows.find(|row| row.settings_id == id).unwrap()
    }

    fn set(store: &mut SettingsBytecode, id: &str, name: &str, value: Value) {
        row_of(store, id).properties.insert(name.into(), value);
    }

    /// An instance that refers to the one of `id` in its own store.
    fn refer(store: &mut SettingsBytecode, from: &str, id: &str) {
        let rows = store.instances.iter();
        let at = rows.take_while(|row| row.settings_id != id).count() + 1;
        let target = json!({"_type": "Ref", "settingsId": id, "instanceIndex": at});
        set(store, from, "Value", target);
    }

    fn referred(store: &mut SettingsBytecode, from: &str, key: &str) -> Value {
        row_of(store, from).properties["Value"][key].clone()
    }

    #[test]
    fn what_goes_back_into_a_store_has_its_place_values_and_references() {
        let (folder, value) = ("Folder", "ObjectValue");
        let mut was = rows_of(&[
            ("root", "ReplicatedStorage", "ReplicatedStorage", None),
            ("box", "Box", folder, Some(0)),
            ("tool", "Tool", value, Some(1)),
            ("price", "Price", value, Some(2)),
            ("kept", "Kept", value, Some(0)),
            ("pointer", "Pointer", value, Some(0)),
            ("other", "Other", value, Some(0)),
        ]);
        refer(&mut was, "price", "box");
        refer(&mut was, "pointer", "tool");
        refer(&mut was, "other", "box");
        set(&mut was, "kept", "Level", json!(1));
        row_of(&mut was, "kept")
            .attributes
            .insert("Mark".into(), json!(1));
        let mut now = rows_of(&[
            ("root", "ReplicatedStorage", "ReplicatedStorage", None),
            ("new", "New", folder, Some(0)),
            ("pointer", "Pointer", value, Some(0)),
            ("other", "Other", value, Some(0)),
            ("box", "Box", folder, Some(1)),
            ("kept", "Kept", value, Some(4)),
        ]);
        set(&mut now, "kept", "Level", json!(2));
        refer(&mut now, "other", "new");
        let ids = ["tool", "price", "kept"].map(str::to_string).into();
        put_back(&was, &mut now, &ids);
        let places = now.instances.iter();
        let places = places.map(|row| {
            let above = row.parent_index.map(|row| &*now.instances[row].name);
            (&*row.name, above.unwrap_or_default())
        });
        let wanted = [
            ("ReplicatedStorage", ""),
            ("New", "ReplicatedStorage"),
            ("Pointer", "ReplicatedStorage"),
            ("Other", "ReplicatedStorage"),
            ("Box", "New"),
            ("Kept", "Box"),
            ("Tool", "Box"),
            ("Price", "Tool"),
        ];
        assert_eq!(places.collect::<Vec<_>>(), wanted);
        let kept = row_of(&mut now, "kept");
        assert_eq!(kept.properties["Level"], json!(1));
        assert_eq!(kept.attributes.get("Mark"), Some(&json!(1)));
        // The one that never left keeps what it refers to now.
        let to = ["price", "pointer", "other"];
        let to = to.map(|from| referred(&mut now, from, "instanceIndex"));
        assert_eq!(to, [json!(5), json!(7), json!(2)]);
    }

    #[test]
    fn what_moved_since_a_save_has_the_values_that_only_studio_changed() -> Result<()> {
        let services = ["ReplicatedStorage", "ServerStorage", "Workspace"];
        let [from, into, beside] =
            services.map(|service| PathBuf::from(format!("instances/{service}.renium")));
        let store = |service: &str, values: Option<[i32; 3]>| {
            let value = "ObjectValue";
            let mut rows = vec![
                ("root", service, service, None),
                ("other", "Other", value, Some(0)),
            ];
            rows.extend(values.map(|_| ("tool", "Tool", value, Some(0))));
            let mut store = rows_of(&rows);
            let [own, kept, target] = values.unwrap_or_default();
            set(&mut store, "other", "Own", json!(own));
            if values.is_some() {
                for (name, value) in [("Own", own), ("Kept", kept)] {
                    set(&mut store, "tool", name, json!(value));
                    let tool = row_of(&mut store, "tool");
                    tool.attributes.insert(name.into(), json!(value));
                }
                let target = json!({"_type": "Ref", "settingsId": format!("{target}")});
                set(&mut store, "tool", "Value", target);
            }
            encode_settings_bytecode(&store)
        };
        let root = crate::tests::support::project_dir("open-place-moved");
        let mut last = SyncedFiles {
            path: pull_state_path(&root, "pair"),
            ..Default::default()
        };
        let mut synced = PathMap::new();
        for (path, service) in [(&into, services[1]), (&beside, services[2])] {
            let digest = last.keep(path, &store(service, Some([1, 5, 1]))?)?;
            synced.insert(path.clone(), digest);
        }
        last.hashes = Arc::new(synced);
        last.copy_to(&last.path)?;
        let mut changed = Digests::new();
        for (path, service, values) in [
            (&into, services[1], [2, 5, 2]),
            (&beside, services[2], [3, 5, 3]),
        ] {
            let digest = last.keep(path, &store(service, Some(values))?)?;
            changed.insert(path.clone(), Some(digest));
        }
        let was = FileBytes::from(store(services[0], Some([1, 0, 1]))?);
        let now = FileBytes::from(store(services[0], None)?);
        changed.insert(from.clone(), Some(last.keep(&from, &now)?));
        let gone = HashSet::from(["tool".to_string()]);
        // Only where the sync compared both sides, a value is Studio's own.
        for (compared, own) in [(vec![from.clone(), into.clone()], 2), (vec![from], 1)] {
            let sides = [was.clone(), now.clone()];
            let held = with_moved(sides, &gone, (&last, &changed), &compared)?;
            let mut held = decode_settings_bytecode(&held)?;
            let tool = row_of(&mut held, "tool");
            for values in [&tool.properties, &tool.attributes] {
                assert_eq!([&values["Own"], &values["Kept"]], [&json!(own), &json!(0)]);
            }
            assert_eq!(referred(&mut held, "tool", "settingsId"), json!("1"));
            assert_eq!(row_of(&mut held, "other").properties["Own"], json!(0));
        }
        Ok(())
    }

    #[test]
    fn what_a_place_file_has_under_an_id_of_another_instance_gets_its_own() -> Result<()> {
        let root = ("1", "ServerStorage", "ServerStorage", None);
        let (folder, value) = ("Folder", "ObjectValue");
        let known = rows_of(&[
            root,
            ("2", "Renamed", folder, Some(0)),
            ("3", "Kept", folder, Some(0)),
            ("4", "Gone", folder, Some(0)),
            ("5", "ToOld", value, Some(0)),
            ("6", "ToNew", value, Some(0)),
            ("8", "ToPart", value, Some(0)),
        ]);
        let mut place = rows_of(&[
            root,
            ("2", "Old", folder, Some(0)),
            ("7", "Part", "Part", Some(0)),
            ("4", "Deleted", folder, Some(0)),
            ("5", "ToOld", value, Some(0)),
            ("6", "ToNew", value, Some(0)),
            ("8", "ToPart", value, Some(0)),
        ]);
        refer(&mut place, "5", "2");
        refer(&mut place, "6", "4");
        refer(&mut place, "8", "7");
        let place = encode_settings_bytecode(&place)?;
        let now = ["1", "2", "7", "5", "6", "8"].map(str::to_string).into();
        let mut opened = as_opened(&known, (&place, &now), Assumed::All)?.unwrap();
        let id = |name: &str| {
            let mut rows = opened.instances.iter();
            let row = rows.find(|row| row.name == name);
            row.unwrap().settings_id.clone()
        };
        let (part, deleted) = (id("Part"), id("Deleted"));
        assert_eq!(id("Old"), "2");
        for new in [&part, &deleted] {
            assert!(new.starts_with(OPENED_ID), "{new}");
        }
        assert_eq!(referred(&mut opened, "5", "settingsId"), json!("2"));
        assert_eq!(referred(&mut opened, "6", "settingsId"), json!(deleted));
        assert_eq!(referred(&mut opened, "8", "settingsId"), json!(part));
        Ok(())
    }

    #[test]
    fn what_a_place_file_has_in_another_service_is_known_by_its_unique_id() {
        let (here, there) = ("ReplicatedStorage", "ServerStorage");
        let (folder, value) = ("Folder", "ObjectValue");
        let store = |service, below: &[(&str, &str)]| {
            let mut rows = vec![("root", service, service, None)];
            rows.extend(below.iter().map(|(id, _)| (*id, *id, folder, Some(0))));
            rows.push(("pointer", "Pointer", value, Some(0)));
            let mut store = rows_of(&rows);
            for (id, unique) in below {
                let unique = json!({"_type": "UniqueId", "value": unique});
                set(&mut store, id, "UniqueId", unique);
            }
            store
        };
        let known = [("moved", "a"), ("stays", "b"), ("went", "c")];
        let left = store(here, &known[1..2]);
        let mut came = store(
            there,
            &[("opened:0", "a"), ("opened:1", "b"), ("named", "c")],
        );
        refer(&mut came, "pointer", "opened:0");
        let paths = [here, there].map(|service| format!("instances/{service}.renium"));
        let mut stores = PathMap::new();
        stores.insert(PathBuf::from(&paths[0]), (store(here, &known), left));
        stores.insert(PathBuf::from(&paths[1]), (store(there, &[]), came));
        name_moved(&mut stores, &[]);
        let (_, came) = stores.get_mut(Path::new(&paths[1])).unwrap();
        let ids = came.instances.iter().map(|row| &*row.settings_id);
        let ids = ids.collect::<Vec<_>>();
        assert_eq!(ids, ["root", "moved", "opened:1", "named", "pointer"]);
        assert_eq!(referred(came, "pointer", "settingsId"), json!("moved"));
    }

    #[test]
    fn a_reference_of_a_place_file_into_another_service_gets_the_id_known_there() -> Result<()> {
        let root = crate::tests::support::project_dir("open-place-targets");
        let services = ["ReplicatedStorage", "ServerStorage", "Workspace"];
        let paths = services.map(|service| PathBuf::from(format!("instances/{service}.renium")));
        let (folder, value) = ("Folder", "ObjectValue");
        let store = |service| {
            rows_of(&[
                ("root", service, service, None),
                ("other", "Other", folder, Some(0)),
                (&*format!("{service}-tool"), "Tool", folder, Some(0)),
            ])
        };
        let pointers = [
            ("held", services[1], None),
            ("opened", services[2], None),
            ("named", services[1], Some("already")),
            ("own", services[0], None),
        ];
        let mut first = store(services[0]);
        for (id, service, named) in pointers {
            let mut target = json!({
                "_type": "Ref", "pathSegments": [service, "Tool"], "pathOrdinals": [1, 1],
            });
            if let Some(named) = named {
                target["settingsId"] = json!(named);
            }
            let pointer = rows_of(&[(id, id, value, Some(0))]);
            first.instances.extend(pointer.instances);
            set(&mut first, id, "Value", target);
        }
        let mut held = SyncedFiles {
            path: pull_state_path(&root, "pair"),
            ..Default::default()
        };
        let kept = held.keep(&paths[1], &encode_settings_bytecode(&store(services[1]))?)?;
        let script = PathBuf::from("src/ServerStorage/Main.luau");
        let hashes = [(paths[1].clone(), kept), (script, String::new())];
        held.hashes = Arc::new(hashes.into());
        let mut opened = PathMap::new();
        opened.insert(paths[0].clone(), (store(services[0]), first));
        opened.insert(paths[2].clone(), (store(services[2]), store(services[2])));
        name_targets(&root, &mut opened, &held)?;
        let (_, first) = opened.get_mut(&paths[0]).unwrap();
        let ids = pointers.map(|(id, ..)| referred(first, id, "settingsId"));
        let wanted = [
            json!("ServerStorage-tool"),
            json!("Workspace-tool"),
            json!("already"),
            Value::Null,
        ];
        assert_eq!(ids, wanted);
        Ok(())
    }

    /// The files have neither store any more, which an import would go by, and
    /// the last sync had the reference empty.
    #[test]
    fn what_is_read_out_of_a_place_file_is_written_as_the_last_sync_has_it() -> Result<()> {
        use rbx_dom_weak::{InstanceBuilder, WeakDom};
        let root = crate::tests::support::project_dir("open-place-read");
        let [here, there] = ["ServerStorage", "ReplicatedStorage"];
        let [own, other] = [here, there].map(|it| PathBuf::from(format!("instances/{it}.renium")));
        let mut known = rows_of(&[
            ("root", here, here, None),
            ("lamp", "Lamp", "Part", Some(0)),
            ("refer", "Refer", "ObjectValue", Some(0)),
        ]);
        set(&mut known, "lamp", "Transparency", json!(0.1));
        let beside = rows_of(&[
            ("root2", there, there, None),
            ("tool", "Tool", "Folder", Some(0)),
        ]);
        let mut held = SyncedFiles {
            path: pull_state_path(&root, "pair"),
            ..Default::default()
        };
        fs::create_dir_all(root.join("src"))?;
        let mut hashes = PathMap::new();
        for (path, store) in [(&own, &known), (&other, &beside)] {
            let store = encode_settings_bytecode(store)?;
            hashes.insert(path.clone(), held.keep(path, &store)?);
        }
        held.hashes = Arc::new(hashes);

        let tool = InstanceBuilder::new("Folder").with_name("Tool");
        let value = rbx_dom_weak::types::Variant::Ref(tool.referent());
        let lamp = InstanceBuilder::new("Part").with_name("Lamp");
        let lamp = lamp.with_property("Transparency", 0.1_f32);
        let refer = InstanceBuilder::new("ObjectValue").with_name("Refer");
        let refer = refer.with_property("Value", value);
        let services = [
            InstanceBuilder::new(here).with_children([lamp, refer]),
            InstanceBuilder::new(there).with_child(tool),
        ];
        let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_children(services));
        let place = root.join("place.rbxl");
        rbx_binary::to_writer(fs::File::create(&place)?, &dom, dom.root().children())?;
        let state = PlaceState::of(&root, place.to_str())?.context("no place")?;
        let assumed = [(own.clone(), Assumed::All)].into();
        let rest = (&assumed, &BTreeSet::new(), &PathMap::new());
        let (read, _) = state.read(&context_at(&root), (&held, None), rest)?;
        let store = held.kept_as(&own, &read[&own]).context("no store")?;
        let mut store = decode_settings_bytecode(&store)?;
        let lamp = &row_of(&mut store, "lamp").properties["Transparency"];
        assert_eq!(lamp, &json!(0.1));
        assert_eq!(referred(&mut store, "refer", "settingsId"), json!("tool"));
        Ok(())
    }

    /// A store of a service with these below it: the id, which is the name too,
    /// the parent and a value.
    fn store_of(below: &[(&str, usize, &str)]) -> SettingsBytecode {
        let new = |id: &str, class: &str, parent| {
            SettingsBytecodeInstance::new(id.into(), id.into(), class.into(), parent)
        };
        let below = below.iter().map(|(id, parent, value)| {
            let mut row = new(id, "Folder", Some(*parent));
            row.attributes.insert("Kind".into(), json!(value));
            row
        });
        SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: std::iter::once(new("service", "ServerStorage", None))
                .chain(below)
                .collect(),
        }
    }

    #[test]
    fn what_moved_since_the_save_is_put_back_where_it_was() {
        let was = store_of(&[("Other", 0, "was"), ("Shop", 1, "was"), ("Door", 2, "was")]);
        let mut now = store_of(&[("New", 0, "now"), ("Door", 0, "now"), ("Other", 0, "now")]);
        put_back(&was, &mut now, &["Shop", "Door"].map(str::to_string).into());
        let rows = (now.instances.iter())
            .map(|row| {
                (
                    row.settings_id.as_str(),
                    row.parent_index,
                    row.attributes.get("Kind"),
                )
            })
            .collect::<Vec<_>>();
        let [is_was, is_now] = [json!("was"), json!("now")];
        let wanted = [
            ("service", None, None),
            ("New", Some(0), Some(&is_now)),
            // It is there, so it stays and gets its values.
            ("Door", Some(0), Some(&is_was)),
            ("Other", Some(0), Some(&is_now)),
            ("Shop", Some(3), Some(&is_was)),
        ];
        assert_eq!(rows, wanted);

        let mut now = store_of(&[("New", 0, "now"), ("Other", 0, "now")]);
        put_back(&was, &mut now, &["Shop", "Door"].map(str::to_string).into());
        let parents = now.instances.iter().map(|row| row.parent_index);
        assert_eq!(
            parents.collect::<Vec<_>>(),
            [None, Some(0), Some(0), Some(2), Some(3)],
            "one inside another that went with it"
        );
    }

    #[test]
    fn what_another_store_has_is_taken_from_studio() -> Result<()> {
        let root = crate::tests::support::project_dir("taken-beside");
        let _cleanup = OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        let files = SyncedFiles {
            path: pull_state_path(&root, "pair"),
            ..Default::default()
        };
        let path = |name: &str| PathBuf::from(format!("instances/{name}.renium"));
        let keep = |name: &str, rows: &[(&str, usize, &str)]| -> Result<_> {
            let path = path(name);
            let digest = files.keep(&path, &encode_settings_bytecode(&store_of(rows))?)?;
            Ok((path, digest))
        };
        let own = keep("Lighting", &[("Shop", 0, ""), ("Door", 0, "")])?;
        let first = keep("ReplicatedStorage", &[("Shop", 0, ""), ("Else", 0, "")])?;
        let second = keep("ServerStorage", &[("Door", 0, "")])?;
        let broken = PathBuf::from("instances/Workspace.renium");
        let broken = (broken.clone(), files.keep(&broken, b"no store".to_vec())?);
        let script = PathBuf::from("src/ReplicatedStorage/Shop.luau");
        let script = (script.clone(), files.keep(&script, b"return 1".to_vec())?);
        let taken = |ids: &[&str], held: &[&(PathBuf, String)], changed: &[&(PathBuf, String)]| {
            let held = SyncedFiles {
                path: files.path.clone(),
                hashes: Arc::new(held.iter().map(|entry| (*entry).clone()).collect()),
                ..Default::default()
            };
            let changed = changed
                .iter()
                .map(|(path, digest)| (path.clone(), Some(digest.clone())));
            let ids = ids.iter().map(ToString::to_string).collect();
            let found = taken_beside(&own.0, &ids, (&held, &files, &changed.collect()))?;
            let mut found = found.into_iter().collect::<Vec<_>>();
            found.sort();
            Ok::<_, anyhow::Error>(found)
        };
        assert_eq!(
            taken(&["Shop", "Door"], &[&own, &script, &first], &[])?,
            ["Shop"]
        );
        let both = taken(&["Shop", "Door"], &[&own, &first], &[&second])?;
        assert_eq!(both, ["Door", "Shop"]);
        // What comes after all are found is not read.
        assert!(taken(&["Shop"], &[&first, &broken], &[]).is_ok());
        assert!(taken(&["Shop", "Door"], &[&first, &broken], &[]).is_err());
        Ok(())
    }

    #[test]
    fn a_sync_learns_what_moved_out_of_a_store_since_the_save() -> Result<()> {
        let root = crate::tests::support::project_dir("learn-moved");
        let _cleanup = OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        let place = root.join("place.rbxl");
        fs::write(&place, "saved")?;
        fs::create_dir_all(root.join("instances"))?;
        let [from, to] = ["ReplicatedStorage", "ServerStorage"]
            .map(|name| PathBuf::from(format!("instances/{name}.renium")));
        let bytes = |rows: &[(&str, usize, &str)]| encode_settings_bytecode(&store_of(rows));
        let synced = |entries: Vec<(&PathBuf, Vec<u8>)>| -> Result<SyncedFiles> {
            let mut files = SyncedFiles {
                path: pull_state_path(&root, "pair"),
                ..Default::default()
            };
            let entries = entries
                .into_iter()
                .map(|(path, bytes)| Ok((path.clone(), files.keep(path, bytes)?)));
            files.hashes = Arc::new(entries.collect::<Result<_>>()?);
            Ok(files)
        };
        // The files moved it, and Studio had changed it there since the last sync.
        fs::write(root.join(&from), bytes(&[])?)?;
        fs::write(root.join(&to), bytes(&[("Shop", 0, "synced")])?)?;
        synced(vec![
            (&from, bytes(&[])?),
            (&to, bytes(&[("Shop", 0, "synced")])?),
        ])?
        .copy_to(&pull_state_path(&root, "pair"))?;
        let studio = synced(vec![
            (&from, bytes(&[])?),
            (&to, bytes(&[("Shop", 0, "studio")])?),
        ])?;

        for (replaced, assumed, stores, kind, left) in [
            (false, None, 2, "saved", true),
            (false, Some(Assumed::Some), 2, "saved", true),
            (false, Some(Assumed::All), 2, "saved", false),
            (true, None, 2, "studio", false),
            // What left the store before is found in the other one later.
            (false, None, 1, "saved", true),
            (false, Some(Assumed::All), 1, "saved", false),
        ] {
            let held = synced(vec![(&from, bytes(&[("Shop", 0, "saved")])?)])?;
            let state = PlaceState::of(&root, place.to_str())?.unwrap();
            held.copy_to(&state.held)?;
            let before = OpenPlace {
                left: if left || stores == 1 {
                    ["Shop".to_string()].into()
                } else {
                    BTreeSet::new()
                },
                ..Default::default()
            };
            state.write(&before)?;
            let state = PlaceState::of(&root, place.to_str())?.unwrap();
            let changed = [&to, &from].into_iter().take(stores);
            let changed = changed.map(|path| (path.clone(), studio.hashes.get(path).cloned()));
            state.learn(
                &studio,
                changed.collect(),
                (vec![to.clone()], replaced),
                || assumed,
            )?;
            let state = PlaceState::of(&root, place.to_str())?.unwrap();
            let held = state.held()?.kept(&from).map(SnapshotEntry::file);
            let held = settings_document(held.as_ref())?;
            let shop = held.instances.iter().find(|row| row.settings_id == "Shop");
            let said = format!("{replaced} {assumed:?} {stores}");
            assert_eq!(shop.unwrap().attributes["Kind"], kind, "{said}");
            let known = state.known.as_ref().unwrap();
            assert_eq!(!known.left.is_empty(), left, "{said}");

            let mut open = known.clone();
            open.left = ["Shop".to_string()].into();
            state.saved(&mut open, None)?;
            assert!(open.left.is_empty() && open.saved.is_empty() && open.elsewhere.is_empty());
        }
        Ok(())
    }
}
