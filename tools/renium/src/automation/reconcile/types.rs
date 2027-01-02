use super::file_edits::held_at_last_sync;
use super::merge::{paths_as_held, script_paths_of, scripts_document};
use super::unlike_rows::under_ids_of;
use super::*;
use crate::settings::bytecode::blocks::same_structure_frame;
use crate::settings::equivalence::a_pull_changes;
use crate::snapshot::export::{SettledFiles, is_store_path};

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum SnapshotEntry {
    Directory,
    File(FileBytes),
    Symlink { target: PathBuf, directory: bool },
}

impl SnapshotEntry {
    pub(crate) fn file(bytes: impl Into<FileBytes>) -> Self {
        Self::File(bytes.into())
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct ProjectSnapshot {
    pub(crate) entries: PathMap<SnapshotEntry>,
}

/// What a project holds at some paths, or nothing there.
pub(crate) type HeldEntries = PathMap<Option<SnapshotEntry>>;

impl ProjectSnapshot {
    /// The paths where this and `other` do not hold the same, in order.
    pub(crate) fn unlike<'a>(&'a self, other: &'a Self) -> impl Iterator<Item = &'a PathBuf> {
        self.entries.unlike(&other.entries)
    }

    /// The stores that this and `other` both have but do not hold the same, with
    /// what either holds.
    pub(crate) fn unlike_stores<'a>(
        &'a self,
        other: &'a Self,
    ) -> Vec<(&'a PathBuf, [&'a FileBytes; 2])> {
        let stores =
            (self.entries.beside(&other.entries)).filter_map(|(path, sides)| match sides {
                [
                    Some(SnapshotEntry::File(ours)),
                    Some(SnapshotEntry::File(its)),
                ] if is_store_path(path) && ours != its => Some((path, [ours, its])),
                _ => None,
            });
        stores.collect()
    }

    /// Holds `entries` at their paths, which hold what stood there after.
    pub(crate) fn exchange(&mut self, entries: &mut HeldEntries) {
        for (path, entry) in entries {
            *entry = match entry.take() {
                Some(entry) => self.entries.insert(path.clone(), entry),
                None => self.entries.remove(path),
            };
        }
    }

    pub(super) fn without(mut self, paths: &[PathBuf]) -> Self {
        for path in paths {
            self.entries.remove(path);
        }
        self
    }
}

/// Paths inside any of a set of scopes, which are in order and none below
/// another, so a path can only be in the last one that does not come after it.
pub(crate) struct ScopeSet(Vec<PathBuf>);

impl ScopeSet {
    pub(crate) fn new<'a>(scopes: impl IntoIterator<Item = &'a PathBuf>) -> Self {
        let mut scopes = scopes.into_iter().cloned().collect::<Vec<_>>();
        scopes.sort_unstable_by(|left, right| in_order(left, right));
        scopes.dedup_by(|path, scope| path.starts_with(scope));
        Self(scopes)
    }

    pub(crate) fn contains(&self, path: &Path) -> bool {
        let after = (self.0).partition_point(|scope| in_order(scope, path).is_le());
        (self.0[..after].last()).is_some_and(|scope| path.starts_with(scope))
    }
}

/// How long a baseline lasts unused. Its proof does not age; the limit only
/// ends the tracking Studio keeps for a daemon that may have gone, up to the
/// first change made there, and each use renews it.
pub(crate) const BASELINE_IDLE: Duration = Duration::from_secs(12 * 60 * 60);

/// The native attribute observer a proof stands on, which ends with its holder.
pub(crate) type NativeRelay = crate::studio::native::serializer::AttributeGuard;

/// The observer of a live session while it syncs: a baseline that the sync
/// drops, as one that fails does, would end it, and nothing else gives the
/// session's next pulls a proof.
pub(crate) struct LiveRelay<'a> {
    bridge: &'a BridgeServer,
    runtime: &'a str,
    relay: Option<NativeRelay>,
}

impl<'a> LiveRelay<'a> {
    pub(crate) fn hold(bridge: &'a BridgeServer, runtime: &'a str) -> Self {
        let relay = of_held(bridge, runtime, |held| held.relay.take()).flatten();
        Self {
            bridge,
            runtime,
            relay,
        }
    }
}

impl Drop for LiveRelay<'_> {
    fn drop(&mut self) {
        let Self {
            bridge, runtime, ..
        } = *self;
        if self.relay.is_some() {
            of_held(bridge, runtime, |held| held.relay = self.relay.take());
        }
        if let Some(relay) = self.relay.take() {
            (bridge.live_attribute_relays.lock_recover()).insert(runtime.into(), relay);
        }
    }
}

/// What `of` says of the runtime's baseline, whose files may yet follow.
fn of_held<T>(
    bridge: &BridgeServer,
    runtime: &str,
    of: impl FnOnce(&mut VerifiedFullPush) -> T,
) -> Option<T> {
    if let Some(held) = bridge.verified_full_pushes.lock_recover().get_mut(runtime) {
        return Some(of(held));
    }
    let key = (std::ptr::from_ref(bridge) as usize, runtime.to_string());
    let mut pending = PENDING_TARGETED_BASELINES.lock_recover();
    pending.get_mut(&key).map(|pending| of(&mut pending.held))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StructuralPathChange {
    WholeService,
    Children {
        parent: Vec<String>,
        child_names: Option<BTreeSet<String>>,
    },
}

impl StructuralPathChange {
    fn whole() -> Vec<Self> {
        vec![Self::WholeService]
    }

    pub(crate) fn matches_ref_path(&self, service: &str, segments: &[String]) -> bool {
        if segments.first().map(String::as_str) != Some(service) {
            return false;
        }
        match self {
            Self::WholeService => true,
            Self::Children {
                parent,
                child_names,
            } => {
                segments.len() > parent.len()
                    && segments.starts_with(parent)
                    && (child_names.as_ref())
                        .is_none_or(|names| names.contains(&segments[parent.len()]))
            }
        }
    }

    fn append_needles(&self, service: &str, needles: &mut Vec<Vec<String>>) {
        match self {
            Self::Children {
                parent,
                child_names: Some(names),
            } if !parent.is_empty() && !names.is_empty() && names.len() <= 64 => {
                let below = |name| [parent.as_slice(), std::slice::from_ref(name)].concat();
                needles.extend(names.iter().map(below));
            }
            Self::Children { parent, .. } if !parent.is_empty() => needles.push(parent.clone()),
            _ => needles.push(vec![service.to_string()]),
        }
    }
}

pub(crate) type StructuralChanges = BTreeMap<String, Vec<StructuralPathChange>>;

/// What the last pull left, for a pull after the pushes that followed it: the
/// plugin says what moved in Studio since.
pub(crate) struct Pulled {
    /// Studio's proof of then, which every lease since had the plugin keep.
    pub(crate) proof: Value,
    pub(crate) sourcemap: Box<SourcemapState>,
    /// What the files held then wherever they hold another now.
    pub(crate) files: HeldEntries,
    /// Whether it is a push's capture of all that Studio holds, which stands
    /// for a pull: `files` then hold Studio's changes that the push left alone
    /// too, and the sourcemap is not known.
    pub(crate) captured: bool,
    /// What it held back of Studio: nothing where only later syncs did.
    pub(crate) held_back: Option<HeldAtPull>,
    /// Whether the pushes since left the files as another pull would.
    pub(crate) exact: bool,
}

/// What the switches of Studio's panel held back at a pull, and what Studio
/// held then at the files that tell of it.
#[derive(Clone)]
pub(crate) struct HeldAtPull {
    pub(crate) switches: HeldBack,
    pub(crate) studio: HeldEntries,
}

impl HeldAtPull {
    /// Whether Studio is known to hold the store at `path` as `now`.
    fn is_there(&self, path: &Path, now: &FileBytes) -> bool {
        let Some(Some(SnapshotEntry::File(there))) = self.studio.get(path) else {
            return false;
        };
        there == now
            || crate::settings::bytecode::blocks::values_unlike(there, now)
                .is_ok_and(|unlike| unlike.is_some_and(|rows| rows.is_empty()))
    }
}

impl Pulled {
    /// What a push captured of all that `studio` holds, before it sent the
    /// `files`. Its proof is that of the baseline it first goes into.
    pub(super) fn captured(studio: &ProjectSnapshot, files: &ProjectSnapshot) -> Self {
        let captured = Self {
            proof: Value::Null,
            sourcemap: Box::default(),
            files: HeldEntries::new(),
            captured: true,
            held_back: None,
            exact: false,
        };
        captured.follow(studio, files)
    }

    /// Its proof and sourcemap alone.
    pub(super) fn without_files(&self) -> Self {
        Self {
            proof: self.proof.clone(),
            sourcemap: self.sourcemap.clone(),
            files: HeldEntries::new(),
            captured: self.captured,
            held_back: None,
            exact: self.exact,
        }
    }

    /// The sourcemap to go by for whether a push leaves the files as another
    /// pull would, where this one held something back.
    pub(super) fn sourcemap_beside(&self) -> Option<Box<SourcemapState>> {
        (self.exact && self.held_back.is_some()).then(|| self.sourcemap.clone())
    }

    /// Follows the files, which held `before`, to what they hold `now`.
    pub(crate) fn follow(mut self, before: &ProjectSnapshot, now: &ProjectSnapshot) -> Self {
        for path in before.unlike(now) {
            let was = || before.entries.get(path).cloned();
            self.files.or_insert_with(path.clone(), was);
        }
        (self.files).retain(|path, was| was.as_ref() != now.entries.get(path));
        self.exact = false;
        self
    }

    /// Follows the files from what they held `before`, wherever that was
    /// another, to what they hold `now`.
    pub(super) fn follow_from(mut self, before: &HeldEntries, now: &ProjectSnapshot) -> Self {
        for (path, was) in before {
            if was.as_ref() != now.entries.get(path) {
                self.files.or_insert_with(path.clone(), || was.clone());
            }
        }
        (self.files).retain(|path, was| was.as_ref() != now.entries.get(path));
        self.exact = false;
        self
    }

    /// Follows the files, which held `before`, to what a push `wrote` into them
    /// itself.
    pub(super) fn follow_written(
        mut self,
        before: &ProjectSnapshot,
        wrote: &ProjectSnapshot,
    ) -> Self {
        for (path, now) in &wrote.entries {
            let was = || before.entries.get(path).cloned();
            self.files.or_insert_with(path.clone(), was);
            if (self.files.get(path)).is_some_and(|was| was.as_ref() == Some(now)) {
                self.files.remove(path);
            }
            self.exact = false;
        }
        self
    }

    /// Leaves out what a pull of what Studio holds would leave as the project
    /// `now` has it: a place opened again gives its instances other ids and
    /// spells some values otherwise, a script may end its lines otherwise, and
    /// what a folder holds has paths of its own.
    pub(super) fn leave_alike(&mut self, now: &ProjectSnapshot) {
        let holds_nothing = |entry: Option<&SnapshotEntry>| {
            entry.is_none_or(|entry| *entry == SnapshotEntry::Directory)
        };
        let alike = (self.files.par_iter())
            .filter(|(path, was)| {
                let sides = [was.as_ref(), now.entries.get(*path)];
                if sides.iter().all(|side| holds_nothing(*side))
                    || is_source_path(path) && entries_equivalent(path, sides[0], sides[1])
                {
                    return true;
                }
                let target = crate::project::storage::store_target(path);
                let (
                    Some(SnapshotEntry::File(was)),
                    Some(SnapshotEntry::File(now)),
                    Some([service, ..]),
                    true,
                ) = (
                    was,
                    now.entries.get(*path),
                    target.as_deref(),
                    is_store_path(path),
                )
                else {
                    return false;
                };
                match a_pull_changes(service, now, was) {
                    Ok(None) => true,
                    Ok(Some(what)) => {
                        log_global(
                            5,
                            format_args!(
                                "[renium] baseline: Studio had {what} in {}",
                                path.display()
                            ),
                        );
                        false
                    }
                    Err(_) => false,
                }
            })
            .map(|(path, _)| path.clone())
            .collect::<HashSet<_>>();
        self.files.retain(|path, _| !alike.contains(path));
    }

    /// Follows the files of a baseline to what they hold `now`, given what
    /// Studio holds with what the baseline held where Studio `moved` since,
    /// and what it left alone.
    pub(super) fn follow_captured(
        self,
        (studio, moved): (&mut ProjectSnapshot, &mut HeldEntries),
        mut left: Option<&mut LeftAlone>,
        now: &ProjectSnapshot,
    ) -> Self {
        studio.exchange(moved);
        if let Some(left) = &mut left {
            studio.exchange(&mut left.files);
        }
        let followed = self.follow(studio, now);
        if let Some(left) = left {
            studio.exchange(&mut left.files);
        }
        studio.exchange(moved);
        followed
    }
}

pub(crate) struct VerifiedFullPush {
    pub(crate) connections: Vec<usize>,
    pub(crate) input: Value,
    pub(crate) project: ProjectSnapshot,
    pub(crate) paths: Vec<PathBuf>,
    pub(crate) proof: Value,
    pub(crate) expires: Instant,
    /// Where the files are what a pull writes from Studio, the sourcemap as
    /// the last pull on them left it: a pull answered from the baseline
    /// writes the services it does not capture into the sourcemap as the
    /// file holds them. A whole push leaves the files only what a push
    /// sends: it sends no Game Settings and not the viewport's camera, so
    /// Studio may hold other values there, unless a settlement published
    /// them from its readback. A push of chosen paths keeps the sourcemap
    /// only where it changed script sources alone, each held by Studio with
    /// its file's final line break.
    pub(crate) sourcemap: Option<Box<SourcemapState>>,
    /// The pull before the pushes the files hold, where there were any.
    pub(crate) pulled: Option<Pulled>,
    pub(crate) left: LeftAlone,
    /// What a pull that wrote the files held back of Studio.
    pub(crate) held_back: Option<HeldAtPull>,
    pub(crate) relay: Option<NativeRelay>,
}

/// Studio's own changes that a push left alone, for the next push while
/// Studio holds the same.
#[derive(Clone, Default)]
pub(crate) struct LeftAlone {
    /// The files with these changes.
    pub(crate) changed: HashSet<PathBuf>,
    /// What the files held wherever Studio's copy is not the same to the byte.
    pub(crate) files: HeldEntries,
    /// What tells these changes (`own_changes`).
    pub(crate) told: PathMap<String>,
    /// Those of `changed` that Studio changed since they were told, or that
    /// nothing tells yet (`VerifiedFullPush::tell`).
    pub(crate) new: HashSet<PathBuf>,
    /// The order Studio has same-named siblings in of the stores whose copy has
    /// yet to stand so.
    pub(super) stands: KeptOrder,
    /// The stores of `changed` in the order by which the held script files are
    /// named, which has the siblings that Studio alone holds too.
    pub(super) named: studio_order::HeldNames,
    due: HashMap<PathBuf, Due>,
}

/// Edits of a store that Studio took and its held copy has yet to: they write
/// that copy once, when a request asks for it.
#[derive(Clone)]
struct Due {
    /// What the files held for the copy.
    since: FileBytes,
    /// The instances they changed.
    edited: AHashSet<String>,
    /// How Studio took them where they are one that moved some among siblings:
    /// where it puts them depends on what it has by then.
    moves: Option<Took>,
}

impl LeftAlone {
    pub(crate) fn of(
        files: &ProjectSnapshot,
        studio: &ProjectSnapshot,
        changed: HashSet<PathBuf>,
    ) -> Self {
        let paths = files
            .unlike(studio)
            .filter(|path| !derived_project_path(path));
        let files = paths
            .map(|path| (path.clone(), files.entries.get(path).cloned()))
            .collect();
        Self {
            changed,
            files,
            ..Default::default()
        }
    }

    /// `of` once a push left `merged` in Studio, which has it in `order`.
    pub(super) fn beside(
        files: &ProjectSnapshot,
        merged: &mut ProjectSnapshot,
        order: &studio_order::StudiosOrder,
        changed: HashSet<PathBuf>,
    ) -> Result<Self> {
        let stores = changed.iter().filter(|path| is_store_path(path));
        let named = stores.filter_map(|path| match merged.entries.get(path)? {
            SnapshotEntry::File(store) => Some((path.clone(), store.clone())),
            _ => None,
        });
        let named = named.collect();
        studio_order::stand_in_order(merged, order)?;
        Ok(Self {
            named,
            ..Self::of(files, merged, changed)
        })
    }

    /// With what Studio changed itself where it held `moved` before, whose ids
    /// its stores take: those `captured` whole, as one that single instances
    /// were read into has them. `None` where nothing pairs the instances of a
    /// store, or same-named ones changed their order, and where `moved` is not
    /// what the last sync has there, as `is_synced` says: the files may have
    /// taken from Studio since then.
    pub(super) fn since(
        mut self,
        moved: &HeldEntries,
        studio: &mut ProjectSnapshot,
        captured: impl Fn(&Path) -> bool,
        is_synced: impl Fn(&Path, Option<&SnapshotEntry>) -> bool,
    ) -> Result<Option<Self>> {
        for (path, was) in moved {
            if let (Some(SnapshotEntry::File(was)), Some(SnapshotEntry::File(now))) =
                (was, studio.entries.get_mut(path))
                && is_store_path(path)
                && !same_structure_frame(was, now)
            {
                if captured(path) {
                    let Some(paired) = under_ids_of(was, now)? else {
                        return Ok(None);
                    };
                    *now = paired.into();
                }
                if studio_order::moves_namesakes(was, now)? {
                    return Ok(None);
                }
            }
            let (was, now) = (was.as_ref(), studio.entries.get(path));
            if was == now {
                continue;
            }
            if !matches!(now.or(was), Some(SnapshotEntry::Directory)) {
                if !self.files.contains_key(path) && !is_synced(path, was) {
                    return Ok(None);
                }
                self.changed.insert(path.clone());
                self.new.insert(path.clone());
            }
            self.files.or_insert_with(path.clone(), || was.cloned());
        }
        Ok(Some(self))
    }

    /// `project` with what Studio holds of its own, where its files leave that
    /// alone: all that moved in them of those services since is the text of
    /// scripts that both hold and instances of a store beside Studio's changes.
    pub(super) fn taken_into(
        &self,
        context: &BoundContext,
        (project, studio): (&ProjectSnapshot, &ProjectSnapshot),
    ) -> Result<Option<ProjectSnapshot>> {
        let both = |path: &Path| [project, studio].map(|side| side.entries.get(path));
        let mut moved = unlike_paths(project, studio);
        let known = (self.files.keys()).filter(|path| !derived_project_path(path));
        moved.extend(known.filter(|path| both(path) != [None; 2]).cloned());
        moved.retain(|path| match (self.files.get(path), both(path)) {
            (Some(was), [now, _]) => was.as_ref() != now,
            (_, [Some(SnapshotEntry::File(_)), Some(SnapshotEntry::File(_))])
                if is_source_path(path) =>
            {
                false
            }
            (_, [now, held]) => now != held,
        });
        let (edited, moved) = (moved.into_iter())
            .partition::<HashSet<_>, _>(|path| self.changed.contains(path) && is_store_path(path));
        let services = services_for_snapshot_paths(context, &self.changed);
        let moved = services_for_snapshot_paths(context, &moved);
        if moved.iter().any(|service| services.contains(service)) {
            return Ok(None);
        }
        let mut taken = project.clone();
        for path in &self.changed {
            let [now, mut held] = both(path).map(|entry| entry.cloned());
            if edited.contains(path) {
                let (Some(Some(SnapshotEntry::File(was))), Some(SnapshotEntry::File(now))) =
                    (self.files.get(path), now)
                else {
                    return Ok(None);
                };
                let Some(SnapshotEntry::File(there)) = &held else {
                    return Ok(None);
                };
                let Some(after) = edits_beside_own_changes([was, &now, there])? else {
                    return Ok(None);
                };
                let after = SnapshotEntry::file(after);
                if !self.keep_their_files((project, studio), (path, &after))? {
                    return Ok(None);
                }
                held = Some(after);
            }
            match held {
                Some(held) => taken.entries.insert(path.clone(), held),
                None => taken.entries.remove(path),
            };
        }
        Ok(Some(taken))
    }

    /// Whether the scripts that Studio alone has stand in `store`, the one at
    /// `path` with the files' edits, where Studio has their files: one of these
    /// may move or rename what holds such a script.
    fn keep_their_files(
        &self,
        (project, studio): (&ProjectSnapshot, &ProjectSnapshot),
        (path, store): (&Path, &SnapshotEntry),
    ) -> Result<bool> {
        let folder = super::merge::script_folder_in_project(path)?;
        let own = (self.changed.iter())
            .filter(|path| is_source_path(path) && path.starts_with(&folder))
            .filter(|path| studio.entries.contains_key(*path))
            .filter(|path| !project.entries.contains_key(*path))
            .collect::<Vec<_>>();
        if own.is_empty() {
            return Ok(true);
        }
        let scripts = super::merge::scripts_document(Some(store))?;
        let files = super::merge::script_paths_of(&scripts, path)?;
        let files = files.into_values().collect::<HashSet<_>>();
        Ok((own.into_iter()).all(|path| {
            files.contains(path)
                || other_file_form(path).is_some_and(|other| files.contains(&other))
        }))
    }

    /// Whether Studio held at `path` the last sync, `files`, written another
    /// way or with changes of its own that a push left alone.
    pub(super) fn stood(&self, files: &SyncedFiles, path: &Path) -> bool {
        let was = self.files.get(path);
        was.is_some_and(|was| held_at_last_sync(files, path, was.as_ref()))
    }

    /// What Studio holds once it `took` what the files did since: they are
    /// `files` now, of which `stores` changed, and `studio` is what it held for
    /// the ones before. Its copies of these stores have that after `settle`.
    pub(super) fn follow(
        &mut self,
        studio: &ProjectSnapshot,
        (mut files, stores): (ProjectSnapshot, StoreSides),
        took: &Took,
    ) -> Result<ProjectSnapshot> {
        let mut apart = Vec::new();
        for (path, was) in &mut self.files {
            let now = files.entries.get(path).cloned();
            let mut held = studio.entries.get(path).cloned();
            match (&mut held, &*was, stores.get(path)) {
                _ if now == *was => {}
                (
                    Some(SnapshotEntry::File(held)),
                    Some(SnapshotEntry::File(was)),
                    Some([before, after]),
                ) => {
                    let edited = edited_between([before, after])?;
                    let mut due = self.due.remove(path).unwrap_or_else(|| Due {
                        since: was.clone(),
                        edited: AHashSet::new(),
                        moves: None,
                    });
                    let moves =
                        !took.jumps.is_empty() || moves_among_siblings([before, after], &edited)?;
                    let again = due.edited.intersection(&edited).cloned().collect();
                    if !due.edited.is_empty()
                        && (moves
                            || due.moves.is_some()
                            || !shows_all_edits(&due.since, [before, after], &again)?)
                    {
                        let took = due.moves.take().unwrap_or_default();
                        *held = studio_store_after(held, [&due.since, was], (path, &took))?.into();
                        due.since.clone_from(was);
                        due.edited.clear();
                    }
                    due.edited.extend(edited);
                    due.moves = moves.then(|| took.clone());
                    self.due.insert(path.clone(), due);
                }
                _ if self.changed.contains(path) => {
                    bail!("{}: Studio has changes of its own there", path.display())
                }
                _ => {
                    self.due.remove(path);
                    held.clone_from(&now);
                }
            }
            *was = now;
            match held {
                Some(held) => files.entries.insert(path.clone(), held),
                None => files.entries.remove(path),
            };
        }
        for path in stores.keys().filter(|path| !self.files.contains_key(*path)) {
            if let (Some(SnapshotEntry::File(was)), Some(SnapshotEntry::File(now))) =
                (studio.entries.get(path), files.entries.get(path))
                && let Some(stands) = studio_order::stood_behind([was, now], None, (path, took))?
            {
                let now = files
                    .entries
                    .insert(path.clone(), SnapshotEntry::file(stands));
                apart.push((path.clone(), now));
            }
        }
        self.files.extend(apart);
        self.keep_apart(&files);
        Ok(files)
    }

    /// Has `studio` take the edits its copies of stores lack, and their order.
    pub(super) fn settle(&mut self, studio: &mut ProjectSnapshot) -> Result<()> {
        let _span = crate::app::profile::span("held state: Studio's copies written");
        for (path, due) in std::mem::take(&mut self.due) {
            if let (Some(SnapshotEntry::File(held)), Some(Some(SnapshotEntry::File(now)))) =
                (studio.entries.get_mut(&path), self.files.get(&path))
            {
                let took = due.moves.unwrap_or_default();
                *held = studio_store_after(held, [&due.since, now], (&path, &took))?.into();
            }
        }
        let order = studio_order::stores_as_kept(studio, &std::mem::take(&mut self.stands))?;
        for (path, file) in studio_order::stand_in_order(studio, &order)? {
            self.files.or_insert(path, file);
        }
        self.keep_apart(studio);
        Ok(())
    }

    /// Forgets what `studio` holds as the files do.
    fn keep_apart(&mut self, studio: &ProjectSnapshot) {
        self.files.retain(|path, file| {
            self.due.contains_key(path) || file.as_ref() != studio.entries.get(path)
        });
        self.changed.retain(|path| self.files.contains_key(path));
        self.told.retain(|path, _| self.files.contains_key(path));
        self.named.retain(|path, _| self.files.contains_key(path));
        self.new.retain(|path| self.files.contains_key(path));
    }
}

impl VerifiedFullPush {
    pub(crate) fn expired(&self) -> bool {
        Instant::now() >= self.expires
    }

    /// The files `project` right after a push, before Studio's proof of them.
    pub(super) fn unproven(project: ProjectSnapshot, pulled: Option<Pulled>) -> Self {
        Self {
            connections: Vec::new(),
            input: Value::Null,
            project,
            paths: Vec::new(),
            proof: Value::Null,
            expires: Instant::now(),
            sourcemap: None,
            pulled,
            left: LeftAlone::default(),
            held_back: None,
            relay: None,
        }
    }

    /// Takes what the switches of Studio's panel hold back at the last pull,
    /// so that the files stand for Studio without it. These are the files of
    /// `project` then, and `left` has what Studio does in place of them. Where
    /// `told` tells some of these changes already it goes on to; the others
    /// are told once a push asks (`tell`).
    pub(super) fn hold_back(&mut self, held: HeldAtPull, mut told: PathMap<String>) {
        let HeldAtPull { switches, studio } = held;
        self.left = LeftAlone::default();
        self.held_back = None;
        let mut files = studio.clone();
        files.retain(|path, there| self.project.entries.get(path) != there.as_ref());
        if files.is_empty() {
            return;
        }
        self.project.exchange(&mut files);
        self.left.changed = files.keys().cloned().collect();
        told.retain(|path, _| files.contains_key(path));
        let untold = files.keys().filter(|path| !told.contains_key(*path));
        self.left.new = untold.cloned().collect();
        (self.left.files, self.left.told) = (files, told);
        if let (None, Some(pulled)) = (&self.sourcemap, &mut self.pulled) {
            let studio = HeldEntries::new();
            (pulled.held_back).get_or_insert(HeldAtPull { switches, studio });
        }
        self.held_back = Some(HeldAtPull { switches, studio });
    }

    /// Tells the changes of Studio's own that nothing told yet.
    pub(super) fn tell(&mut self) -> Result<()> {
        if self.left.new.is_empty() {
            return Ok(());
        }
        let _span = crate::app::profile::span("held state: what is held back described");
        self.left.settle(&mut self.project)?;
        let LeftAlone { files, new, .. } = &self.left;
        let told = own_changes::own_changes_beside(files, &self.project, new)?;
        self.left.told.extend(told);
        self.left.new.clear();
        Ok(())
    }

    /// What the switches held back at the pull that what Studio moved counts
    /// from.
    pub(super) fn held_at_pull(&self) -> Option<&HeldAtPull> {
        match (&self.sourcemap, &self.pulled) {
            (None, Some(pulled)) => pulled.held_back.as_ref(),
            _ => self.held_back.as_ref(),
        }
    }

    /// The same with what Studio holds now, while the `left` files are
    /// Studio's. Where these tell nothing of it that is what it held then.
    pub(super) fn held_since(&self) -> Option<HeldAtPull> {
        let mut held = self.held_at_pull()?.clone();
        for (path, now) in &self.left.files {
            held.studio.insert(path.clone(), now.clone());
        }
        Some(held)
    }

    /// Whether a pull takes other changes of Studio than the last one, now that
    /// `state` tells the switches of its panel.
    pub(super) fn switched(&self, state: &Value) -> bool {
        (self.held_at_pull()).is_some_and(|held| HeldBack::told(state) != Some(held.switches))
    }

    /// A baseline used again lasts as long as a new one.
    pub(crate) fn renew(&mut self) {
        self.expires = Instant::now() + BASELINE_IDLE;
    }

    /// With what Studio holds, and not only the files, as the edits since left
    /// it.
    pub(super) fn settled(mut self) -> Option<Self> {
        let settled = self.left.settle(&mut self.project);
        settled.map_err(|error| baseline_not_kept(&error)).ok()?;
        Some(self)
    }

    /// With what a push left alone as nothing but Studio's where a sync has
    /// taken it into the files since: files without it removed it.
    pub(super) fn beside_syncs(
        self,
        context: &BoundContext,
        bridge: &BridgeServer,
    ) -> Option<Self> {
        if self.left.changed.is_empty() {
            return Some(self);
        }
        let last = synced_files(context, bridge).ok()?;
        if (self.left.changed.iter()).all(|path| self.left.stood(&last, path)) {
            return Some(self);
        }
        Some(Self {
            left: LeftAlone::default(),
            held_back: None,
            pulled: None,
            sourcemap: None,
            ..self.settled()?
        })
    }

    /// Whether the files say nothing that a push would send: `held` tells
    /// whether they are a project, which is the one Studio holds, with what
    /// the push before left alone unless this one `replaces` it.
    pub(super) fn says_nothing_new(
        &mut self,
        replaces: bool,
        held: impl FnOnce(&ProjectSnapshot) -> Result<bool>,
    ) -> Result<bool> {
        if replaces {
            return held(&self.project);
        }
        self.exchange_left();
        let same = held(&self.project);
        self.exchange_left();
        same
    }

    /// Takes the pull the files go back to: this baseline itself where they
    /// are what a pull leaves.
    pub(super) fn take_pulled(&mut self) -> Option<Pulled> {
        let held_back = self.held_at_pull().cloned();
        let before = self.pulled.take();
        match &self.sourcemap {
            Some(sourcemap) => Some(Pulled {
                proof: self.proof.clone(),
                sourcemap: sourcemap.clone(),
                files: HeldEntries::new(),
                captured: false,
                held_back,
                exact: true,
            }),
            None => before,
        }
    }

    /// Has the files hold what Studio does at some paths where they stand for
    /// it, so that a push sends theirs.
    pub(super) fn give_studios(&mut self, mut studio: HeldEntries) {
        self.pulled = self.take_pulled();
        self.sourcemap = None;
        self.project.exchange(&mut studio);
        if let Some(pulled) = &mut self.pulled {
            studio.retain(|path, _| !self.left.files.contains_key(path));
            studio.append(&mut pulled.files);
            pulled.files = studio;
            pulled.exact = false;
        }
    }

    /// The proof of that pull.
    pub(super) fn pulled_proof(&self) -> Option<&Value> {
        let pulled = self.pulled.as_ref().map(|pulled| &pulled.proof);
        (self.sourcemap.as_ref().map(|_| &self.proof)).or(pulled)
    }

    /// Asks where Studio moved since then, with a proof of what it holds now.
    fn where_studio_moved(&self) -> Value {
        json!({"start": false, "capturePushProof": true, "scopeFrom": self.since()})
    }

    /// What tells Studio's own changes at the paths that hold `now` as they did,
    /// while the `left` files are Studio's: the files are as before at those that
    /// `stays` names.
    pub(super) fn told_still(
        &self,
        now: &HeldEntries,
        stays: impl Fn(&Path) -> bool,
    ) -> PathMap<String> {
        let mut told = self.left.told.clone();
        told.retain(|path, _| {
            stays(path)
                && !self.left.new.contains(path)
                && self
                    .left
                    .files
                    .get(path)
                    .is_some_and(|was| now.get(path) == Some(was))
        });
        told
    }

    /// The proof what Studio moved counts from: that of the pull, else its own.
    pub(super) fn since(&self) -> &Value {
        self.pulled_proof().unwrap_or(&self.proof)
    }

    /// What the files held then wherever pushes changed them since.
    pub(super) fn before_pushes(&self) -> Option<&HeldEntries> {
        let pulled = self.pulled.as_ref().filter(|_| self.sourcemap.is_none())?;
        Some(&pulled.files).filter(|files| !files.is_empty())
    }

    /// Where Studio moved since then as `scope` says, with the services whose
    /// files pushes changed, or why it cannot say.
    pub(super) fn moved(
        &self,
        context: &BoundContext,
        scope: ProofScope,
    ) -> Result<std::result::Result<StudioMoved, String>> {
        let mut moved = match StudioMoved::of(scope) {
            Ok(moved) => moved,
            Err(reason) => return Ok(Err(reason)),
        };
        if let Some(before) = self.before_pushes() {
            let sent = before.keys().cloned().collect();
            (moved.services).extend(services_for_snapshot_paths(context, &sent));
        }
        Ok(Ok(moved))
    }

    /// The files as Studio held them then, where that is not what they hold,
    /// and what pushes sent since. `moved` takes the services of the files no
    /// store tells as moved whole.
    pub(super) fn as_pulled(
        &self,
        context: &BoundContext,
        bridge: &BridgeServer,
        moved: &mut StudioMoved,
    ) -> Result<(Option<ProjectSnapshot>, Sent)> {
        let mut captured = unkept::as_captured(context, bridge, &self.project)?;
        let mut sent = Sent::default();
        if let Some(before) = self.before_pushes() {
            let service_of = |path: &Path| {
                service_of_store(path).or_else(|| {
                    let path = HashSet::from([path.to_path_buf()]);
                    services_for_snapshot_paths(context, &path).pop()
                })
            };
            let before = (before.iter()).filter(|(path, _)| {
                moved.beside.is_empty()
                    || service_of(path).is_none_or(|service| !moved.beside.contains(&service))
            });
            sent = Sent::since(before, &self.project, &mut captured, service_of)?;
        }
        let mut whole = false;
        let held = match self.pulled_proof() {
            Some(_) => self.held_at_pull().cloned(),
            None => self.held_since(),
        };
        for (path, there) in held.iter().flat_map(|held| &held.studio) {
            let restructured = sent.stores.contains_key(path);
            if let Some(service) = service_of_store(path).filter(|_| restructured) {
                moved.as_a_whole(&service, true);
                whole = true;
            } else if let (Some(rows), Some(SnapshotEntry::File(files))) =
                (sent.values.get_mut(path), self.project.entries.get(path))
                && let Some(SnapshotEntry::File(there)) = there
            {
                match super::instance_pull::numbered_as_in(rows, files, there)? {
                    Some(numbered) => *rows = numbered,
                    None => {
                        let service = service_of_store(path).context("no service of a store")?;
                        moved.as_a_whole(&service, true);
                        whole = true;
                    }
                }
            }
            let now = self.left.files.get(path).and_then(Option::as_ref);
            let sides = [now, self.project.entries.get(path)];
            let with_sent = with_what_was_sent(there.as_ref(), sides)?;
            captured.insert(path.clone(), with_sent.or_else(|| there.clone()));
        }
        for service in services_for_snapshot_paths(context, &sent.files) {
            moved.touched.insert(service, None);
        }
        // The files take Studio's order of same-named siblings: a pull of the
        // instances that pushes changed asks for it, and a capture has it.
        let ordered = kept_order(&pair_state(context, bridge)?.state)?;
        for (path, apart) in ordered.into_iter().filter(|(_, apart)| apart.namesakes) {
            if sent.stores.contains_key(&path) {
                sent.order.insert(path, apart);
            } else if let Some(service) =
                service_of_store(&path).filter(|service| !moved.beside.contains(service))
            {
                moved.as_a_whole(&service, true);
                whole = true;
            }
        }
        if whole {
            *moved = std::mem::take(moved).referred_in(&self.project)?;
        }
        let studio = (!captured.is_empty()).then(|| {
            let mut studio = self.project.clone();
            studio.exchange(&mut captured);
            studio
        });
        Ok((studio, sent))
    }

    /// The files with edits of their own beside what a pull wrote and pushes
    /// sent since. `None` where a pull has to compare every file with Studio:
    /// a file says what no such edit does.
    fn unsent(&mut self, args: &crate::cli::PullArgs) -> Result<Option<BTreeSet<PathBuf>>> {
        let root = &args.project_root;
        self.pulled = self.take_pulled();
        let Some(pulled) = &mut self.pulled else {
            return Ok(None);
        };
        if pulled.captured || !sourcemap_state_as_left(root, &pulled.sourcemap)? {
            let Some(made) = sourcemap_as_made(root)? else {
                log_global(
                    5,
                    format_args!("[renium] baseline: pull whole: sourcemap.json is not known"),
                );
                return Ok(None);
            };
            pulled.sourcemap = made;
        }
        self.exchange_left();
        if let Some(pulled) = self.pulled.as_mut().filter(|pulled| pulled.captured) {
            pulled.leave_alike(&self.project);
        }
        let unlike = unlike_on_disk(root, &self.paths, &self.project, |_| true);
        let unsent = unlike.and_then(|unlike| {
            let edited = (unlike.into_iter()).filter(|(path, now)| {
                let was = self.project.entries.get(path);
                let folder = [
                    was.is_none() || was == Some(&SnapshotEntry::Directory),
                    now.is_none_or(|now| now == Kind::Folder),
                ];
                folder != [true, true]
            });
            let mut unsent = BTreeSet::new();
            for (path, now) in edited {
                if !self.is_unsent_edit(args, &path, now)? {
                    let path = path.display();
                    log_global(
                        5,
                        format_args!("[renium] baseline: pull whole: {path} is no plain edit"),
                    );
                    return Ok(None);
                }
                unsent.insert(path);
            }
            Ok(Some(unsent))
        });
        self.exchange_left();
        unsent
    }

    /// Whether what stands at `path` of the project is an edit that Studio did
    /// not take, of what both sides held there at the last sync.
    fn is_unsent_edit(
        &self,
        args: &crate::cli::PullArgs,
        path: &Path,
        now: Option<Kind>,
    ) -> Result<bool> {
        let Some(last) = &args.last_sync else {
            return Ok(false);
        };
        if self.left.files.contains_key(path) || config::project_part(path).is_some() {
            return Ok(false);
        }
        let is_script = is_source_path(path);
        let was = match self.project.entries.get(path) {
            None => None,
            Some(SnapshotEntry::File(was)) => Some(was),
            Some(_) => return Ok(false),
        };
        if last.digest(path) != was.map(FileBytes::sha256) {
            return Ok(false);
        }
        Ok(match (was, now) {
            (None, Some(Kind::File)) | (Some(_), None) => is_script,
            (Some(was), Some(Kind::File)) if is_script => {
                let now = reach(args.project_root.join(path), contents::read)?;
                !(crate::system::text::normalized_source_bytes(was))
                    .eq(crate::system::text::normalized_source_bytes(&now))
            }
            (Some(was), Some(Kind::File)) if is_store_path(path) => {
                let now = reach(args.project_root.join(path), contents::read)?;
                crate::settings::bytecode::blocks::values_unlike(was, &now)
                    .is_ok_and(|unlike| unlike.is_none_or(|rows| !rows.is_empty()))
            }
            _ => false,
        })
    }

    /// Has `project` be what the files held, and `left` what Studio does in
    /// place of it, or the other way round.
    pub(super) fn exchange_left(&mut self) {
        self.project.exchange(&mut self.left.files);
    }
}

/// What Studio has of a store beside nothing of its own since a pull, where it
/// held it as `then`: it has `now` what pushes sent as the `files` do. `None`
/// where the three do not hold the same instances.
fn with_what_was_sent(
    then: Option<&SnapshotEntry>,
    [now, files]: [Option<&SnapshotEntry>; 2],
) -> Result<Option<SnapshotEntry>> {
    use crate::settings::bytecode::blocks::values_unlike;
    let sides = [then, now, files].map(|side| match side {
        Some(SnapshotEntry::File(store)) => Some(store),
        _ => None,
    });
    let [Some(then), Some(now), Some(files)] = sides else {
        return Ok(None);
    };
    // Nothing was sent to it where these are the same.
    if then == now || !same_structure_frame(then, now) {
        return Ok(None);
    }
    let Some(unlike) = values_unlike(now, files)? else {
        return Ok(None);
    };
    let structure = SettingsBytecode::held_structure(now)?;
    let rows = unlike.into_keys().collect::<Vec<_>>();
    let read = |side: &FileBytes| {
        let rows = unlike_rows::instances_at(side, &structure.instances, &rows)?;
        rows_as_whole(&structure.instances, rows, true)
    };
    let (then, has, files) = (read(then)?, read(now)?, read(files)?);
    let mut held = has.clone();
    for (at, row) in held.iter_mut().enumerate() {
        let (then, files) = (&then[at], &files[at]);
        for (row, then, files) in [
            (&mut row.properties, &then.properties, &files.properties),
            (&mut row.attributes, &then.attributes, &files.attributes),
        ] {
            let names = row.keys().chain(files.keys());
            let apart = names.filter(|name| row.get(*name) != files.get(*name));
            for name in apart.cloned().collect::<Vec<_>>() {
                match then.get(&name) {
                    Some(value) => row.insert(name, value.clone()),
                    None => row.remove(&name),
                };
            }
        }
    }
    Ok(Some(match held == has {
        true => SnapshotEntry::File(now.clone()),
        false => {
            let held = unlike_rows::with_values_at(now, &structure, &rows, [&has, &held])?;
            SnapshotEntry::file(held)
        }
    }))
}

pub(crate) type VerifiedFullPushCache = Arc<Mutex<HashMap<String, VerifiedFullPush>>>;

/// The part of an input that a pull goes by and a push does not.
const LINKED_PACKAGES: &str = "linkedPackages";

pub(crate) fn full_push_cache_input(
    args: &PushEditorChangesArgs,
    services: &[String],
) -> Result<Value> {
    if args.sends_parts_of_stores() || args.only_named {
        return plain_push_input(args);
    }
    let loaded = config::try_load_project(None, Some(&args.project.project_root))?;
    let (links, packages) = crate::project::package_links::read_only_link_inputs(
        &args.project.project_root,
        &args.project.src_root,
        args.link_cache_dir.as_deref(),
        args.override_packages,
    )?;
    Ok(json!({
        "root": args.project.project_root, "source": args.project.src_root, "services": services,
        "paths": args.paths, "changedPaths": args.changed_paths, "changedPathFiles": args.changed_paths_files,
        "ids": args.target_settings_ids, "properties": args.target_properties,
        "upsert": args.upsert_instances_only,
        "linkCache": args.link_cache_dir, "overridePackages": args.override_packages,
        "links": links, LINKED_PACKAGES: packages,
        "configuration": loaded.as_ref().map(|loaded| &loaded.project),
    }))
}

/// The input of a whole push of the project `args` reads: a pull and a push
/// of chosen paths keep and use the baseline of `rbx ps`.
pub(crate) fn plain_push_input(args: &PushEditorChangesArgs) -> Result<Value> {
    let mut plain = PushEditorChangesArgs::new(args.project.clone(), args.bridge.clone());
    plain.link_cache_dir.clone_from(&args.link_cache_dir);
    plain.override_packages = args.override_packages;
    full_push_cache_input(&plain, &sync_services())
}

pub(crate) struct VerifiedFullPushCandidate {
    pub(crate) cached: VerifiedFullPush,
    pub(crate) files_unchanged: bool,
}

/// A baseline while a thread has its files follow what Studio took: the
/// requests that need the files alone wait for it.
pub(super) struct FollowedBaseline {
    pub(super) held: VerifiedFullPush,
    /// Gives the baseline with its files, or nothing where they are not known.
    pub(super) files: Option<std::thread::JoinHandle<Option<VerifiedFullPush>>>,
}

impl FollowedBaseline {
    /// Waits for its files. Gives whether they are known.
    pub(super) fn wait_for_files(&mut self) -> bool {
        let Some(files) = self.files.take() else {
            return true;
        };
        let Some(files) = files.join().ok().flatten() else {
            self.files = Some(std::thread::spawn(|| None));
            return false;
        };
        self.held.project = files.project;
        self.held.sourcemap = files.sourcemap;
        self.held.pulled = files.pulled;
        self.held.left = files.left;
        self.held.held_back = files.held_back;
        true
    }

    pub(super) fn with_files(mut self) -> Option<VerifiedFullPush> {
        self.wait_for_files().then_some(self.held)
    }

    /// Holds it for the requests after, as `keep_baseline` does.
    pub(super) fn keep(self, bridge: &BridgeServer, runtime: &str, after: &str) {
        if self.files.is_none() {
            return keep_baseline(bridge, runtime, self.held, after);
        }
        let key = (bridge as *const BridgeServer as usize, runtime.to_string());
        PENDING_TARGETED_BASELINES.lock_recover().insert(key, self);
    }
}

type PendingBaselines = HashMap<(usize, String), FollowedBaseline>;

static PENDING_TARGETED_BASELINES: std::sync::LazyLock<Mutex<PendingBaselines>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

fn take_pending(bridge: &BridgeServer, runtime: &str) -> Option<FollowedBaseline> {
    let key = (bridge as *const BridgeServer as usize, runtime.to_string());
    PENDING_TARGETED_BASELINES.lock_recover().remove(&key)
}

pub(super) fn join_pending_targeted_baseline(bridge: &BridgeServer, runtime: &str) {
    if let Some(entry) = take_pending(bridge, runtime).and_then(FollowedBaseline::with_files) {
        let mut pushes = bridge.verified_full_pushes.lock_recover();
        pushes.entry(runtime.to_string()).or_insert(entry);
    }
}

pub(super) fn pull_state_path(root: &Path, key: &str) -> PathBuf {
    root.join(".renium")
        .join(RECORD_DIR)
        .join(format!("{key}.pull.rmp"))
}

pub(super) fn saved_synced_files(root: &Path, key: &str) -> Result<Option<SyncedFiles>> {
    let path = pull_state_path(root, key);
    super::common_state::wait_until_settled(&path);
    SyncedFiles::read(path)
}

/// The last sync of a project with a Studio, which says what the open place
/// holds where nothing can read it.
#[derive(Clone)]
pub(crate) struct LastSync {
    /// Where its state is kept.
    pub(crate) state: PathBuf,
    /// The file the Studio has open.
    pub(crate) place: Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>,
    /// Read once somebody asks for it.
    pub(crate) files: Arc<std::sync::OnceLock<Option<SyncedFiles>>>,
    /// Whether Studio was sent the files since.
    pub(crate) sent: bool,
}

impl LastSync {
    pub(crate) fn with(state: PathBuf, bridge: &BridgeServer) -> Self {
        let studio = crate::editor::review::studio_pid_for_bridge(bridge).ok();
        let place = move || crate::editor::review::local_place_path_for_pid(studio?);
        Self {
            state,
            place: Arc::new(place),
            files: Arc::default(),
            sent: false,
        }
    }

    fn files(&self) -> Option<&SyncedFiles> {
        let files = self.files.get_or_init(|| last_synced_files(&self.state));
        files.as_ref()
    }

    /// Whether it had the file at `path`.
    pub(super) fn knows(&self, path: &Path) -> bool {
        (self.files()).is_some_and(|files| files.hashes.contains_key(path))
    }

    /// `SyncedFiles::had_text` of it.
    pub(crate) fn had_text(&self, path: &Path, text: &[u8]) -> bool {
        (self.files()).is_some_and(|files| files.had_text(path, text))
    }

    /// The store at `path` as Studio still has it but for its own changes.
    pub(super) fn store_at(&self, path: &Path) -> Option<FileBytes> {
        self.files().filter(|_| !self.sent)?.kept(path)
    }

    /// The instances of the store of `service` as it had them, where that is
    /// not `store`.
    pub(crate) fn store_beside(
        &self,
        service: &str,
        store: &[u8],
    ) -> Option<Arc<SettingsBytecode>> {
        let (_, held) = self.files()?.store_of(service)?;
        let is_other = &held[..] != store;
        is_other.then(|| SettingsBytecode::held_structure(&held).ok())?
    }

    /// What the place file holds of `service` itself, where it was saved
    /// after the sync.
    pub(crate) fn saved_root(&self, service: &str) -> Option<Map<String, Value>> {
        let place = (self.place)().filter(|place| saved_since(&self.state, place))?;
        let roots = crate::studio::native::editor::saved_service_roots(&place).ok()?;
        roots.get(service).cloned()
    }
}

pub(crate) fn pair_state(context: &BoundContext, bridge: &BridgeServer) -> Result<LastSync> {
    let key = PairIdentity::from_context(context, bridge)?.pair_key();
    let state = pull_state_path(Path::new(&context.root), &key);
    Ok(LastSync::with(state, bridge))
}

/// Whether `place` was saved after the last sync whose state is at `state`.
fn saved_since(state: &Path, place: &Path) -> bool {
    let changed = |file: &Path| fs::metadata(file).and_then(|file| file.modified()).ok();
    changed(place)
        > changed(state).or_else(|| changed(&state.with_extension("").with_extension("rmp")))
}

/// What the root of `service` held at the last sync whose state is at `state`,
/// unless `place` was saved after it.
pub(crate) fn last_synced_root(
    state: &Path,
    place: Option<&Path>,
    service: &str,
) -> Option<Map<String, Value>> {
    if place.is_some_and(|place| saved_since(state, place)) {
        return None;
    }
    let store = last_synced_store(state, service)?;
    let (properties, _) = crate::settings::bytecode::property_edit::root_values(&store).ok()?;
    Some(properties)
}

/// The store of `service` as Studio held it at the last sync, whose state is
/// at `state`.
pub(crate) fn last_synced_store(state: &Path, service: &str) -> Option<Vec<u8>> {
    let files = last_synced_files(state)?;
    let (_, store) = files.store_of(service)?;
    KnownUnkept::taken(&files, service, store.into()).ok()
}

/// The last sync, whose state is at `state`.
pub(crate) fn last_synced_files(state: &Path) -> Option<SyncedFiles> {
    let key = state.file_name()?.to_str()?.strip_suffix(".pull.rmp")?;
    let root = state.ancestors().nth(3)?;
    saved_synced_files(root, key).ok()?.or_else(|| {
        let record = fs::read(state.with_file_name(format!("{key}.rmp"))).ok()?;
        super::open_place::recorded_sync(root, key, &rmp_serde::from_slice(&record).ok()?)
    })
}

impl SyncedFiles {
    /// The store of `service` as the files had it, and its path.
    pub(super) fn store_of(&self, service: &str) -> Option<(PathBuf, FileBytes)> {
        let holds_service = |path: &&PathBuf| {
            is_store_path(path)
                && crate::project::storage::store_target(path)
                    .is_some_and(|target| target == [service])
        };
        let path = self.hashes.keys().find(holds_service)?;
        Some((path.clone(), self.kept(path)?))
    }
}

pub(crate) fn place_state_path(root: &Path, place: &Path) -> Result<PathBuf> {
    let place = canonical_string(place)?;
    Ok(pull_state_path(
        root,
        &crate::system::files::sha256_hex(place.as_bytes()),
    ))
}

/// Remembers what importing `place` left in the files, for `import_guard`
/// and for a Studio that opens the place.
pub(crate) fn remember_import(
    root: &Path,
    place: &Path,
    scopes: &[PathBuf],
    files: &PathMap<PublishEntryState>,
) -> Result<()> {
    super::open_place::remember_place(root, place, scopes, files)?;
    let path = pull_state_path(root, "import");
    let state = SyncedFiles::read(path.clone())?.unwrap_or(SyncedFiles {
        path,
        ..Default::default()
    });
    state.remember(scopes, &[], files, PathMap::new()).map(drop)
}

/// Tells the files that hold what an import or a sync of the project left in
/// them from those changed since.
pub(crate) fn import_guard(root: &Path) -> Result<PullGuard> {
    let mut states = Vec::new();
    for entry in WalkDir::new(root.join(".renium").join(RECORD_DIR)).max_depth(1) {
        let Ok(path) = entry.map(walkdir::DirEntry::into_path) else {
            break;
        };
        if path.to_string_lossy().ends_with(".pull.rmp") {
            states.extend(SyncedFiles::read(path)?.map(|files| files.hashes));
        } else if path.extension().is_some_and(|extension| extension == "rmp")
            && let Some(bytes) = reach(&path, |at| unless_gone(fs::read(at)))?
            && let Ok(record) = rmp_serde::from_slice::<PairRecord>(&bytes)
            && let Some(baseline) = record.baseline
        {
            states.push(Arc::new(baseline.file_digests(|_| true).collect()));
        }
    }
    Ok(PullGuard::new(move |path, state| {
        let digest = publish_digest(state);
        digest.is_none() && states.is_empty()
            || (states.iter()).any(|files| files.get(path).map(String::as_str) == digest)
    }))
}

/// What the latest sync of the project left, with whichever place that was.
/// What a place file holds counts only where there was no sync.
pub(super) fn latest_sync(root: &Path) -> Result<Option<SyncedFiles>> {
    let Some(name) = latest_record(root) else {
        return Ok(None);
    };
    let key = name.split('.').next().unwrap_or_default();
    if let Some(files) = saved_synced_files(root, key)? {
        return Ok(Some(files));
    }
    // A push that settles the pair meanwhile leaves its record alone.
    let record = root.join(".renium").join(RECORD_DIR);
    let record = reach(record.join(format!("{key}.rmp")), |at| {
        unless_gone(fs::read(at))
    })?;
    let record = record.and_then(|record| rmp_serde::from_slice::<PairRecord>(&record).ok());
    Ok(record.and_then(|record| super::open_place::recorded_sync(root, key, &record)))
}

/// The name of the record `latest_sync` reads.
pub(super) fn latest_record(root: &Path) -> Option<String> {
    let states = fs::read_dir(root.join(".renium").join(RECORD_DIR));
    let latest = (states.into_iter().flatten().flatten())
        .filter(|entry| entry.path().extension().is_some_and(|kind| kind == "rmp"))
        .max_by_key(|entry| {
            let of_place = entry
                .path()
                .with_extension("")
                .with_extension("open")
                .exists();
            (
                !of_place,
                entry.metadata().and_then(|state| state.modified()).ok(),
            )
        });
    latest.map(|state| state.file_name().to_string_lossy().into_owned())
}

pub(crate) fn synced_files(context: &BoundContext, bridge: &BridgeServer) -> Result<SyncedFiles> {
    let _span = crate::app::profile::span("last sync read");
    let identity = PairIdentity::from_context(context, bridge)?;
    let last = super::open_place::follow_place(context, bridge, &identity)?;
    Ok(last.unwrap_or_else(|| SyncedFiles {
        path: pull_state_path(Path::new(&context.root), &identity.pair_key()),
        ..Default::default()
    }))
}

/// What the copy of the last Live Sync holds at `paths`.
pub(crate) fn recorded_files(state: &Path, paths: &[PathBuf]) -> Option<ProjectSnapshot> {
    let key = state.file_name()?.to_str()?.strip_suffix(".pull.rmp")?;
    let record = fs::read(state.with_file_name(format!("{key}.rmp"))).ok()?;
    rmp_serde::from_slice::<PairRecord>(&record)
        .ok()?
        .baseline?
        .load_scopes(state.ancestors().nth(3)?, key, paths)
        .ok()
}

pub(super) fn remember_pushed(
    context: &BoundContext,
    bridge: &BridgeServer,
    paths: &[PathBuf],
    project: &ProjectSnapshot,
) -> Result<()> {
    let settled = (&BTreeMap::new(), SettledFiles::new());
    remember_sent(context, bridge, (paths, &[]), project, settled)
}

/// `remember_pushed` where the files may have been edited since: what the
/// stores held then is kept of `project`.
pub(super) fn remember_beside_edits(
    context: &BoundContext,
    bridge: &BridgeServer,
    paths: &[PathBuf],
    project: &ProjectSnapshot,
) -> Result<()> {
    let root = Path::new(&context.root);
    let edited = project.entries.iter().filter_map(|(path, entry)| {
        let SnapshotEntry::File(sent) = entry else {
            return None;
        };
        let is_edited =
            is_store_path(path) && !contents::holds(&root.join(path), sent).is_ok_and(|held| held);
        is_edited.then(|| (path.clone(), sent.clone()))
    });
    let edited = (&edited.collect(), SettledFiles::new());
    remember_sent(context, bridge, (paths, &[]), project, edited)
}

/// Both sides hold `project` at `paths` now, but for what is `unsent` and for
/// the stores that they hold as they were `settled`, with the `scripts` of these.
/// No push takes a store out of Studio, so of one that the project lost, and of
/// what is gone with it, the last sync stays but for what moved to others.
pub(super) fn remember_sent(
    context: &BoundContext,
    bridge: &BridgeServer,
    (paths, unsent): (&[PathBuf], &[PathBuf]),
    project: &ProjectSnapshot,
    (settled, settled_scripts): (&BTreeMap<PathBuf, FileBytes>, SettledFiles),
) -> Result<()> {
    let digests = file_digests(project).into_iter();
    let files = synced_files(context, bridge)?;
    let mut both = (settled.iter())
        .map(|(path, store)| Ok((path.clone(), Some(files.keep(path, store)?))))
        .collect::<Result<PathMap<_>>>()?;
    let named = ScopeSet::new(paths);
    let has_file = |path: &Path| project.entries.contains_key(path);
    let lost = files.hashes.keys();
    let lost = lost.filter(|path| is_store_path(path) && named.contains(path) && !has_file(path));
    let lost = lost.cloned().collect::<Vec<_>>();
    let mut unsent = unsent.to_vec();
    if !lost.is_empty() {
        let gone = super::lost_stores::gone_with_stores(&lost, files.hashes.keys(), &has_file);
        unsent.extend(gone.cloned());
        unsent.extend(lost.iter().cloned());
    }
    let unsent = &unsent[..];
    let unnamed = ScopeSet::new(unsent);
    let left = |path: &Path| !named.contains(path) || unnamed.contains(path);
    let scripts = unsent.iter().any(|path| is_source_path(path));
    if scripts || (files.hashes.keys()).any(|path| is_store_path(path) && left(path)) {
        let root = Path::new(&context.root);
        let (mut moved, mut places) = (BTreeMap::new(), [HashMap::new(), HashMap::new()]);
        for (path, entry) in &project.entries {
            if let SnapshotEntry::File(now) = entry
                && is_store_path(path)
                && !left(path)
                && let Some(was) = files.kept(path)
                && let now = settled.get(path).unwrap_or(now)
                && !same_structure_frame(&was, now)
            {
                for (places, store) in places.iter_mut().zip([&was[..], now]).filter(|_| scripts) {
                    let store = scripts_document(Some(&SnapshotEntry::file(store)))?;
                    places.extend(script_paths_of(&store, path)?);
                }
                let versions = [&was[..], now].map(SettingsBytecode::held_structure);
                let [was, now] = versions;
                moved.insert(root.join(path), [was?, now?]);
            }
        }
        // The text of a script that the push moved and Studio has otherwise.
        let [was, is] = places;
        let was = paths_as_held(was, |path| files.hashes.contains_key(path));
        for (id, script) in paths_as_held(is, |path| project.entries.contains_key(path)) {
            let text = was.get(&id).and_then(|script| files.hashes.get(script));
            if let Some(text) = text.filter(|_| unnamed.contains(&script)) {
                both.insert(script, Some(text.clone()));
            }
        }
        super::common_state::refer_to_moved((&files, root), moved, left, &mut both)?;
    }
    if !lost.is_empty() {
        super::lost_stores::remember_what_moved(&files, project, &lost, &mut both)?;
    }
    both.extend(settled_scripts);
    files.advance(paths, unsent, digests, both).map(drop)
}

/// What both sides hold once `pulled` is in the files, where that is not what
/// Studio holds. The stores that the files have otherwise, which the pull left
/// or merged, name each instance that moved in others by its place there.
pub(crate) fn settled_by_pull(
    files: &SyncedFiles,
    root: &Path,
    pulled: &crate::snapshot::export::PublishedProjectChanges,
) -> Result<SettledFiles> {
    let mut both = pulled.both.clone();
    let left = [&pulled.preserved[..], &pulled.gone].concat();
    let [read, left] = [&pulled.publish_paths, &left].map(ScopeSet::new);
    let takes = |path: &Path| read.contains(path) && !left.contains(path);
    let now = |path: &Path| match both.get(path) {
        Some(settled) => settled.as_deref(),
        None if takes(path) => publish_digest(pulled.settled.get(path)),
        None => files.digest(path),
    };
    let stores = files.hashes.keys().filter(|path| is_store_path(path));
    let stores = stores.filter_map(|path| Some((path, now(path)?)));
    let stores = stores.collect::<Vec<_>>();
    let mut apart = Vec::new();
    for (path, held) in &stores {
        if (both.contains_key(*path) || !takes(path))
            && unless_gone(contents::sha256(&root.join(path)))?.is_some_and(|(is, _)| is != *held)
        {
            apart.push(((*path).clone(), (*held).to_string()));
        }
    }
    if apart.is_empty() {
        return Ok(both);
    }
    let mut moved = Vec::new();
    for (path, now) in stores {
        if files.digest(path) == Some(now) {
            continue;
        }
        let file = root.join(path);
        let here = || {
            let here = contents::read(&file).ok();
            here.filter(|bytes| bytes.sha256() == now)
        };
        if let (Some(was), Some(now)) = (
            files.kept(path),
            here().or_else(|| files.kept_as(path, now)),
        ) && !same_structure_frame(&was, &now)
        {
            let [was, now] = [was, now].map(|store| SettingsBytecode::decode_structure(&store));
            moved.push((file, [was?, now?]));
        }
    }
    let places = super::common_state::PlacesTaken::between(moved)?;
    for (path, held) in apart.into_iter().filter(|_| !places.is_empty()) {
        if let Some(store) = files.kept_as(&path, &held)
            && let Some(named) = places.named_in_store(&store)?
        {
            let digest = files.keep(&path, named)?;
            both.insert(path, Some(digest));
        }
    }
    Ok(both)
}

pub(super) fn file_digests(project: &ProjectSnapshot) -> Vec<(PathBuf, String)> {
    (project.entries.par_iter())
        .filter_map(|(path, entry)| match entry {
            SnapshotEntry::File(bytes) => Some((path.clone(), bytes.sha256().to_owned())),
            SnapshotEntry::Symlink { .. } => Some((path.clone(), "link".into())),
            SnapshotEntry::Directory => None,
        })
        .collect()
}

fn same_push(held: &Value, input: &Value) -> bool {
    let of_a_push = |input: &Value| {
        let mut input = input.clone();
        input
            .as_object_mut()
            .map(|input| input.remove(LINKED_PACKAGES));
        input
    };
    of_a_push(held) == of_a_push(input)
}

/// Takes the runtime's baseline when it still applies to a pull of `input`.
pub(crate) fn take_baseline(
    context: &BoundContext,
    bridge: &BridgeServer,
    input: &Value,
) -> Option<VerifiedFullPush> {
    take_followed_baseline(context, bridge, input)
        .filter(|followed| followed.held.input[LINKED_PACKAGES] == input[LINKED_PACKAGES])?
        .with_files()?
        .beside_syncs(context, bridge)?
        .settled()
}

/// `take_baseline` for Live Sync, whose own last sync takes the place of the
/// files there: they need not stand in Studio's order before.
pub(super) fn take_baseline_as_held(
    context: &BoundContext,
    bridge: &BridgeServer,
    input: &Value,
) -> Option<VerifiedFullPush> {
    let held = take_followed_baseline(context, bridge, input)?.with_files()?;
    as_held(held.beside_syncs(context, bridge)?)
}

/// The same for a sync that says what it did to the files since, where the
/// baseline tells all that a switch of Studio's panel holds back.
pub(super) fn take_baseline_before_sync(
    context: &BoundContext,
    bridge: &BridgeServer,
    input: &Value,
) -> Option<VerifiedFullPush> {
    let held = take_followed_baseline(context, bridge, input)?.with_files()?;
    as_held(match held.held_back {
        Some(_) => held,
        None => held.beside_syncs(context, bridge)?,
    })
}

fn as_held(mut held: VerifiedFullPush) -> Option<VerifiedFullPush> {
    let stands = std::mem::take(&mut held.left.stands);
    held = held.settled()?;
    held.left.stands = stands;
    Some(held)
}

/// Takes the runtime's baseline when it still applies to a push of `input`,
/// without waiting for its files.
pub(super) fn take_followed_baseline(
    context: &BoundContext,
    bridge: &BridgeServer,
    input: &Value,
) -> Option<FollowedBaseline> {
    let runtime = context.runtime_id.as_deref()?;
    let pending = take_pending(bridge, runtime);
    // Take ownership before any RPC or native cleanup: another place must not
    // wait behind this place's verification or an expired observer's teardown.
    let held = bridge.verified_full_pushes.lock_recover().remove(runtime);
    let held = held.map(|held| FollowedBaseline { held, files: None });
    let followed = held.or(pending)?;
    let cached = &followed.held;
    let invalidated_by = if cached.expired() {
        Some("proof expired")
    } else if cached.connections != bridge.runtime_connection_signature(runtime) {
        Some("Studio connection changed")
    } else if !same_push(&cached.input, input) {
        Some("push configuration changed")
    } else {
        None
    };
    if let Some(reason) = invalidated_by {
        log_global(5, format_args!("[renium] full push cache miss: {reason}"));
        return None;
    }
    Some(followed)
}

// The retained proof says Studio still equals the files of the last verified
// push. Those files are then a complete baseline: an unchanged tree needs no
// push at all, and a changed tree needs only a file diff instead of a fresh
// Studio capture.
pub(crate) fn take_verified_full_push(
    context: &BoundContext,
    bridge: &BridgeServer,
    services: &[String],
    args: &PushEditorChangesArgs,
) -> Result<Option<VerifiedFullPushCandidate>> {
    let input = full_push_cache_input(args, services)?;
    let followed = take_followed_baseline(context, bridge, &input);
    let held = followed.and_then(FollowedBaseline::with_files);
    let Some(mut cached) = held.and_then(|held| held.beside_syncs(context, bridge)) else {
        return Ok(None);
    };
    let paths = std::mem::take(&mut cached.paths);
    let files_unchanged = cached.says_nothing_new(args.replace_studio, |project| {
        snapshot_matches_disk(&args.project.project_root, &paths, project)
    });
    cached.paths = paths;
    let files_unchanged = files_unchanged?;
    Ok(Some(VerifiedFullPushCandidate {
        cached,
        files_unchanged,
    }))
}

pub(crate) fn verified_full_push_proof_matches(
    context: &BoundContext,
    bridge: &BridgeServer,
    proof: &Value,
) -> Result<bool> {
    verified_full_push_proof_matches_with_options(context, bridge, proof, false, None)
}

/// Whether Studio still holds the proof of a baseline. It then keeps the
/// tracking of the baseline until `VerifiedFullPush::renew` ends it.
pub(crate) fn held_proof_matches(
    context: &BoundContext,
    bridge: &BridgeServer,
    held: &VerifiedFullPush,
) -> Result<bool> {
    let retain = Some(BASELINE_IDLE);
    verified_full_push_proof_matches_with_options(context, bridge, &held.proof, false, retain)
}

/// Whether `state` answers that Studio holds the proof it was asked for.
fn proof_matches(state: &Value) -> bool {
    if state["pushProofMatches"] == true {
        return true;
    }
    log_global(
        5,
        format_args!(
            "[renium] full push cache miss: {}",
            state["pushProofMismatch"]
                .as_str()
                .unwrap_or("Studio proof unavailable")
        ),
    );
    false
}

pub(crate) fn verified_full_push_proof_matches_with_options(
    context: &BoundContext,
    bridge: &BridgeServer,
    proof: &Value,
    defer_terrain_proof: bool,
    retain: Option<Duration>,
) -> Result<bool> {
    let runtime = context
        .runtime_id
        .as_deref()
        .context("Studio context has no edit-mode runtime")?;
    pin_edit_runtime(context, bridge)?;
    let state = studio_change_state(
        bridge,
        runtime,
        json!({
            "start": false,
            "verifyPushProof": proof,
            "deferTerrainProof": defer_terrain_proof,
            "retainSeconds": retain.map(|retain| retain.as_secs()),
        }),
    )?;
    Ok(proof_matches(&state))
}

pub(crate) fn capture_push_proof(
    bridge: &BridgeServer,
    guard: &StudioChangeGuard,
) -> Result<Option<Value>> {
    let state = studio_change_state(
        bridge,
        &guard.runtime_id,
        json!({ "start": false, "capturePushProof": true }),
    )?;
    Ok(told_proof(&state))
}

/// The proof that Studio's `state` was asked for with it, where it has one.
pub(super) fn told_proof(state: &Value) -> Option<Value> {
    (state.get("verifiedPushProof"))
        .filter(|proof| !proof.is_null())
        .cloned()
}

pub(crate) fn capture_push_proof_for_settlement(
    bridge: &BridgeServer,
    guard: &StudioChangeGuard,
) -> Result<Option<Value>> {
    let state = studio_change_state(
        bridge,
        &guard.runtime_id,
        json!({ "start": false, "capturePushProof": true, "keepForSettlement": true }),
    )?;
    Ok(told_proof(&state))
}

/// Has the plugin keep Studio's proof of now for what was just `pulled`, where
/// that has none yet. An import that settles by it asks `for_settlement`.
pub(super) fn prove_pulled(
    bridge: &BridgeServer,
    guard: &StudioChangeGuard,
    pulled: Option<&mut Pulled>,
    for_settlement: bool,
) -> Result<()> {
    let Some(pulled) = pulled.filter(|pulled| pulled.proof.is_null()) else {
        return Ok(());
    };
    let mut state = studio_change_state(
        bridge,
        &guard.runtime_id,
        json!({
            "start": false,
            "capturePushProof": true,
            "keepForPull": true,
            "keepForSettlement": for_settlement,
        }),
    )?;
    if state["keptForPull"] == true {
        pulled.proof = state["verifiedPushProof"].take();
    }
    Ok(())
}

/// Holds `entry` as the runtime's baseline, dropping expired ones and the
/// oldest past eight.
pub(crate) fn keep_baseline(
    bridge: &BridgeServer,
    runtime: &str,
    mut entry: VerifiedFullPush,
    after: &str,
) {
    if let Some(pulled) = entry
        .pulled
        .as_mut()
        .filter(|pulled| pulled.proof.is_null())
    {
        pulled.proof = entry.proof.clone();
    }
    log_global(
        5,
        format_args!(
            "[renium] baseline: kept after {after} for {}s",
            entry
                .expires
                .saturating_duration_since(Instant::now())
                .as_secs()
        ),
    );
    let evicted = {
        let mut entries = bridge.verified_full_pushes.lock_recover();
        let expired = entries
            .iter()
            .filter(|(_, value)| value.expired())
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        let mut evicted = expired
            .into_iter()
            .filter_map(|key| entries.remove(&key))
            .collect::<Vec<_>>();
        if entries.len() >= 8
            && let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, value)| value.expires)
                .map(|(key, _)| key.clone())
        {
            evicted.extend(entries.remove(&oldest));
        }
        evicted.extend(entries.insert(runtime.to_string(), entry));
        evicted
    };
    drop(evicted);
}

/// The files a push leaves as the baseline, with what `VerifiedFullPush` says
/// of them.
pub(crate) struct RetainedPushScope {
    pub(crate) project: ProjectSnapshot,
    pub(crate) sourcemap: Option<Box<SourcemapState>>,
    pub(crate) pulled: Option<Pulled>,
    pub(crate) left: LeftAlone,
    /// Where Studio has same-named siblings in another order than `project`.
    pub(crate) order: StudiosOrder,
}

impl RetainedPushScope {
    /// The files `project`, which leave nothing of Studio's alone.
    pub(crate) fn of(
        project: ProjectSnapshot,
        sourcemap: Option<Box<SourcemapState>>,
        pulled: Option<Pulled>,
        order: StudiosOrder,
    ) -> Self {
        Self {
            project,
            sourcemap,
            pulled,
            left: LeftAlone::default(),
            order,
        }
    }
}

pub(crate) fn retain_full_push(
    bridge: &BridgeServer,
    input: Option<&Value>,
    paths: &[PathBuf],
    mut retained: RetainedPushScope,
    release: &StudioTrackingGuardRelease<'_>,
    relay: &mut Option<NativeRelay>,
) {
    let (Some(input), Some(proof)) = (input, release.retained_proof.as_ref()) else {
        log_global(
            5,
            format_args!(
                "[renium] full push proof not retained: input={} proof={}",
                input.is_some(),
                release.retained_proof.is_some()
            ),
        );
        return;
    };
    if !release.studio_unchanged {
        log_global(
            5,
            format_args!("[renium] full push proof not retained: Studio changed during the push"),
        );
        return;
    }
    let relay = relay.take();
    if relay.is_none() && !release.retained_proof_local {
        log_global(
            5,
            format_args!("[renium] full push proof not retained: no native attribute guard"),
        );
        return;
    }
    match studio_order::stand_in_order(&mut retained.project, &retained.order) {
        Ok(files) => retained.left.files.extend(files),
        Err(error) => {
            log_global(
                5,
                format_args!("[renium] full push proof not retained: {error:#}"),
            );
            return;
        }
    }
    let entry = VerifiedFullPush {
        connections: bridge.runtime_connection_signature(&release.runtime_id),
        input: input.clone(),
        project: retained.project,
        paths: paths.to_vec(),
        proof: proof.clone(),
        expires: Instant::now() + BASELINE_IDLE,
        sourcemap: retained.sourcemap,
        pulled: retained.pulled,
        left: retained.left,
        held_back: None,
        relay,
    };
    keep_baseline(bridge, &release.runtime_id, entry, "full push");
}

const SOURCEMAP: &str = "sourcemap.json";

/// What the project's sourcemap path holds, as a publish records it.
pub(crate) type SourcemapState = PathMap<PublishEntryState>;

/// The sourcemap a baseline keeps after `published`: as the publish left
/// it, or `held` where it did not write one.
pub(crate) fn settled_sourcemap(
    published: &crate::snapshot::export::PublishedProjectChanges,
    held: Option<Box<SourcemapState>>,
) -> Option<Box<SourcemapState>> {
    let sourcemap = Path::new(SOURCEMAP);
    if !published.publish_paths.iter().any(|path| path == sourcemap) {
        return held;
    }
    Some(Box::new(
        published
            .settled
            .iter()
            .filter(|(path, _)| *path == sourcemap)
            .map(|(path, state)| (path.clone(), state.clone()))
            .collect(),
    ))
}

/// The sourcemap a baseline keeps after a push of chosen paths left its
/// files as `project`. A pull maps stores and file names; a push that
/// changed only script sources changes neither.
pub(crate) fn sourcemap_after_push(
    held: &VerifiedFullPush,
    project: &ProjectSnapshot,
    summary: &Map<String, Value>,
) -> Option<Box<SourcemapState>> {
    (held.sourcemap.clone())
        .filter(|_| held.held_back.is_none())
        .filter(|_| sources_alone_as_pulled(&held.project, project, summary))
}

/// Whether a push that left the files of `before` as `project` changed only
/// script sources, each of which a pull would leave as its file is. A pull
/// keeps the file where Studio holds its text under other line breaks, so
/// the push's `summary` must say only that none lost its file's final one.
pub(crate) fn sources_alone_as_pulled(
    before: &ProjectSnapshot,
    project: &ProjectSnapshot,
    summary: &Map<String, Value>,
) -> bool {
    let sources_only = before.entries.len() == project.entries.len()
        && before.entries.iter().all(|(path, entry)| {
            project
                .entries
                .get(path)
                .is_some_and(|now| now == entry || super::merge::is_source_path(path))
        });
    let exact =
        summary.get("sourceInexact").and_then(Value::as_u64) == Some(0) || before == project;
    if !(sources_only && exact) {
        log_global(
            5,
            format_args!(
                "[renium] baseline: a pull on it captures every service: {}",
                if sources_only {
                    "Studio may hold a script the push wrote without its file's final line break"
                } else {
                    "the push changed more than script sources"
                }
            ),
        );
    }
    sources_only && exact
}

/// Whether the project's sourcemap is as `held` says the last pull on it
/// left it.
pub(crate) fn sourcemap_as_left(root: &Path, held: &VerifiedFullPush) -> Result<bool> {
    let Some(left) = held.sourcemap.as_ref() else {
        return Ok(false);
    };
    sourcemap_state_as_left(root, left)
}

/// Whether it is as a pull `left` it, or was made anew from the files since.
pub(crate) fn sourcemap_state_as_left(root: &Path, left: &SourcemapState) -> Result<bool> {
    let now = crate::snapshot::export::collect_publish_hashes(root, &[SOURCEMAP.into()])?;
    Ok(now == *left || MADE_ANEW.lock_recover().get(root) == Some(&now))
}

/// The sourcemap of each project as it was last made anew from its files.
static MADE_ANEW: Mutex<BTreeMap<PathBuf, SourcemapState>> = Mutex::new(BTreeMap::new());

pub(crate) fn sourcemap_made_anew(root: &Path, sourcemap: &[u8]) {
    let state = crate::snapshot::export::file_publish_state(sourcemap);
    let now = SourcemapState::from([(SOURCEMAP.into(), state)]);
    MADE_ANEW.lock_recover().insert(root.to_path_buf(), now);
}

/// The project's sourcemap, which holds what the files make.
fn sourcemap_as_made(root: &Path) -> Result<Option<Box<SourcemapState>>> {
    let now = crate::snapshot::export::collect_publish_hashes(root, &[SOURCEMAP.into()])?;
    if MADE_ANEW.lock_recover().get(root) == Some(&now) {
        return Ok(Some(Box::new(now)));
    }
    let made = match crate::project::sourcemap::follow_the_files(root) {
        Ok(Some(made)) => made,
        Ok(None) => return Ok(None),
        Err(error) => {
            log_global(5, format_args!("[renium] no sourcemap is made: {error:#}"));
            return Ok(None);
        }
    };
    sourcemap_made_anew(root, &made);
    let state = crate::snapshot::export::file_publish_state(&made);
    Ok(Some(Box::new(SourcemapState::from([(
        SOURCEMAP.into(),
        state,
    )]))))
}

/// A pull's use of the held baseline.
pub(crate) enum PullBaseline<'a> {
    /// Studio still holds the baseline, as the files do beside these edits of
    /// their own: the pull writes nothing.
    Unchanged(BTreeSet<PathBuf>),
    /// Studio moved since the baseline only in services the pull can capture
    /// alone; it falls back to a whole pull where that proves false.
    Scoped(Box<ScopedPull>),
    /// The pull captures under this lease, which may keep a new baseline.
    Capture(Box<PullLease<'a>>),
}

/// The tracking lease of a capturing pull and the proof it took before the
/// capture. Its fields drop in order: Lua tracking ends before native
/// observation.
pub(crate) struct PullLease<'a> {
    guard: StudioChangeGuard,
    release: StudioTrackingGuardRelease<'a>,
    root: PathBuf,
    input: Value,
    relay: Option<NativeRelay>,
}

/// Whether a pull writes Studio's whole export as it stands, which only then
/// is a baseline of `rbx ps`: every synced service, no file kept back,
/// nothing made from the export beside it (adapters, linked packages).
pub(crate) fn pull_is_whole(args: &crate::cli::PullArgs) -> Result<bool> {
    Ok(chosen_services(args)?.is_none() && pulls_the_export(args)?)
}

/// The services a pull is for, unless it is for every synced one.
fn chosen_services(args: &crate::cli::PullArgs) -> Result<Option<BTreeSet<String>>> {
    let services = crate::snapshot::import::parse_services(&args.services)?;
    let services = BTreeSet::from_iter(services);
    Ok((services != BTreeSet::from_iter(sync_services())).then_some(services))
}

/// Whether a pull writes what the export says of its services as it stands.
fn pulls_the_export(args: &crate::cli::PullArgs) -> Result<bool> {
    if args.layout_src_root.is_some() {
        return Ok(false);
    }
    Ok(config::try_load_project(None, Some(&args.project_root))?
        .is_none_or(|loaded| loaded.project.adapters.is_empty()))
}

/// How a pull uses the held baseline: it answers from one Studio and the
/// files still hold, and otherwise takes a lease and a proof before its
/// capture. `None` where the pull cannot keep one: that of chosen services
/// goes by the held one or leaves it as it is.
pub(crate) fn pull_baseline<'a>(
    context: &BoundContext,
    bridge: &'a BridgeServer,
    args: &crate::cli::PullArgs,
    pending: &mut crate::automation::runtime::PendingChanges<'_>,
) -> Result<Option<PullBaseline<'a>>> {
    let Some(runtime) = context.runtime_id.as_deref() else {
        return Ok(None);
    };
    if !pulls_the_export(args)? {
        return Ok(None);
    }
    let chosen = chosen_services(args)?;
    let project = crate::cli::ProjectSourceArgs {
        project_root: args.project_root.clone(),
        src_root: args.src_dir.clone(),
    };
    let input = plain_push_input(&PushEditorChangesArgs::new(project, args.bridge.clone()))?;
    if chosen.is_some() {
        let held = bridge.verified_full_pushes.lock_recover();
        let packages = held.get(runtime).map(|held| &held.input[LINKED_PACKAGES]);
        if packages.is_some_and(|packages| *packages != input[LINKED_PACKAGES]) {
            return Ok(None);
        }
    }
    let mut held = take_baseline(context, bridge, &input);
    let unsent = match held.as_mut() {
        Some(entry) => entry.unsent(args)?,
        None => None,
    };
    if let Some(chosen) = &chosen {
        let planned = match unsent {
            Some(unsent) => pull_of_chosen(
                context,
                bridge,
                (args, chosen),
                (&mut held, unsent),
                pending,
            ),
            None => Ok(None),
        };
        if let Some(entry) = held {
            hold_again(bridge, runtime, entry);
        }
        return planned;
    }
    if let Some(unsent) = unsent.filter(|unsent| unsent.is_empty() || !args.replace_local) {
        let (mut state, mut switched) = (None, false);
        if let Some(entry) = held.as_ref() {
            pin_edit_runtime(context, bridge)?;
            let mut asked = entry.where_studio_moved();
            let as_pulled = match &entry.sourcemap {
                Some(_) => entry.left.files.is_empty() || entry.held_back.is_some(),
                None => (entry.pulled.as_ref())
                    .is_some_and(|pulled| pulled.sourcemap_beside().is_some()),
            };
            if as_pulled {
                asked["verifyPushProof"] = entry.proof.clone();
                asked["retainSeconds"] = json!(BASELINE_IDLE.as_secs());
                asked["recordSyncCompletion"] = json!(true);
            }
            let mut told = pending.beside(bridge, runtime, asked)?;
            let unchanged = as_pulled && proof_matches(&told);
            if !unchanged && told["pushProofScope"].is_null() {
                // An older plugin answers only whether it holds the proof.
                told = pending.beside(bridge, runtime, entry.where_studio_moved())?;
            }
            switched = entry.switched(&told);
            state = (!unchanged || switched).then_some(told);
        }
        if state.is_none()
            && let Some(mut entry) = held.take()
        {
            // Studio still holds the proof it held when it and these files
            // were one, and the files are still those files: a capture would
            // find nothing to write.
            entry.renew();
            log_global(5, format_args!("[renium] baseline: pull unchanged"));
            bridge
                .verified_full_pushes
                .lock_recover()
                .insert(runtime.to_string(), entry);
            return Ok(Some(PullBaseline::Unchanged(unsent)));
        }
        let scoped = match switched {
            true => Ok(None),
            false => plan_scoped_pull(context, bridge, &mut held, (None, None), state),
        };
        match scoped {
            Ok(Some(mut scoped)) => {
                let root = Path::new(&context.root);
                scoped.moved.referred_in_unsent(root, &unsent)?;
                scoped.edited = services_of(context, &unsent);
                scoped.unsent = unsent;
                return Ok(Some(PullBaseline::Scoped(Box::new(scoped))));
            }
            Ok(None) => {}
            Err(error) => log_global(
                5,
                format_args!("[renium] baseline: pull not scoped: {error:#}"),
            ),
        }
    }
    let services = sync_services();
    let mut previous = held.as_mut().and_then(|entry| entry.relay.take());
    let mut relay = None;
    let (guard, state) = current_studio_change_guard_verifying(
        context,
        bridge,
        Some(services.as_slice()),
        held.as_ref().map(|entry| &entry.proof),
        |state| {
            super::push_flow::arm_native_attribute_relay(
                state,
                bridge,
                &services,
                &mut previous,
                &mut relay,
            )?;
            Ok(())
        },
    )?;
    if state["nativeRelayContinued"] == true {
        relay = previous.take();
    }
    let mut release =
        StudioTrackingGuardRelease::new(bridge, &guard.runtime_id, guard.tracking_guard_id.clone());
    release.proof = told_proof(&state);
    if release.proof.is_some() {
        pending.told(state);
    } else {
        let asked = json!({ "start": false, "capturePushProof": true });
        release.proof = told_proof(&pending.beside(bridge, &guard.runtime_id, asked)?);
    }
    Ok(Some(PullBaseline::Capture(Box::new(PullLease {
        guard,
        release,
        root: args.project_root.clone(),
        input,
        relay,
    }))))
}

fn services_of(context: &BoundContext, paths: &BTreeSet<PathBuf>) -> BTreeSet<String> {
    let paths = paths.iter().cloned().collect();
    BTreeSet::from_iter(services_for_snapshot_paths(context, &paths))
}

/// How a pull of the services `chosen` goes by the baseline `held` beside the
/// files `unsent`: it takes what Studio moved there and leaves the rest to a
/// later one. `None` where a capture of these services tells more.
fn pull_of_chosen<'a>(
    context: &BoundContext,
    bridge: &BridgeServer,
    (args, chosen): (&crate::cli::PullArgs, &BTreeSet<String>),
    (held, unsent): (&mut Option<VerifiedFullPush>, BTreeSet<PathBuf>),
    pending: &mut crate::automation::runtime::PendingChanges<'_>,
) -> Result<Option<PullBaseline<'a>>> {
    let (Some(entry), Some(runtime)) = (held.as_ref(), context.runtime_id.as_deref()) else {
        return Ok(None);
    };
    let files = ScopeSet::new(&crate::snapshot::export::service_publish_paths(
        &args.project_root,
        &bound_context::source_dir(context)?,
        &Vec::from_iter(chosen.iter().cloned()),
    )?);
    let edited = services_of(context, &unsent);
    let told = (unsent.iter())
        .filter(|path| files.contains(path))
        .cloned()
        .collect::<BTreeSet<_>>();
    if args.replace_local && !told.is_empty() {
        return Ok(None);
    }
    pin_edit_runtime(context, bridge)?;
    // A new proof would retire the one the next push asks for.
    let state = pending.beside(bridge, runtime, moved_since_request(entry.since()))?;
    let scope = match state["pushProofMatches"] == true {
        true => ProofScope::nowhere(),
        false => ProofScope::parse(&state["pushProofScope"]),
    };
    let moved = match entry.moved(context, scope)? {
        Ok(moved) => moved.referred_in(&entry.project)?,
        Err(reason) => {
            log_global(
                5,
                format_args!("[renium] baseline: pull not scoped: {reason}"),
            );
            return Ok(None);
        }
    };
    let (left, left_beside) =
        (entry.left.files.keys()).partition::<Vec<_>, _>(|path| files.contains(path));
    if left.is_empty() && moved.captured().is_disjoint(chosen) {
        log_global(
            5,
            format_args!("[renium] baseline: pull unchanged in its services"),
        );
        crate::snapshot::export::note_sync_completion(bridge);
        return Ok(Some(PullBaseline::Unchanged(told)));
    }
    if !left_beside.is_empty() {
        return Ok(None);
    }
    let scoped = plan_scoped_pull(context, bridge, held, (None, Some(chosen)), None)?;
    let Some(mut scoped) = scoped else {
        return Ok(None);
    };
    let services = scoped.moved.services.len();
    (scoped.moved).referred_in_unsent(&args.project_root, &unsent)?;
    if scoped.moved.services.len() > services {
        *held = Some(scoped.into_held());
        return Ok(None);
    }
    (scoped.unsent, scoped.edited) = (told, edited);
    Ok(Some(PullBaseline::Scoped(Box::new(scoped))))
}

impl PullLease<'_> {
    /// Keeps the files `published` wrote as the baseline when Studio held the
    /// proof from before the capture until now.
    pub(crate) fn keep(
        mut self,
        published: &mut crate::snapshot::export::PublishedProjectChanges,
        live: bool,
    ) -> Result<()> {
        let not_kept = |reason: &str| {
            log_global(
                5,
                format_args!("[renium] baseline: not kept after pull: {reason}"),
            );
        };
        let Some(proof) = self.release.proof.clone() else {
            not_kept("Studio gave no proof");
            return Ok(());
        };
        if !published.tells_all_of_studio() || live && !published.preserved.is_empty() {
            not_kept("the pull kept files back");
            return Ok(());
        }
        let written = match published.take_whole(live) {
            Some(written) => written,
            None => capture_snapshot(&self.root, &published.publish_paths)?,
        };
        let Some(project) = published.as_studio_has(written) else {
            not_kept("the files changed after the pull wrote them");
            return Ok(());
        };
        let bridge = self.release.bridge;
        release_tracking_lease(bridge, &self.guard, &mut self.release, json!({}))?;
        if self.release.retained_proof.as_ref() != Some(&proof) || !self.release.studio_unchanged {
            not_kept("Studio changed during the pull");
            return Ok(());
        }
        if self.relay.is_none() && !self.release.retained_proof_local {
            not_kept("no native attribute guard");
            return Ok(());
        }
        // The capture came after the proof, and Studio held that proof with
        // no tracked change until the files were written and read back as the
        // publish left them: the files hold what Studio holds at this proof.
        let mut entry = VerifiedFullPush {
            connections: bridge.runtime_connection_signature(&self.release.runtime_id),
            input: self.input,
            project,
            paths: published.publish_paths.clone(),
            proof,
            expires: Instant::now() + BASELINE_IDLE,
            sourcemap: settled_sourcemap(published, None),
            pulled: None,
            left: LeftAlone::default(),
            held_back: None,
            relay: self.relay,
        };
        if let Some(held) = published.held_at_pull.take() {
            entry.hold_back(held, PathMap::new());
        }
        keep_baseline(bridge, &self.release.runtime_id, entry, "pull");
        Ok(())
    }
}

/// Whether `files` holds exactly what a publish left at its paths.
pub(crate) fn publish_settled(
    files: &ProjectSnapshot,
    settled: &PathMap<PublishEntryState>,
) -> bool {
    let settled = settled
        .iter()
        .filter(|(path, _)| !derived_project_path(path))
        .collect::<Vec<_>>();
    settled.len() == files.entries.len()
        && settled.par_iter().all(|(path, state)| {
            files
                .entries
                .get(*path)
                .is_some_and(|entry| **state == entry_publish_state(entry))
        })
}

/// What Studio holds against a held proof, as the plugin answers: the
/// services it moved in, each with the instances touched since the proof,
/// or why it cannot say.
#[derive(Debug, PartialEq)]
pub(crate) enum ProofScope {
    Unknown(String),
    Services {
        services: BTreeSet<String>,
        touched: BTreeMap<String, Option<Vec<TouchedInstance>>>,
        values_only: BTreeSet<String>,
    },
}

/// An instance touched since a proof, by where it stands now: its `values`,
/// its `subtree`, or the set of its `children`. At the service itself, the
/// instances that `came` to it or are `gone` from it, or `left` where an old
/// place is unknown. The daemon logs these.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct TouchedInstance {
    pub(crate) path_segments: Vec<String>,
    pub(crate) path_ordinals: Vec<u64>,
    pub(crate) kind: String,
    /// What changed of a `values` instance, where Studio named it.
    pub(crate) fields: Option<TouchedFields>,
    /// Where a `subtree` instance stands.
    pub(crate) place: Option<TouchedPlace>,
    /// The debug ids of what came or left.
    pub(crate) debug_ids: Vec<String>,
}

/// An instance and its parent by their debug ids, and when it arrived there
/// among the others that did, unless only its name changed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TouchedPlace {
    pub(crate) debug_id: String,
    pub(crate) parent_debug_id: String,
    pub(crate) arrived: Option<u64>,
}

/// What changed of an instance whose values alone changed: its properties by
/// the names Studio announced them under, its attributes, its tags; with the
/// instance's debug id.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TouchedFields {
    pub(crate) debug_id: String,
    pub(crate) properties: Vec<String>,
    pub(crate) attributes: bool,
    pub(crate) tags: bool,
}

pub(crate) struct ProofBulkScope {
    pub(crate) services: BTreeSet<String>,
    pub(crate) values_only: BTreeSet<String>,
    pub(crate) changed_class_properties: BTreeMap<String, Vec<(String, String)>>,
    pub(crate) expected_terrain_digest: Option<String>,
    pub(crate) terrain_differs: bool,
    pub(crate) terrain_only_workspace: bool,
}

impl ProofBulkScope {
    pub(crate) fn parse(answer: &Value) -> Option<Self> {
        if answer.get("unknown").and_then(Value::as_str).is_some() {
            return None;
        }
        let services = answer["services"]
            .as_array()?
            .iter()
            .map(|value| value.as_str().map(str::to_string))
            .collect::<Option<BTreeSet<_>>>()?;
        let values_only = answer["valuesOnly"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, flag)| flag.as_bool() == Some(true))
            .map(|(service, _)| service.clone())
            .collect();
        let mut changed_class_properties = BTreeMap::new();
        if let Some(map) = answer["changedClassProps"].as_object() {
            for (service, class_map) in map {
                let Some(obj) = class_map.as_object() else {
                    continue;
                };
                let mut pairs = Vec::new();
                for (class_name, list) in obj {
                    let Some(arr) = list.as_array() else {
                        continue;
                    };
                    for value in arr {
                        if let Some(prop) = value.as_str() {
                            pairs.push((class_name.clone(), prop.to_string()));
                        }
                    }
                }
                if !pairs.is_empty() {
                    changed_class_properties.insert(service.clone(), pairs);
                }
            }
        }
        let expected_terrain_digest = answer["expectedTerrainDigest"]
            .as_str()
            .filter(|digest| !digest.is_empty())
            .map(str::to_string);
        let terrain_differs = answer["terrainDiffers"].as_bool().unwrap_or(false);
        let terrain_only_workspace = answer["terrainOnlyWorkspace"].as_bool().unwrap_or(false);
        Some(Self {
            services,
            values_only,
            changed_class_properties,
            expected_terrain_digest,
            terrain_differs,
            terrain_only_workspace,
        })
    }
}

impl ProofScope {
    /// Studio holds the proof.
    pub(crate) fn nowhere() -> Self {
        Self::Services {
            services: BTreeSet::new(),
            touched: BTreeMap::new(),
            values_only: BTreeSet::new(),
        }
    }

    pub(crate) fn parse(answer: &Value) -> Self {
        if let Some(reason) = answer["unknown"].as_str() {
            return Self::Unknown(reason.to_string());
        }
        let Some(services) = answer["services"].as_array().and_then(|services| {
            services
                .iter()
                .map(Value::as_str)
                .collect::<Option<Vec<_>>>()
        }) else {
            return Self::Unknown("Studio gave no scoped answer".to_string());
        };
        let touched = answer["touched"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(service, entries)| (service.clone(), touched_instances(entries)))
            .collect();
        let values_only = answer["valuesOnly"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, flag)| flag.as_bool() == Some(true))
            .map(|(service, _)| service.clone())
            .collect();
        Self::Services {
            services: services.into_iter().map(str::to_string).collect(),
            touched,
            values_only,
        }
    }
}

/// A service's touched instances, or `None` for the whole service.
fn touched_instances(entries: &Value) -> Option<Vec<TouchedInstance>> {
    entries
        .as_array()?
        .iter()
        .map(|entry| {
            Some(TouchedInstance {
                path_segments: serde_json::from_value(entry["pathSegments"].clone()).ok()?,
                path_ordinals: serde_json::from_value(entry["pathOrdinals"].clone()).ok()?,
                kind: entry["kind"].as_str()?.to_string(),
                fields: touched_fields(entry),
                place: touched_place(entry),
                debug_ids: match &entry["debugIds"] {
                    Value::Null => Vec::new(),
                    ids => string_list(ids)?,
                },
            })
        })
        .collect()
}

/// A list of strings; Studio writes an empty one as an empty table.
pub(super) fn string_list(list: &Value) -> Option<Vec<String>> {
    match list {
        Value::Object(empty) if empty.is_empty() => Some(Vec::new()),
        list => serde_json::from_value(list.clone()).ok(),
    }
}

fn touched_place(entry: &Value) -> Option<TouchedPlace> {
    Some(TouchedPlace {
        debug_id: entry["debugId"].as_str()?.to_string(),
        parent_debug_id: entry["parentDebugId"].as_str()?.to_string(),
        arrived: entry["arrived"].as_u64(),
    })
}

fn touched_fields(entry: &Value) -> Option<TouchedFields> {
    Some(TouchedFields {
        debug_id: entry["debugId"].as_str()?.to_string(),
        properties: string_list(&entry["properties"])?,
        attributes: entry["attributes"].as_bool()?,
        tags: entry["tags"].as_bool()?,
    })
}

fn log_touched(touched: &BTreeMap<String, Option<Vec<TouchedInstance>>>) {
    for (service, instances) in touched {
        let Some(instances) = instances else {
            log_global(
                5,
                format_args!("[renium] baseline: touched {service}: whole"),
            );
            continue;
        };
        let count = |kind: &str| {
            instances
                .iter()
                .filter(|instance| instance.kind == kind)
                .count()
        };
        let members = |kind: &str| {
            (instances.iter())
                .filter(|instance| instance.kind == kind)
                .map(|instance| instance.debug_ids.len())
                .sum::<usize>()
        };
        log_global(
            5,
            format_args!(
                "[renium] baseline: touched {service}: {} values ({} named), {} subtree, {} children, {} came, {} gone, {} left",
                count("values"),
                instances
                    .iter()
                    .filter(|instance| instance.fields.is_some())
                    .count(),
                count("subtree"),
                count("children"),
                members("came"),
                members("gone"),
                members("left")
            ),
        );
    }
}

/// The service of the instances that the store at `path` holds, if it is one.
pub(super) fn service_of_store(path: &Path) -> Option<String> {
    let target = crate::project::storage::store_target(path).filter(|_| is_store_path(path));
    target.map(|mut target| target.swap_remove(0))
}

/// Whether a pull stopped because something came from other stores, all of
/// them of `services`.
fn came_from_within(error: &anyhow::Error, services: &BTreeSet<String>) -> bool {
    let unread = error.downcast_ref::<crate::snapshot::export::CameFromUnread>();
    unread.is_some_and(|unread| {
        let mut stores = unread.0.iter().filter_map(|store| service_of_store(store));
        stores.all(|service| services.contains(&service))
    })
}

/// The stores a project holds, each with its service.
fn held_stores(project: &ProjectSnapshot) -> Vec<(String, &PathBuf, &SnapshotEntry)> {
    (project.entries.iter())
        .filter_map(|(path, entry)| Some((service_of_store(path)?, path, entry)))
        .collect()
}

pub(crate) fn structural_changes_from_touched(
    paths_moved: &BTreeSet<String>,
    touched: &BTreeMap<String, Option<Vec<TouchedInstance>>>,
) -> StructuralChanges {
    const LOCK: &str = "__Renium_SessionLock";
    let of_service = |service: &String| -> Option<Vec<StructuralPathChange>> {
        let mut changes = Vec::new();
        for entry in touched.get(service)?.as_ref()? {
            let path = entry.path_segments.as_slice();
            if path.first() != Some(service) {
                return None;
            }
            let (parent, child) = match entry.kind.as_str() {
                "values" => match path.iter().position(|segment| segment == LOCK) {
                    None => continue,
                    Some(0) => return None,
                    Some(at) => (&path[..at], Some(LOCK.to_string())),
                },
                "subtree" => match path.split_last()? {
                    (_, []) => return None,
                    (last, parent) => (parent, Some(last.clone())),
                },
                "children" => (path, None),
                "came" | "gone" => continue,
                _ => return None,
            };
            changes.push(StructuralPathChange::Children {
                parent: parent.to_vec(),
                child_names: child.map(|name| BTreeSet::from([name])),
            });
        }
        (!changes.is_empty()).then_some(changes)
    };
    (paths_moved.iter())
        .map(|service| {
            let changes = of_service(service).unwrap_or_else(StructuralPathChange::whole);
            (service.clone(), changes)
        })
        .collect()
}

/// The services with a store that names a target of `changes` by its path, as
/// one does in another store than its own.
pub(crate) fn referring_services_for_changes(
    project: &ProjectSnapshot,
    changes: &StructuralChanges,
) -> Result<BTreeSet<String>> {
    let mut needles = Vec::new();
    for (service, service_changes) in changes {
        for change in service_changes {
            change.append_needles(service, &mut needles);
        }
    }
    if needles.is_empty() {
        return Ok(BTreeSet::new());
    }
    let stores = held_stores(project);
    let has_several = |service: &String| {
        let mut of_service = stores.iter().filter(|(name, ..)| name == service);
        of_service.nth(1).is_some()
    };
    let several = (changes.keys())
        .filter(|service| has_several(service))
        .collect::<BTreeSet<_>>();
    let referring = (stores.into_par_iter())
        .filter(|(service, ..)| !changes.contains_key(service) || several.contains(service))
        .map(|(service, _, entry)| {
            let SnapshotEntry::File(bytes) = entry else {
                return Ok(Some(service));
            };
            let refers =
                SettingsBytecode::has_reference_path_matching(bytes, &needles, |segments| {
                    let target = segments.first();
                    (target.zip(target.and_then(|service| changes.get(service)))).is_some_and(
                        |(service, changes)| {
                            (changes.iter())
                                .any(|change| change.matches_ref_path(service, segments))
                        },
                    )
                })?;
            Ok(refers.then_some(service))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(referring.into_iter().flatten().collect())
}

/// Puts what a scoped publish left under its paths in place of what the
/// held files hold there.
pub(crate) fn rescope(held: &mut ProjectSnapshot, written: ProjectSnapshot, paths: &[PathBuf]) {
    let scope = ScopeSet::new(paths);
    held.entries.retain(|path, _| !scope.contains(path));
    held.entries.extend(written.entries);
}

/// What Studio did since a scoped pull's proof, as its publication sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScopedPremise {
    /// Studio still holds the proof.
    Held,
    /// Studio moved only where the pull captures, references to it
    /// included: the pull publishes and keeps no baseline.
    Inside,
    /// Studio moved elsewhere, or cannot say where: the pull publishes
    /// nothing and a whole pull runs instead.
    False,
}

/// The proof a pull took before its capture, which Studio still held when it
/// was asked after that, and keeps since: what it changes later comes with the
/// next pull.
#[derive(Clone, Copy)]
pub(crate) struct KeptProof {
    /// By listeners of its own, not by those of the native relay.
    is_local: bool,
}

impl KeptProof {
    /// Asks whether Studio still holds `proof` and to keep it if so, or else
    /// where it moved since.
    pub(super) fn request(proof: Option<&Value>) -> Value {
        json!({"start": false, "verifyPushProof": proof, "scopePushProof": proof.is_some(),
            "retainPushProof": proof, "retainSeconds": BASELINE_IDLE.as_secs()})
    }

    /// What the answer `state` to that says.
    pub(super) fn told(state: &Value, proof: Option<&Value>) -> Option<Self> {
        (proof.is_some() && state.get("retainedPushProof") == proof).then(|| Self {
            is_local: state["retainedPushProofLocal"] == true,
        })
    }
}

/// The services among `services` where Studio may have moved what another
/// store refers to. A store writes a reference by its target's path, sibling
/// ordinals, export and identity; values alone (properties but a name, a
/// parent or Archivable, attributes, tags, script buffers, voxels) move none,
/// but for the attribute that makes a folder named as the session lock one,
/// which leaves it out of the export.
#[cfg(test)]
pub(crate) fn paths_moved_in(
    services: &BTreeSet<String>,
    touched: &BTreeMap<String, Option<Vec<TouchedInstance>>>,
) -> BTreeSet<String> {
    paths_moved_in_with(services, touched, &BTreeSet::new())
}

pub(crate) fn paths_moved_in_with(
    services: &BTreeSet<String>,
    touched: &BTreeMap<String, Option<Vec<TouchedInstance>>>,
    values_only: &BTreeSet<String>,
) -> BTreeSet<String> {
    services
        .iter()
        .filter(|service| {
            !values_only.contains(*service)
                && !touched
                    .get(*service)
                    .and_then(Option::as_ref)
                    .is_some_and(|instances| {
                        !instances.is_empty()
                            && instances.iter().all(|instance| {
                                instance.kind == "values"
                                    && !instance
                                        .path_segments
                                        .iter()
                                        .any(|segment| segment == "__Renium_SessionLock")
                            })
                    })
        })
        .cloned()
        .collect()
}

/// The premise of a pull scoped to `scope` once Studio moved as `now`
/// says since its proof.
pub(crate) fn scoped_premise(
    now: &ProofScope,
    scope: &BTreeSet<String>,
    project: &ProjectSnapshot,
) -> Result<ScopedPremise> {
    let ProofScope::Services {
        services,
        touched,
        values_only,
    } = now
    else {
        return Ok(ScopedPremise::False);
    };
    Ok(
        if services.is_subset(scope)
            && referring_services_for_changes(
                project,
                &structural_changes_from_touched(
                    &paths_moved_in_with(services, touched, values_only),
                    touched,
                ),
            )?
            .is_subset(scope)
        {
            ScopedPremise::Inside
        } else {
            ScopedPremise::False
        },
    )
}

/// The baseline a scoped pull keeps, from the files under its publish paths
/// as read back: the held files with those in their place. The capture came
/// after the pull's proof and Studio held that proof until the files were
/// written, so the scoped services' files hold what Studio holds at it; every
/// other service's files hold what Studio held at the old proof, which
/// differs from this one only in the scoped services.
pub(crate) fn scoped_baseline(
    mut held: ProjectSnapshot,
    written: Option<ProjectSnapshot>,
    paths: &[PathBuf],
    premise: ScopedPremise,
) -> std::result::Result<ProjectSnapshot, &'static str> {
    if premise != ScopedPremise::Held {
        return Err("Studio changed during the pull");
    }
    let Some(written) = written else {
        return Err("the files changed after the pull wrote them");
    };
    rescope(&mut held, written, paths);
    Ok(held)
}

/// Captures and publishes the services `args` names.
fn export_scoped(
    args: &crate::cli::PullArgs,
    bridge: &BridgeServer,
    info: &crate::studio::bridge::BridgeInfoPayload,
    before_publish: crate::snapshot::export::BeforePublish<'_>,
) -> Result<crate::snapshot::export::PublishedProjectChanges> {
    #[cfg(test)]
    if let Some(exported) = super::push_flow_tests::export(before_publish.1) {
        return exported;
    }
    crate::snapshot::export::export_pull_checked(args, bridge, info, before_publish)
}

/// A pull of the services Studio moved in since the held baseline, with
/// those whose stores refer into them.
pub(crate) struct ScopedPull {
    held: VerifiedFullPush,
    /// The proof Studio took under the held one's observation before the
    /// capture, which the new baseline stands on.
    proof: Value,
    /// Where Studio moved between the two proofs.
    moved: StudioMoved,
    /// Whether a live session pulls: what Studio changes meanwhile comes with
    /// its next pull, and it observes Studio itself.
    live: bool,
    /// Whether what stands beside the pull is known where Studio's switches
    /// hold something back, which a live session does not hear of.
    tells_all: bool,
    /// Whether these switches are still as they were at the last sync of the
    /// live session that pulls.
    holds_as_before: bool,
    /// The files that hold something else than the held baseline says, of
    /// those the pull is for: edits that Studio did not take.
    unsent: BTreeSet<PathBuf>,
    /// The services of all such files.
    edited: BTreeSet<String>,
}

/// What a live session heard of Studio since its last sync.
pub(crate) struct LiveChanges<'a> {
    pub(crate) services: &'a [String],
    /// Whether something another store may refer to took another place.
    pub(crate) paths_moved: bool,
}

/// Has Studio take a new proof under the held proof's observation and, where
/// it can say which services moved between the two, plans a pull of those: in
/// a `live` session of those it changed, whatever Studio can say, and for a
/// pull of `chosen` services what moved in these. `told` is what Studio said to
/// that, where it was asked already.
pub(crate) fn plan_scoped_pull(
    context: &BoundContext,
    bridge: &BridgeServer,
    held: &mut Option<VerifiedFullPush>,
    (live, chosen): (Option<&LiveChanges<'_>>, Option<&BTreeSet<String>>),
    told: Option<Value>,
) -> Result<Option<ScopedPull>> {
    let (Some(entry), Some(runtime)) = (held.as_ref(), context.runtime_id.as_deref()) else {
        return Ok(None);
    };
    let state = match told {
        Some(told) => told,
        None => {
            let mut asked = entry.where_studio_moved();
            if chosen.is_some() {
                // What moved elsewhere counts from it on.
                asked["pulledPushProof"] = entry.since().clone();
            }
            studio_change_state(bridge, runtime, asked)?
        }
    };
    let not_scoped = |reason: &str| {
        log_global(
            5,
            format_args!("[renium] baseline: pull not scoped: {reason}"),
        );
    };
    let scope = ProofScope::parse(&state["pushProofScope"]);
    let laying = crate::app::profile::span("where Studio moved");
    let mut tells_all = !entry.proof.is_null() || HeldBack::told(&state).is_none();
    let mut moved = match entry.moved(context, scope)? {
        Ok(moved) => moved,
        Err(reason) => {
            not_scoped(&reason);
            tells_all = HeldBack::told(&state).is_none();
            if live.is_none() {
                return Ok(None);
            }
            (entry.moved(context, ProofScope::nowhere())?).map_err(anyhow::Error::msg)?
        }
    };
    if let Some(live) = live {
        for service in live.services {
            // With a switch on, one that a push changed can be among them without
            // a word of Studio's.
            if !tells_all || !moved.services.contains(service) {
                moved.as_a_whole(service, live.paths_moved);
            }
        }
    } else if let Some(switches) = HeldBack::told(&state).filter(|_| chosen.is_none())
        && !moved.paths_moved.is_empty()
    {
        let last = pair_state(context, bridge)?.state;
        for service in switches.read_together(&last, &moved.paths_moved) {
            moved.as_a_whole(&service, true);
        }
    }
    log_touched(&moved.touched);
    drop(laying);
    let referring = crate::app::profile::span("stores referring to it");
    let moved = match chosen {
        None => moved.referred_in(&entry.project)?,
        Some(chosen) => match moved.only_in(chosen, &entry.project)? {
            Ok(moved) => moved,
            Err(reason) => {
                not_scoped(reason);
                return Ok(None);
            }
        },
    };
    drop(referring);
    let proof = state["verifiedPushProof"].clone();
    if proof.is_null() && live.is_none() {
        not_scoped("Studio gave no new proof");
        return Ok(None);
    }
    let services = moved.captured();
    if services.len() >= sync_services().len() && live.is_none() {
        not_scoped("it covers every service");
        return Ok(None);
    }
    let list =
        |services: &BTreeSet<String>| services.iter().cloned().collect::<Vec<_>>().join(", ");
    log_global(
        5,
        format_args!(
            "[renium] baseline: pull scoped to [{}]: Studio moved [{}], values only in [{}], stores referring to the rest [{}]",
            list(&services),
            list(&moved.services),
            list(&(&moved.services - &moved.paths_moved)),
            list(&moved.referring)
        ),
    );
    let live = live.is_some();
    Ok(held.take().map(|held| ScopedPull {
        holds_as_before: live && !held.switched(&state),
        held,
        proof,
        moved,
        live,
        tells_all,
        unsent: BTreeSet::new(),
        edited: BTreeSet::new(),
    }))
}

impl ScopedPull {
    /// Whether the held files hold a PackageLink in the store of a service
    /// the pull writes.
    pub(crate) fn holds_package_link(&self) -> Result<bool> {
        let services = self.moved.captured();
        for (service, _, store) in held_stores(&self.held.project) {
            if services.contains(&service) && super::merge::holds_package_link(Some(store))? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The baseline the pull was planned over, for a pull that does not run.
    pub(crate) fn into_held(self) -> VerifiedFullPush {
        self.held
    }

    /// Publishes what the instances Studio touched tell, with a capture of the
    /// services they do not, checking before that Studio moved nowhere else
    /// since the proof; `None`, having written nothing, where it did.
    /// `files_held` checks the files under
    /// the services' folders and stores before a publish of services too; an
    /// error from it publishes nothing.
    pub(crate) fn run(
        mut self,
        context: &BoundContext,
        bridge: &BridgeServer,
        info: &crate::studio::bridge::BridgeInfoPayload,
        args: &mut crate::cli::PullArgs,
        files_held: &mut dyn FnMut(&[PathBuf]) -> Result<()>,
    ) -> Result<Option<crate::snapshot::export::PublishedProjectChanges>> {
        let runtime = context
            .runtime_id
            .as_deref()
            .context("Studio context has no edit-mode runtime")?;
        self.held.exchange_left();
        let (studio, sent) = (self.held).as_pulled(context, bridge, &mut self.moved)?;
        let pulled = crate::snapshot::export::service_publish_paths(
            Path::new(&context.root),
            &bound_context::source_dir(context)?,
            &self.moved.captured().into_iter().collect::<Vec<_>>(),
        )?;
        let releasing = crate::app::profile::span("touched instances taken");
        let state = pair_state(context, bridge)?.state;
        let in_studios_order = |read: &[PathBuf]| {
            keep_order(&state, &BTreeMap::new(), |path| {
                read.iter().any(|at| at == path)
            })
        };
        let known = self.held.held_since().filter(|_| self.holds_as_before);
        let mut studio = studio;
        for (path, now) in known.iter().flat_map(|known| &known.studio) {
            let then = studio
                .as_mut()
                .and_then(|studio| studio.entries.get_mut(path));
            if let (Some(SnapshotEntry::File(then)), Some(SnapshotEntry::File(now))) = (then, now)
                && crate::settings::bytecode::blocks::same_structure_frame(then, now)
            {
                *then = now.clone();
            }
        }
        let studio = studio.as_ref().unwrap_or(&self.held.project);
        let mut taken = self.touched_stores((bridge, runtime), args, (studio, &sent))?;
        // What the switches of Studio's panel keep of a script that came or left
        // is told beside all that its service holds.
        let moves_script = |store: &TouchedStore| {
            store.now.is_none() || !self.held.project.entries.contains_key(&store.path)
        };
        if (args.guard.as_ref()).is_some_and(|guard| guard.switches().is_some())
            && taken.stores.iter().any(moves_script)
        {
            taken = TouchedStores::none(self.moved.captured());
        }
        let read = taken.stores.iter().map(|store| store.path.clone());
        let mut read = read.collect::<Vec<_>>();
        // A push may have sent all of what Studio touched, or Studio has nothing
        // left there of what its switches held back.
        let (files, left) = (&self.held.project.entries, &mut self.held.left);
        (taken.stores).retain(|store| match files.get(&store.path) {
            Some(SnapshotEntry::File(held)) if Some(held) == store.now.as_ref() => {
                left.told.remove(&store.path);
                if let Some(there) = left.files.get_mut(&store.path) {
                    *there = Some(SnapshotEntry::File(held.clone()));
                }
                false
            }
            _ => true,
        });
        if let Some(known) = known {
            let is_there = |store: &TouchedStore| {
                (store.now.as_ref()).is_some_and(|now| known.is_there(&store.path, now))
            };
            (taken.stores).retain(|store| !is_there(store));
        }
        let apart = args.guard.as_ref().map(PullGuard::stores_apart);
        let apart = self.moved.went_between(apart.unwrap_or_default());
        taken = taken.together((&apart, &read), (&self.moved, &self.held.project))?;
        read.retain(|path| !taken.is_whole(path));
        let mut held_back = self.left_to_studio(args, &mut taken.stores)?;
        let with_edits = std::mem::take(&mut self.edited);
        let edited = |stores: &[TouchedStore]| {
            let moved = stores.iter().map(|store| &store.service);
            moved
                .filter(|service| with_edits.contains(*service))
                .cloned()
                .collect::<BTreeSet<_>>()
        };
        drop(releasing);
        // What is written over is looked at anew.
        stop_listing();
        if taken.whole.is_empty() {
            let stores = (&taken.stores[..], &edited(&taken.stores));
            let pulled = match pull_instance_stores(args, &self.held.project, stores, bridge) {
                // Another store of a service that the pull reads: whole it has both.
                Err(error) if came_from_within(&error, &self.moved.captured()) => None,
                pulled => pulled?,
            };
            match pulled {
                Some(mut published) => {
                    published.leave_to_studio(held_back);
                    in_studios_order(&read)?;
                    let (held, root) = ((taken.premise, taken.kept), &args.project_root);
                    drop(taken);
                    let unsent = std::mem::take(&mut self.unsent);
                    if let Err(error) = self.keep((bridge, runtime), root, &mut published, held) {
                        log_global(
                            5,
                            format_args!(
                                "[renium] baseline: not kept after instance pull: {error:#}"
                            ),
                        );
                    }
                    published.kept_beside(unsent);
                    return Ok(Some(published));
                }
                None => {
                    read.clear();
                    held_back = None;
                    taken = TouchedStores::none(self.moved.captured());
                }
            }
        }
        let TouchedStores { stores, whole, .. } = taken;
        let edited = edited(&stores);
        let (mut premise, mut kept) = (ScopedPremise::False, None);
        let mut check = || -> Result<()> {
            if self.live {
                premise = ScopedPremise::Held;
                return files_held(&pulled);
            }
            let proof = Some(&self.proof);
            let state = studio_change_state(bridge, runtime, KeptProof::request(proof))?;
            kept = KeptProof::told(&state, proof);
            premise = if state["pushProofMatches"] == true {
                ScopedPremise::Held
            } else {
                scoped_premise(
                    &ProofScope::parse(&state["pushProofScope"]),
                    &whole,
                    &self.held.project,
                )?
            };
            if premise == ScopedPremise::False {
                bail!("Studio moved outside the scoped services during the pull");
            }
            files_held(&pulled)
        };
        let every_service = std::mem::replace(&mut args.services, whole.iter().cloned().collect());
        let files = &self.held.project;
        let mut beside = |stage: &mut ExportProjectStage| {
            stage_instance_stores(args, files, (&stores, &edited), stage)
        };
        let result = export_scoped(args, bridge, info, (&mut beside, &mut check));
        args.services = every_service;
        let published = match result {
            Err(error) if premise == ScopedPremise::False && !self.live => {
                log_global(
                    5,
                    format_args!(
                        "[renium] baseline: scoped pull wrote nothing; a whole pull follows: {error:#}"
                    ),
                );
                return Ok(None);
            }
            result => result?,
        };
        in_studios_order(&read)?;
        let mut published = published;
        published.leave_to_studio(held_back);
        let unsent = std::mem::take(&mut self.unsent);
        let held = (premise, kept);
        if let Err(error) = self.keep((bridge, runtime), &args.project_root, &mut published, held) {
            log_global(
                5,
                format_args!("[renium] baseline: not kept after scoped pull: {error:#}"),
            );
        }
        published.kept_beside(unsent);
        Ok(Some(published))
    }

    /// Takes the stores out of `stores` that the files have as the last sync
    /// does and that the switches of Studio's panel keep as they are: what
    /// Studio has there is held back.
    fn left_to_studio(
        &self,
        args: &crate::cli::PullArgs,
        stores: &mut Vec<TouchedStore>,
    ) -> Result<Option<HeldAtPull>> {
        let switches = args.guard.as_ref().and_then(|guard| guard.switches());
        let Some(switches) = switches.filter(|_| !stores.is_empty()) else {
            return Ok(None);
        };
        let last = match (&args.last_sync, &args.pair_state) {
            (None, Some(last)) => last.files(),
            (last, _) => last.as_ref(),
        };
        let mut studio = HeldEntries::new();
        for store in std::mem::take(stores) {
            let files = match self.held.project.entries.get(&store.path) {
                Some(SnapshotEntry::File(files)) if !self.edited.contains(&store.service) => {
                    Some(files)
                }
                _ => None,
            };
            let is_synced = |files: &&FileBytes| {
                last.is_some_and(|last| last.digest(&store.path) == Some(files.sha256()))
            };
            match files.filter(is_synced).zip(store.now.as_ref()) {
                Some((files, now)) if switches.leaves(files, now)? => {
                    studio.insert(store.path, store.now.map(SnapshotEntry::File));
                }
                _ => stores.push(store),
            }
        }
        Ok((!studio.is_empty()).then_some(HeldAtPull { switches, studio }))
    }

    /// Keeps the held files with the scoped services' files as the publish
    /// left them as the baseline, on the proof taken before the capture,
    /// which Studio held after it and has `kept`. Where Studio moved beside the
    /// pull too, the held proof stays, and what the pull took counts as sent.
    fn keep(
        mut self,
        (bridge, runtime): (&BridgeServer, &str),
        root: &Path,
        published: &mut crate::snapshot::export::PublishedProjectChanges,
        (premise, mut kept): (ScopedPremise, Option<KeptProof>),
    ) -> Result<()> {
        let _span = crate::app::profile::span("baseline kept");
        let not_kept = |reason: &str| {
            log_global(
                5,
                format_args!("[renium] baseline: not kept after scoped pull: {reason}"),
            );
        };
        if !published.tells_all_of_studio() || self.live && !published.preserved.is_empty() {
            not_kept("the pull kept files back");
            return Ok(());
        }
        if !self.tells_all {
            not_kept("Studio's switches hold back something that is not known");
            return Ok(());
        }
        let held_paths = ScopeSet::new(&self.held.paths);
        if published
            .publish_paths
            .iter()
            .any(|path| !derived_project_path(path) && !held_paths.contains(path))
        {
            not_kept("the pull wrote outside the baseline's paths");
            return Ok(());
        }
        if !self.live {
            if premise == ScopedPremise::Held && kept.is_none() {
                // Nothing had to be captured.
                let proof = Some(&self.proof);
                let state = studio_change_state(bridge, runtime, KeptProof::request(proof))?;
                kept = KeptProof::told(&state, proof);
            }
            let Some(kept) = kept else {
                not_kept("Studio changed during the pull");
                return Ok(());
            };
            if self.held.relay.is_none() && !kept.is_local {
                not_kept("no native attribute guard");
                return Ok(());
            }
        }
        let written = capture_snapshot(root, &published.publish_paths)?;
        let mut held_back = self.held.held_since();
        let held = published
            .held_at_pull
            .iter()
            .flat_map(|held| held.studio.keys());
        let read = ScopeSet::new(published.publish_paths.iter().chain(held));
        if let Some(held) = &mut held_back {
            held.studio.retain(|path, _| !read.contains(path));
            let is_told = |path: &PathBuf| self.held.left.files.contains_key(path);
            if !self.moved.beside.is_empty() && !held.studio.keys().all(is_told) {
                not_kept("what Studio has beside it is not known");
                return Ok(());
            }
        }
        let mut told = PathMap::new();
        if let Some(held) = &held_back {
            told = (self.held).told_still(&held.studio, |path| !read.contains(path));
        }
        if let Some(held) = published.held_at_pull.take() {
            let beside = held_back.map(|held| held.studio);
            let studio = beside.into_iter().flatten().chain(held.studio).collect();
            held_back = Some(HeldAtPull { studio, ..held });
        }
        let before = (!self.moved.beside.is_empty()).then(|| self.held.project.clone());
        let project = match scoped_baseline(
            std::mem::take(&mut self.held.project),
            published.as_studio_has(written),
            &published.publish_paths,
            premise,
        ) {
            Ok(project) => project,
            Err(reason) => {
                not_kept(reason);
                return Ok(());
            }
        };
        let mut pulled = self.held.take_pulled();
        let prior_sourcemap = (pulled.as_mut()).map(|pulled| std::mem::take(&mut pulled.sourcemap));
        let sourcemap = settled_sourcemap(published, prior_sourcemap);
        let (proof, sourcemap, pulled) = match (before, pulled) {
            (None, _) => (self.proof, sourcemap, None),
            (Some(before), Some(mut pulled)) => {
                pulled.sourcemap = sourcemap.unwrap_or_default();
                let pulled = pulled.follow(&before, &project);
                (self.held.proof, None, Some(pulled))
            }
            (Some(_), None) => {
                not_kept("no pull is known that its other services count from");
                return Ok(());
            }
        };
        let mut entry = VerifiedFullPush {
            connections: bridge.runtime_connection_signature(runtime),
            input: self.held.input,
            project,
            paths: self.held.paths,
            proof,
            expires: Instant::now() + BASELINE_IDLE,
            sourcemap,
            pulled,
            left: LeftAlone::default(),
            held_back: None,
            relay: self.held.relay,
        };
        if let Some(held) = held_back {
            entry.hold_back(held, told);
        }
        keep_baseline(bridge, runtime, entry, "scoped pull");
        Ok(())
    }
}

#[path = "instance_pull.rs"]
pub(super) mod instance_pull;
#[path = "structure_pull.rs"]
pub(super) mod structure_pull;
pub(crate) use instance_pull::*;

#[derive(Clone, Default)]
pub(crate) struct ReconcilePushPlan {
    /// How the same-named siblings stand in Studio after it.
    pub(crate) order: StudiosOrder,
    pub(crate) initial_native_services: HashSet<String>,
    /// Those of them whose instances Studio has too.
    pub(crate) replaced_services: HashSet<String>,
    pub(crate) changed_paths: Vec<PathBuf>,
    /// Files of scripts that it makes or moves, which neither side was read for.
    pub(crate) unread: Vec<PathBuf>,
    /// As `Service/ID`: the stores number their instances alike.
    pub(crate) target_settings_ids: Vec<String>,
    pub(crate) recreated_settings_ids: HashSet<String>,
    /// The recreated identities by service: identities repeat across stores,
    /// so an unchanged instance of another service that shares the string is
    /// not created anew.
    pub(crate) recreated_instances: Arc<HashMap<String, HashSet<String>>>,
    /// The stores with an instance that differs in nothing and was not read,
    /// and that is sent for referring to one of them.
    pub(crate) unread_referrers: HashSet<PathBuf>,
    pub(crate) previous_class_names: HashMap<(String, String), String>,
    pub(crate) previous_paths: HashMap<(String, String), EditorInstancePath>,
    /// The identity Studio's capture gave each instance a previous path names,
    /// by service and merged identity. Studio resolves it before the path, so
    /// a sibling group whose capture order differs from Studio's child order
    /// still finds the right instance.
    pub(crate) previous_identities: HashMap<(String, String), String>,
    pub(crate) instance_deletes: Vec<EditorInstanceChange>,
    pub(crate) property_removals: Vec<EditorPropertyChange>,
    pub(crate) removed_joints: Vec<EditorPropertyChange>,
    pub(crate) geometry_properties: HashMap<(String, String), Vec<String>>,
    pub(crate) attribute_only_instances: HashSet<(String, String)>,
    pub(crate) in_place_instances: HashSet<(String, String)>,
    pub(crate) unchanged_native_root_properties: HashMap<(String, String), Vec<String>>,
    pub(crate) bulk_property_patches: Vec<crate::editor::types::EditorBulkPropertyPatch>,
    pub(crate) bulk_property_paths: Vec<PathBuf>,
    pub(crate) extra_property_changes: Vec<EditorPropertyChange>,
    pub(crate) capture_before_terrain: bool,
    pub(crate) before_terrain_smooth: Option<Vec<u8>>,
}

pub(crate) struct PreparedEditorSettingsChange {
    pub(crate) previous: SettingsBytecode,
    pub(crate) current: SettingsBytecode,
}

pub(crate) struct PreparedPushVerification {
    pub(crate) previous: SettingsBytecode,
    /// The files' document the push was made from. `None` for one that left
    /// instances in its store file, once the import has carried them to
    /// Studio: a verification reads that file.
    pub(crate) desired: Option<Arc<SettingsBytecode>>,
}

#[derive(Default)]
pub(crate) struct MergeChanges {
    pub(crate) editor: HashSet<PathBuf>,
    pub(crate) studio: HashSet<PathBuf>,
    /// Studio's settings documents with the identities the merge paired them
    /// to, for every path whose Studio side changed. The push plan compares
    /// against these so its previous locations follow the merge's pairing.
    pub(crate) aligned_studio: HashMap<PathBuf, SettingsBytecode>,
    /// Where each script of the files' side stands, by store and by the
    /// identity the merge gave it: a store may name another instance by an
    /// identity the merge had to give away.
    pub(crate) editor_script_paths: HashMap<PathBuf, HashMap<String, PathBuf>>,
    /// The stores that name targets of references by their new places, which
    /// is no difference to one that knows them by their ids.
    pub(crate) named: HashSet<PathBuf>,
    /// The decisions the merge took without effect.
    pub(crate) moot_decisions: Vec<MootDecision>,
    /// Whether a decision or the preference settled a conflict: one that went
    /// for the files took back what Studio alone had.
    pub(crate) decided: bool,
    /// Whether what one side moved to another service met itself there.
    pub(crate) stands_twice: bool,
    /// The conflicts the preference settled, and what it overwrote as an
    /// answer says it.
    pub(crate) settled: Vec<Conflict>,
    pub(crate) preferred: Option<String>,
}

impl MergeChanges {
    /// Forgets Studio's document of the store at `path`.
    pub(super) fn let_go_of(&mut self, path: &Path) {
        if let Some(document) = self.aligned_studio.remove(path) {
            drop_settings_document(document);
        }
    }
}

pub(crate) struct MergedEntry {
    pub(crate) value: Option<SnapshotEntry>,
    pub(crate) editor_changed: bool,
    pub(crate) studio_changed: bool,
    pub(crate) aligned_studio: Option<SettingsBytecode>,
    pub(crate) editor_script_paths: Option<HashMap<String, PathBuf>>,
    /// What the files name by another path than the last sync or Studio.
    pub(crate) named_otherwise: Vec<NamedOtherwise>,
}

pub(crate) struct SnapshotSides<'a> {
    pub(crate) baseline: Option<&'a ProjectSnapshot>,
    pub(crate) editor: &'a ProjectSnapshot,
    pub(crate) studio: &'a ProjectSnapshot,
    /// The changes a push found, each with Studio's store under the ids of
    /// the files' (`previous`).
    pub(crate) paired: Option<&'a HashMap<PathBuf, PreparedEditorSettingsChange>>,
    /// Studio's stores with the ids of the files' (`with_the_files_ids`).
    pub(crate) aligned: Option<&'a ProjectSnapshot>,
    /// The stores the files lost, which `editor` has as `with_lost_stores`.
    pub(crate) lost: &'a [PathBuf],
    /// What the files and Studio moved into one another by way of another
    /// service.
    pub(crate) circles: &'a [Conflict],
    /// The store of a service that is no part of the merge, as the files have it
    /// and as it stands after.
    pub(crate) beside: Option<&'a StoreBeside<'a>>,
}

pub(crate) type StoreBeside<'a> = dyn Fn(&str) -> Result<[Option<FileBytes>; 2]> + Sync + 'a;

impl PairRecord {
    pub(crate) fn note_setup(&mut self, setup: &PairSetup) {
        self.last_runtime_id.clone_from(&setup.runtime_id);
    }
}

impl ReconcilePushPlan {
    /// `order` but for the services that it imports: an import puts every
    /// instance of a service where the files have it.
    pub(super) fn placed(&self, context: &BoundContext, mut order: StudiosOrder) -> StudiosOrder {
        order.retain(|path, _| {
            !services_for_snapshot_paths(context, &HashSet::from([path.clone()]))
                .iter()
                .any(|service| self.initial_native_services.contains(service))
        });
        order
    }

    /// Adds what files that describe instances change. An instance both plans
    /// name takes only the shortcuts both allow it; one that only `other` has
    /// is made as a named file makes it.
    pub(crate) fn add(&mut self, other: Self) {
        let named = self.target_settings_ids.iter().collect::<HashSet<_>>();
        let both = |(service, id): &(String, String)| named.contains(&format!("{service}/{id}"));
        let changed = (other.target_settings_ids.iter())
            .filter_map(|target| target.split_once('/'))
            .map(|(service, id)| (service.to_string(), id.to_string()))
            .collect::<HashSet<_>>();
        for (mine, theirs) in [
            (&mut self.in_place_instances, other.in_place_instances),
            (
                &mut self.attribute_only_instances,
                other.attribute_only_instances,
            ),
        ] {
            mine.retain(|id| !changed.contains(id) || theirs.contains(id));
            mine.extend(theirs.into_iter().filter(|id| !both(id)));
        }
        let unchanged = &mut self.unchanged_native_root_properties;
        unchanged.retain(|id, _| {
            !changed.contains(id) || other.unchanged_native_root_properties.contains_key(id)
        });
        for (id, names) in other.unchanged_native_root_properties {
            match unchanged.get_mut(&id) {
                Some(mine) => mine.retain(|name| names.contains(name)),
                None if !both(&id) => drop(unchanged.insert(id, names)),
                None => {}
            }
        }
        for (id, path) in other.previous_paths {
            if !self.recreates(&id.0, &id.1) {
                self.previous_paths.entry(id).or_insert(path);
            }
        }
        for (id, class) in other.previous_class_names {
            self.previous_class_names.entry(id).or_insert(class);
        }
        for (id, names) in other.geometry_properties {
            self.geometry_properties.entry(id).or_insert(names);
        }
        self.changed_paths.extend(other.changed_paths);
        self.target_settings_ids.extend(other.target_settings_ids);
        self.instance_deletes.extend(other.instance_deletes);
        self.property_removals.extend(other.property_removals);
        self.extra_property_changes
            .extend(other.extra_property_changes);
    }

    pub(crate) fn recreates(&self, service: &str, settings_id: &str) -> bool {
        (self.recreated_instances.get(service)).is_some_and(|ids| ids.contains(settings_id))
    }

    /// Whether something that Studio has goes and is made anew.
    pub(crate) fn makes_anew(&self) -> bool {
        let deleted = (self.instance_deletes.iter())
            .flat_map(|change| change.instances.iter().map(|gone| (&change.service, gone)));
        !self.previous_class_names.is_empty()
            || deleted
                .into_iter()
                .any(|(service, gone)| self.recreates(service, &gone.settings_id))
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.changed_paths.is_empty()
            && self.target_settings_ids.is_empty()
            && self.recreated_settings_ids.is_empty()
            && self.previous_class_names.is_empty()
            && self.previous_paths.is_empty()
            && self.instance_deletes.is_empty()
            && self.property_removals.is_empty()
            && self.bulk_property_patches.is_empty()
            && self.extra_property_changes.is_empty()
    }
}

#[test]
fn a_pull_reads_the_service_again_that_something_came_from() {
    let stopped = |stores: &[&str]| {
        let stores = stores.iter().map(PathBuf::from).collect();
        anyhow::Error::from(crate::snapshot::export::CameFromUnread(stores))
    };
    let captured = BTreeSet::from(["Workspace".to_string()]);
    let [inside, outside] = [
        "instances/Workspace/Map.renium",
        "instances/Lighting.renium",
    ];
    assert!(came_from_within(&stopped(&[inside]), &captured));
    assert!(!came_from_within(&stopped(&[inside, outside]), &captured));
    assert!(!came_from_within(&anyhow::anyhow!("gone"), &captured));
}

#[cfg(test)]
mod touched_tests {
    use super::*;

    #[test]
    fn studio_tells_where_an_instance_that_moved_stands() {
        let of = |place: Value| {
            let mut told = json!({
                "pathSegments": ["Workspace", "Pad"], "pathOrdinals": [1, 1], "kind": "subtree",
            });
            (told.as_object_mut().unwrap()).extend(place.as_object().unwrap().clone());
            touched_instances(&json!([told])).unwrap().remove(0).place
        };
        let place = json!({ "debugId": "0_7", "parentDebugId": "0_1", "arrived": 3 });
        let wanted = TouchedPlace {
            debug_id: "0_7".into(),
            parent_debug_id: "0_1".into(),
            arrived: Some(3),
        };
        assert_eq!(of(place), Some(wanted));
        assert_eq!(of(json!({ "debugId": "0_7" })), None);
    }
}
