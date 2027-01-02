//! Instances the files moved to another service. A merge takes the project
//! store by store and would see a removal in one and new instances in the
//! other. So for the merge they stand in a folder of the service they left,
//! beside what Studio did to them there. The folder of the files that took
//! them holds a mark, which the merge keeps, moves or removes with it, and
//! where that stands afterwards they go.

use super::common_state::PlacesTaken;
use super::merge::{
    paths_as_held, script_paths_by_settings_id, script_paths_of, scripts_document,
    settle_placed_scripts, source_paths_by_settings_index,
};
use super::*;
use crate::bytecode::ScriptFiles;
use crate::bytecode::add_batch::{apply_store_batch, parse_batch_ops};
use crate::bytecode::edit::collect_settings_subtree_preorder;
use crate::bytecode::target::MappedStores;
use crate::project::storage::store_service_name;
use crate::settings::bytecode::blocks::same_structure_frame;
use crate::settings::tree::settings_children_by_parent;
use crate::snapshot::export::is_store_path;
use crate::system::files::{create_unique_directory, make_folder};
use std::cell::OnceCell;

/// What one folder of the files took from another service.
struct Away {
    from: String,
    /// The folder's name for the merge, and the mark's.
    folder: String,
    mark: String,
    /// What each instance stood below at the last sync, its parent first, by
    /// its id.
    above: Vec<(String, Vec<String>)>,
    /// The names from the service to the folder that took them, and that of
    /// one of them.
    to: Vec<String>,
    first: String,
    /// The names to the parent that one had.
    was: Vec<String>,
}

impl Away {
    /// Where each of `ids` goes back to in `store`: below what it stood in, or,
    /// where that stands in it now, what was above that.
    fn parents(&self, store: &mut SettingsBytecode, ids: &[String]) -> Vec<(&str, &str)> {
        let mut parents = Vec::new();
        for (id, above) in self.above.iter().filter(|(id, _)| ids.contains(id)) {
            let own = row_of(store, id);
            let holds = |place: &&String| {
                let above = |row: &usize| store.instances[*row].parent_index;
                std::iter::successors(row_of(store, place), above).any(|row| Some(row) == own)
            };
            let Some(parent) = above.iter().find(|place| !holds(place)) else {
                continue;
            };
            if let (Some(own), Some(row)) = (own, row_of(store, parent)) {
                store.instances[own].parent_index = Some(row);
            }
            parents.push((id.as_str(), parent.as_str()));
        }
        parents
    }
}

/// The files' side of a merge, with such instances back in their service.
pub(super) struct MovedAcross {
    pub(super) files: ProjectSnapshot,
    pub(super) differences: Option<HashSet<PathBuf>>,
    /// What both sides moved into one another: it goes back.
    pub(super) circles: Vec<Conflict>,
    /// Whose moves these are.
    by: ConflictSide,
    away: Vec<Away>,
    /// The script files the files have for them.
    scripts: Vec<PathBuf>,
}

/// What the moves of both sides together cannot leave.
#[derive(Debug)]
pub(super) struct Misplaced;

impl std::fmt::Display for Misplaced {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(
            "By the moves of both sides an instance would stand twice, nowhere or in itself; \
             nothing was applied, take the other side or decide each conflict",
        )
    }
}

impl std::error::Error for Misplaced {}

/// The stores that one of the sides changed: of the last sync and of the side
/// that did not move.
struct BothStores {
    last: Documents,
    other: Documents,
}

fn parent_in(stores: &Documents, id: &str) -> Option<String> {
    stores.values().find_map(|store| {
        let parent = store.instances[row_of(store, id)?].parent_index?;
        Some(store.instances[parent].settings_id.clone())
    })
}

impl BothStores {
    /// `None` where the other side left every instance in its place.
    fn read(sides: &SnapshotSides<'_>, last: &Documents) -> Result<Option<Self>> {
        let Some(baseline) = sides.baseline else {
            return Ok(None);
        };
        let mut both = Self {
            last: last.clone(),
            other: Documents::new(),
        };
        for (service, path) in store_paths(sides.studio) {
            let stores = [sides.studio, baseline].map(|side| side.entries.get(path));
            let [
                Some(SnapshotEntry::File(other)),
                Some(SnapshotEntry::File(was)),
            ] = stores
            else {
                continue;
            };
            if !same_structure_frame(other, was) {
                let read = SettingsBytecode::held_structure;
                both.last.insert(service.clone(), read(was)?);
                both.other.insert(service, read(other)?);
            }
        }
        Ok((!both.other.is_empty()).then_some(both))
    }

    /// Whether one of `taken`, which moved below `parent` by the stores `now`,
    /// holds that once both sides' moves are made.
    fn are_circled(&self, now: &Documents, parent: &str, taken: &[String]) -> bool {
        let mut met = HashSet::new();
        let mut at = Some(parent.to_string());
        while let Some(id) = at {
            if taken.contains(&id) {
                return true;
            }
            let was = parent_in(&self.last, &id);
            let moved = |stores: &Documents| parent_in(stores, &id).filter(|_| was.is_some());
            let moved = [now, &self.other].map(moved);
            let mut moved = moved
                .into_iter()
                .flatten()
                .filter(|to| Some(to) != was.as_ref());
            at = moved.next().or_else(|| was.clone());
            at = at
                .or_else(|| parent_in(now, &id).or_else(|| parent_in(&self.other, &id)))
                .filter(|_| met.insert(id));
        }
        false
    }
}

pub(super) type Documents = BTreeMap<String, Arc<SettingsBytecode>>;

fn store_paths(project: &ProjectSnapshot) -> impl Iterator<Item = (String, &PathBuf)> {
    let paths = project.entries.keys().filter(|path| is_store_path(path));
    paths.filter_map(|path| Some((store_service_name(path)?, path)))
}

fn row_of(document: &SettingsBytecode, id: &str) -> Option<usize> {
    (document.instances.iter()).position(|instance| instance.settings_id == id)
}

fn root_id(document: &SettingsBytecode) -> Result<String> {
    let root = document
        .instances
        .iter()
        .find(|row| row.parent_index.is_none());
    Ok(root.context("A store has no service")?.settings_id.clone())
}

pub(super) fn names_to(document: &SettingsBytecode, row: usize) -> Vec<String> {
    let above = |row: &usize| document.instances[*row].parent_index;
    let mut names = std::iter::successors(Some(row), above)
        .map(|row| document.instances[row].name.clone())
        .collect::<Vec<_>>();
    names.reverse();
    names
}

fn holds(path: &Path, folder: &str) -> bool {
    path.components().any(|part| part.as_os_str() == folder)
}

/// Where the project holds scripts, in the order of these.
type Scripts = Vec<Option<PathBuf>>;

/// The stores of a project in a folder of their own, where moves are made as
/// `rbx mv` makes them.
struct Bench {
    folder: PathBuf,
    stores: BTreeMap<String, PathBuf>,
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

impl Bench {
    fn new(project: &ProjectSnapshot) -> Result<Self> {
        let folder = create_unique_directory(&std::env::temp_dir(), "renium-merge-")?;
        let mut bench = Self {
            folder,
            stores: BTreeMap::new(),
        };
        for (service, path) in store_paths(project) {
            if let Some(SnapshotEntry::File(bytes)) = project.entries.get(path) {
                let file = bench.file(&service);
                make_folder(file.parent().context("A store has a folder")?)?;
                reach(file, |at| fs::write(at, bytes))?;
                bench.stores.insert(service, path.clone());
            }
        }
        Ok(bench)
    }

    fn file(&self, service: &str) -> PathBuf {
        service_settings_path(&self.folder.join(service))
    }

    fn read(&self, service: &str) -> Result<SettingsBytecode> {
        SettingsBytecode::read_structure_file(&self.file(service))
    }

    fn change(&self, ops: &Value) -> Result<()> {
        let resolve =
            |service: &str| -> Result<_> { Ok((self.file(service), service.to_string())) };
        let ops = parse_batch_ops(&ops.to_string())?;
        let mapped = MappedStores::default();
        apply_store_batch(
            ops,
            &resolve,
            ScriptFiles::Moved(&[], &HashMap::new()),
            &mapped,
            false,
            true,
        )
        .map(drop)
    }

    fn across(&self, (from, id): (&str, &str), (to, parent): (&str, &str)) -> Result<String> {
        self.change(&json!([
            { "op": "move", "service": from, "path": id, "into": to, "parent": parent },
        ]))?;
        let moved = self.children(to, parent)?.pop();
        moved.context("A move puts what it moved last")
    }

    /// The ids that the stores have here and `project` has not.
    fn new_ids(&self, project: &ProjectSnapshot) -> Result<HashSet<String>> {
        let (mut had, mut has) = (HashSet::new(), HashSet::new());
        for (service, path) in &self.stores {
            let store = reach(self.file(service), |at| fs::read(at))?;
            let Some(SnapshotEntry::File(was)) = project.entries.get(path) else {
                continue;
            };
            if !same_structure_frame(was, &store) {
                had.extend(ids(&*SettingsBytecode::held_structure(was)?).map(str::to_string));
                has.extend(ids(&*SettingsBytecode::held_structure(&store)?).map(str::to_string));
            }
        }
        has.retain(|id| !had.contains(id));
        Ok(has)
    }

    /// Moves those of `held` whose parents stand in other services meanwhile to
    /// these and takes them out of it. Answers where their scripts stood and
    /// where they stand.
    fn follow_parents(&self, away: &Away, held: &mut Vec<String>) -> Result<[Scripts; 2]> {
        let from = away.from.as_str();
        let mut store = self.read(from)?;
        let parents = away.parents(&mut store, held).into_iter();
        let mut gone = BTreeMap::<&str, Vec<String>>::new();
        for (id, parent) in parents.filter(|(_, parent)| row_of(&store, parent).is_none()) {
            gone.entry(parent).or_default().push(id.to_string());
        }
        let (mut stood, mut stand) = (Vec::new(), Vec::new());
        for service in self.stores.keys().filter(|service| *service != from) {
            if gone.is_empty() {
                break;
            }
            let there = self.read(service)?;
            for (parent, ids) in gone.extract_if(.., |parent, _| row_of(&there, parent).is_some()) {
                stood.extend(self.scripts(from, &ids)?);
                let ops = ids.iter().map(|id| json!({ "op": "move", "service": from, "path": id, "into": service, "parent": parent }));
                self.change(&json!(ops.collect::<Vec<_>>()))?;
                let mut now = self.children(service, parent)?;
                stand.extend(self.scripts(service, &now.split_off(now.len() - ids.len()))?);
                held.retain(|id| !ids.contains(id));
            }
        }
        Ok([stood, stand])
    }

    /// The instance of that name anywhere in a store, with its parent.
    fn named(&self, service: &str, name: &str) -> Result<Option<(String, String)>> {
        let document = self.read(service)?;
        let row = document.instances.iter().find(|row| row.name == name);
        Ok(row.and_then(|row| {
            let parent = &document.instances[row.parent_index?];
            Some((row.settings_id.clone(), parent.settings_id.clone()))
        }))
    }

    /// Brings the instance at `row` of `held` back into the store of `service`
    /// with those above it that are gone too, and answers their rows.
    fn bring_back(&self, service: &str, held: &SettingsBytecode, row: usize) -> Result<Vec<usize>> {
        let mut store = SettingsBytecode::read_file(&self.file(service))?;
        let above = |row: &usize| held.instances[*row].parent_index;
        let mut back = std::iter::successors(Some(row), above)
            .take_while(|row| row_of(&store, &held.instances[*row].settings_id).is_none())
            .collect::<Vec<_>>();
        back.reverse();
        for row in &back {
            let mut instance = held.instances[*row].clone();
            instance.parent_index =
                above(row).and_then(|above| row_of(&store, &held.instances[above].settings_id));
            store.instances.push(instance);
        }
        store.write_file(&self.file(service))?;
        Ok(back)
    }

    fn children(&self, service: &str, id: &str) -> Result<Vec<String>> {
        let document = self.read(service)?;
        let parent = row_of(&document, id);
        let children = document.instances.iter();
        Ok(children
            .filter(|row| row.parent_index.is_some() && row.parent_index == parent)
            .map(|row| row.settings_id.clone())
            .collect())
    }

    /// Where the project holds each script of `service`, by its id.
    fn script_files(&self, service: &str) -> Result<HashMap<String, PathBuf>> {
        let store = SnapshotEntry::file(reach(self.file(service), |at| fs::read(at))?);
        script_paths_of(&scripts_document(Some(&store))?, &self.stores[service])
    }

    /// Where the project holds the scripts at and below each of `tops`, in
    /// the same order wherever those stand.
    fn scripts(&self, service: &str, tops: &[String]) -> Result<Scripts> {
        let store = SnapshotEntry::file(reach(self.file(service), |at| fs::read(at))?);
        let document = scripts_document(Some(&store))?;
        let paths = source_paths_by_settings_index(&document, &self.stores[service])?;
        let children = settings_children_by_parent(&document);
        let mut rows = Vec::new();
        for row in tops.iter().filter_map(|id| row_of(&document, id)) {
            collect_settings_subtree_preorder(&children, row, &mut rows);
        }
        Ok(rows.into_iter().map(|row| paths[row].clone()).collect())
    }

    /// Gives `project` the stores as they are here; returns those that
    /// changed.
    fn give(&self, project: &mut ProjectSnapshot) -> Result<Vec<PathBuf>> {
        let mut changed = Vec::new();
        for (service, path) in &self.stores {
            let store = SnapshotEntry::file(reach(self.file(service), |at| fs::read(at))?);
            if project.entries.get(path) != Some(&store) {
                project.entries.insert(path.clone(), store);
                changed.push(path.clone());
            }
        }
        Ok(changed)
    }
}

/// Takes the script at `path` out of `project`, which may have it in the other
/// form of its file: where that stands and what it holds.
fn script_taken(project: &mut ProjectSnapshot, path: PathBuf) -> Option<(PathBuf, SnapshotEntry)> {
    let path = match project.entries.contains_key(&path) {
        true => path,
        false => other_file_form(&path)?,
    };
    let source = project.entries.remove(&path)?;
    Some((path, source))
}

/// The store at `path` as the side that did not move has it, under the ids of
/// the last sync.
fn other_store(sides: &SnapshotSides<'_>, path: &Path) -> Result<SettingsBytecode> {
    let last = sides.baseline.and_then(|last| last.entries.get(path));
    let mut held = settings_document(sides.studio.entries.get(path))?;
    crate::settings::equivalence::stabilize_settings_reference_ids(&mut held);
    Ok(
        match align_settings_ids_to_reference(&settings_document(last)?, &mut held) {
            true => held,
            false => SettingsBytecode::default(),
        },
    )
}

fn ids(document: &SettingsBytecode) -> impl Iterator<Item = &str> {
    (document.instances.iter()).map(|row| row.settings_id.as_str())
}

fn below_root(document: &SettingsBytecode) -> impl Iterator<Item = &str> {
    let rows = document.instances.iter();
    rows.filter(|row| row.parent_index.is_some())
        .map(|row| row.settings_id.as_str())
}

/// The instances each service took from others since the last sync, by their
/// rows, with the service each came from.
fn came_across<'a>(
    last: &'a Documents,
    now: &'a Documents,
    stay: &HashSet<String>,
) -> Vec<(&'a String, BTreeMap<usize, &'a String>)> {
    let mut gone = HashMap::new();
    for (service, store) in last {
        // A store that is missing says nothing of what stood in it.
        let Some(held) = now.get(service) else {
            continue;
        };
        let held = ids(held).collect::<HashSet<_>>();
        let left = store.instances.iter().filter(|row| {
            let id = row.settings_id.as_str();
            row.parent_index.is_some() && !held.contains(id) && !stay.contains(id)
        });
        gone.extend(left.map(|row| (row.settings_id.as_str(), (service, &row.class_name))));
    }
    let mut took = Vec::new();
    for (service, store) in now.iter().filter(|_| !gone.is_empty()) {
        let mut came = (store.instances.iter().enumerate())
            .filter_map(|(row, instance)| {
                let (from, class) = gone.get(instance.settings_id.as_str())?;
                (*from != service && *class == &instance.class_name).then_some((row, *from))
            })
            .collect::<BTreeMap<_, _>>();
        if came.is_empty() {
            continue;
        }
        let known =
            (last.get(service).into_iter().flat_map(|store| ids(store))).collect::<HashSet<_>>();
        came.retain(|row, _| !known.contains(store.instances[*row].settings_id.as_str()));
        took.push((service, came));
    }
    took
}

/// Gives the stores of `studio` the ids that the `last` sync had for what the
/// files moved to another service since: a pull names an instance of Studio
/// after the one of the files that stands there now, which may be a copy.
/// Answers which stores changed.
pub(crate) fn name_moved_as_last(
    studio: &mut ProjectSnapshot,
    files: &ProjectSnapshot,
    last: &SyncedFiles,
) -> Result<HashSet<PathBuf>> {
    let edited = store_paths(files).filter_map(|(service, path)| {
        let Some(SnapshotEntry::File(now)) = files.entries.get(path) else {
            return None;
        };
        let digest = last.hashes.get(path)?;
        (digest != now.sha256()).then_some((service, path, now))
    });
    let edited = edited.collect::<Vec<_>>();
    if edited.len() < 2 {
        return Ok(HashSet::new());
    }
    let (mut was, mut now) = (Documents::new(), Documents::new());
    for (service, path, store) in &edited {
        if let Some(held) = last.kept(path) {
            was.insert(service.clone(), SettingsBytecode::held_structure(&held)?);
            now.insert(service.clone(), SettingsBytecode::held_structure(store)?);
        }
    }
    let mut left = HashMap::<_, HashMap<_, _>>::new();
    for (to, came) in came_across(&was, &now, &HashSet::new()) {
        for (row, from) in came {
            let id = now[to].instances[row].settings_id.clone();
            let stood = row_of(&was[from], &id).map(|row| {
                let class = was[from].instances[row].class_name.clone();
                (names_to(&was[from], row), class)
            });
            left.entry(from)
                .or_default()
                .extend(stood.map(|stood| (stood, id)));
        }
    }
    let mut named = HashSet::new();
    for (service, path, _) in &edited {
        let (Some(mut left), Some(SnapshotEntry::File(store))) =
            (left.remove(service), studio.entries.get(*path))
        else {
            continue;
        };
        let there = SettingsBytecode::held_structure(store)?;
        let held = ids(&there).collect::<HashSet<_>>();
        left.retain(|_, id| !held.contains(id.as_str()));
        let known = ids(&was[service]).collect::<HashSet<_>>();
        let ids = (there.instances.iter().enumerate()).map(|(row, instance)| {
            let id = &instance.settings_id;
            let is_new = !left.is_empty() && !known.contains(id.as_str());
            let stood = is_new.then(|| (names_to(&there, row), instance.class_name.clone()));
            stood
                .and_then(|stood| left.remove(&stood))
                .unwrap_or_else(|| id.clone())
        });
        let ids = ids.collect::<Vec<_>>();
        if !there.instances.iter().map(|row| &row.settings_id).eq(&ids) {
            let store = super::unlike_rows::with_ids(store, &ids)?;
            studio
                .entries
                .insert((*path).clone(), SnapshotEntry::file(store));
            named.insert((*path).clone());
        }
    }
    Ok(named)
}

/// One folder that took instances from another service since the last sync:
/// both services, its id and the ids of what it took.
fn taken_across(
    last: &Documents,
    now: &Documents,
    stay: &HashSet<String>,
) -> Option<(String, String, String, Vec<String>)> {
    for (service, came) in came_across(last, now, stay) {
        let store = &now[service];
        let above = |row: &usize| store.instances[*row].parent_index;
        let top = came.iter().find(|(row, _)| {
            std::iter::successors(above(row), above).all(|above| !came.contains_key(&above))
        });
        let Some((row, from)) = top else { continue };
        let parent = above(row)?;
        let taken = (came.iter())
            .filter(|(row, other)| above(row) == Some(parent) && *other == from)
            .map(|(row, _)| store.instances[*row].settings_id.clone())
            .collect();
        let parent = store.instances[parent].settings_id.clone();
        return Some(((*from).clone(), service.clone(), parent, taken));
    }
    None
}

/// Takes the files out of `merged` whose scripts went to another place: a side
/// can have had one in the other form of its file than the last sync.
fn drop_left_files(
    away: &[Away],
    sides: &SnapshotSides<'_>,
    merged: &mut ProjectSnapshot,
) -> Result<Vec<PathBuf>> {
    let services = away.iter().flat_map(|away| [&away.from, &away.to[0]]);
    let services = services.collect::<HashSet<_>>();
    let stores = store_paths(merged).filter(|(service, _)| services.contains(service));
    let stores = stores.map(|(_, path)| path.clone()).collect::<Vec<_>>();
    let scripts = |side: &ProjectSnapshot| -> Result<HashSet<PathBuf>> {
        let paths = (stores.iter()).map(|path| script_paths_by_settings_id(&side.entries, path));
        let paths = paths.collect::<Result<Vec<_>>>()?;
        Ok(paths.into_iter().flat_map(HashMap::into_values).collect())
    };
    let stand = scripts(merged)?;
    let mut left = Vec::new();
    for side in [sides.editor, sides.studio] {
        for path in scripts(side)?.difference(&stand) {
            if merged.entries.remove(path).is_some() {
                left.push(path.clone());
            }
        }
    }
    Ok(left)
}

/// Takes the ids that two stores of `side` have out of `found`. They tell no
/// instance apart: each store of a place opened from its file can number its
/// own.
fn forget_shared(side: &ProjectSnapshot, found: &mut HashSet<String>) -> Result<()> {
    let mut met = HashSet::new();
    for (_, path) in store_paths(side) {
        let Some(SnapshotEntry::File(store)) = side.entries.get(path) else {
            continue;
        };
        for id in ids(&*SettingsBytecode::held_structure(store)?) {
            if found.contains(id) && !met.insert(id.to_string()) {
                found.remove(id);
            }
        }
    }
    Ok(())
}

/// Whether two stores of a side have an id below their services in common.
pub(super) fn shares_ids(sides: &SnapshotSides<'_>) -> Result<bool> {
    for side in [sides.baseline, Some(sides.editor), Some(sides.studio)] {
        let mut met = HashSet::new();
        for (_, path) in side.into_iter().flat_map(store_paths) {
            if let Some(SnapshotEntry::File(store)) = side.and_then(|side| side.entries.get(path)) {
                let store = SettingsBytecode::held_structure(store)?;
                if !below_root(&store).all(|id| met.insert(id.to_string())) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

/// Whether the merge `project` has no instance in two stores and has each that
/// both sides have. Only what the last sync had can have moved.
pub(super) fn holds_each_once(
    sides: &SnapshotSides<'_>,
    project: &ProjectSnapshot,
) -> Result<bool> {
    let held = |side: &ProjectSnapshot, path: &PathBuf| match side.entries.get(path) {
        Some(SnapshotEntry::File(store)) => SettingsBytecode::held_structure(store),
        _ => Ok(Arc::default()),
    };
    let stores = store_paths(project).map(|(_, path)| held(project, path));
    let stores = stores.collect::<Result<Vec<_>>>()?;
    let (mut met, mut wrong) = (HashSet::new(), HashSet::new());
    for store in &stores {
        let again = below_root(store).filter(|id| !met.insert(*id));
        wrong.extend(again.map(str::to_string));
    }
    let mut gone = HashSet::new();
    for (_, path) in store_paths(sides.editor) {
        let is_same = match [sides.editor, project].map(|side| side.entries.get(path)) {
            [
                Some(SnapshotEntry::File(was)),
                Some(SnapshotEntry::File(is)),
            ] => same_structure_frame(was, is),
            _ => false,
        };
        if !is_same {
            let store = held(sides.editor, path)?;
            let left = below_root(&store).filter(|id| !met.contains(id));
            gone.extend(left.map(str::to_string));
        }
    }
    for (_, path) in store_paths(sides.studio).filter(|_| !gone.is_empty()) {
        let store = held(sides.studio, path)?;
        wrong.extend((ids(&store).filter(|id| gone.contains(*id))).map(str::to_string));
    }
    for side in [sides.baseline, Some(sides.editor), Some(sides.studio)] {
        if let Some(side) = side.filter(|_| !wrong.is_empty()) {
            forget_shared(side, &mut wrong)?;
        }
    }
    if let Some(last) = sides.baseline.filter(|_| !wrong.is_empty()) {
        for (_, path) in store_paths(last) {
            if ids(&*held(last, path)?).any(|id| wrong.contains(id)) {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    Ok(wrong.is_empty())
}

/// What is told of an instance that the side `by` moved to another service,
/// below what the other side put into it. It stays where that has it.
fn circle_of(
    (path, by): (&Path, ConflictSide),
    (last, now, both): (&SettingsBytecode, &SettingsBytecode, &BothStores),
    id: &str,
) -> Result<Conflict> {
    let place =
        |store: &SettingsBytecode| row_of(store, id).map(|row| names_to(store, row).join("."));
    let was = place(last).context("A moved instance has a row")?;
    let to = place(now).context("A moved instance has a row")?;
    let there = both.other.values().find_map(|store| place(store));
    let there = there.unwrap_or_else(|| was.clone());
    let (side, others, other) = match by {
        ConflictSide::Editor => ("the files", "Studio", ConflictSide::Studio),
        ConflictSide::Studio => ("Studio", "the files", ConflictSide::Editor),
    };
    let detail = format!(
        "{was}: {side} moved it to {to}, which {others} moved into it; deciding {} puts it at \
         {there}, and {} cannot be chosen",
        other.name(),
        by.name()
    );
    let [was, to, there] = [was, to, there].map(Value::String);
    let (files, studio) = match by {
        ConflictSide::Editor => (&to, &there),
        ConflictSide::Studio => (&there, &to),
    };
    Ok(Conflict::new(ConflictKind::Parent, path, detail)
        .instance(id, was.as_str().unwrap_or_default().to_string())
        .discriminated("circle")
        .values(Some(&was), Some(files), Some(studio))
        .only(other))
}

/// What the instance at `row` stands in: its id, or the name of a service, as
/// all of these can have the same id.
fn stands_in(store: &SettingsBytecode, row: usize) -> Option<&str> {
    let above = &store.instances[store.instances[row].parent_index?];
    Some(match above.parent_index {
        Some(_) => &above.settings_id,
        None => &above.name,
    })
}

/// What each instance stood in at the last sync, by their ids.
fn parents(last: &Documents) -> HashMap<&str, &str> {
    let stores = last.values().flat_map(|store| {
        let rows = ids(store).enumerate();
        rows.filter_map(|(row, id)| Some((id, stands_in(store, row)?)))
    });
    stores.collect()
}

/// One side's store that took instances from other services, with what each
/// stood in at the last sync.
struct Took<'a> {
    store: &'a SettingsBytecode,
    was: &'a HashMap<&'a str, &'a str>,
    rows: HashMap<&'a str, usize>,
}

impl<'a> Took<'a> {
    fn new(store: &'a SettingsBytecode, was: &'a HashMap<&'a str, &'a str>) -> Self {
        let rows = ids(store).enumerate().map(|(row, id)| (id, row));
        let rows = rows.collect();
        Self { store, was, rows }
    }

    fn is_moved(&self, row: usize) -> bool {
        let id = self.store.instances[row].settings_id.as_str();
        stands_in(self.store, row) != self.was.get(id).copied()
    }

    /// What this side moved itself to have `id` here: that or what holds it.
    fn mover(&self, id: &str) -> Option<&'a str> {
        let above = |row: &usize| self.store.instances[*row].parent_index;
        let mut rows = std::iter::successors(self.rows.get(id).copied(), above);
        let row = rows.find(|row| self.is_moved(*row))?;
        Some(self.store.instances[row].settings_id.as_str())
    }

    /// Whether `id`, which this side moved here, stands here on the `other` one
    /// too and so does whatever either side moved to have it here.
    fn stays_with(&self, other: &Self, id: &str) -> bool {
        let (mut at, mut sides) = (id, [other, self]);
        let mut met = HashSet::new();
        while let Some(mover) = sides[0].mover(at) {
            if !met.insert((mover, std::ptr::from_ref(sides[0]))) {
                return true;
            }
            at = mover;
            sides.reverse();
        }
        false
    }
}

/// Those of `taken`, which the files moved to `store`, that stay there: Studio
/// has them in it too.
fn moved_in_studio_too(
    store: &Path,
    sides: &SnapshotSides<'_>,
    was: &HashMap<&str, &str>,
    now: &SettingsBytecode,
    taken: &[String],
) -> Result<HashSet<String>> {
    let Some(SnapshotEntry::File(studio)) = sides.studio.entries.get(store) else {
        return Ok(HashSet::new());
    };
    let files = Took::new(now, was);
    let both = |studio: &SettingsBytecode| {
        let studio = Took::new(studio, was);
        let both = taken.iter().filter(|id| files.stays_with(&studio, id));
        both.cloned().collect::<HashSet<_>>()
    };
    let structure = SettingsBytecode::held_structure(studio)?;
    let mut stay = both(&structure);
    let names = structure.instances.iter();
    let names = names.map(|row| (&row.name, &row.class_name));
    let names = names.collect::<HashSet<_>>();
    let is_like = |id: &String| {
        let row = files.rows.get(id.as_str()).map(|row| &now.instances[*row]);
        row.is_some_and(|row| names.contains(&(&row.name, &row.class_name)))
    };
    if stay.len() < taken.len() && taken.iter().any(is_like) {
        let held = settings_document(sides.editor.entries.get(store))?;
        let mut studio = settings_document(sides.studio.entries.get(store))?;
        align_settings_ids_to_reference(&held, &mut studio);
        stay.extend(both(&studio));
    }
    Ok(stay)
}

/// What the files moved below what they moved to another service and Studio has
/// in that one too, with the id of what they have it in: it does not go back
/// with the rest.
fn moved_along_too(
    store: &Path,
    sides: &SnapshotSides<'_>,
    was: &HashMap<&str, &str>,
    now: &SettingsBytecode,
    (taken, stay): (&[String], &HashSet<String>),
) -> Result<Option<(String, Vec<String>)>> {
    let baseline = sides.baseline.and_then(|last| last.entries.get(store));
    let Some(SnapshotEntry::File(studio)) = sides.studio.entries.get(store) else {
        return Ok(None);
    };
    if sides.studio.entries.get(store) == baseline {
        return Ok(None);
    }
    let studio = SettingsBytecode::held_structure(studio)?;
    let (files, studio) = (Took::new(now, was), Took::new(&studio, was));
    let taken = taken.iter().map(String::as_str).collect::<HashSet<_>>();
    let id = |row: usize| now.instances[row].settings_id.as_str();
    let mut found = None::<(&str, Vec<String>)>;
    for (row, instance) in now.instances.iter().enumerate() {
        let (own, Some(parent)) = (id(row), instance.parent_index) else {
            continue;
        };
        if !was.contains_key(own) || !files.is_moved(row) || stay.contains(own) {
            continue;
        }
        let above = |row: &usize| now.instances[*row].parent_index;
        let mut above = std::iter::successors(Some(parent), above).map(id);
        if above.any(|above| taken.contains(above))
            && found.as_ref().is_none_or(|(first, _)| *first == id(parent))
            && files.stays_with(&studio, own)
        {
            let (_, ids) = found.get_or_insert_with(|| (id(parent), Vec::new()));
            ids.push(own.to_string());
        }
    }
    Ok(found.map(|(parent, ids)| (parent.to_string(), ids)))
}

/// The services `now` has instances of another in, with those they came from.
pub(super) fn crossed(last: &Documents, now: &Documents) -> BTreeSet<[String; 2]> {
    (came_across(last, now, &HashSet::new()).into_iter())
        .flat_map(|(to, came)| {
            came.into_values()
                .map(move |from| [from.clone(), to.clone()])
        })
        .collect()
}

/// Whether Studio has an instance in another service than the last sync, and the
/// files changed the store of its old one or its text: `beside_a_removal`, only
/// where these removed it or what Studio put it under.
pub(super) fn studio_moved(sides: &SnapshotSides<'_>, beside_a_removal: bool) -> Result<bool> {
    let Some(baseline) = sides.baseline else {
        return Ok(false);
    };
    let changed = |side: &ProjectSnapshot| {
        (store_paths(baseline).map(|(_, path)| path))
            .filter(|path| {
                let [was, now] = [baseline, side].map(|side| side.entries.get(*path));
                now.is_some() && was != now
            })
            .collect::<BTreeSet<_>>()
    };
    let there = changed(sides.studio);
    if there.len() < 2 {
        return Ok(false);
    }
    let read = |side: &ProjectSnapshot, path: &PathBuf| match side.entries.get(path) {
        Some(SnapshotEntry::File(store)) => SettingsBytecode::held_structure(store),
        _ => Ok(Arc::default()),
    };
    let here = changed(sides.editor);
    let texts = baseline.entries.iter().filter(|(path, was)| {
        let now = sides.editor.entries.get(*path);
        is_source_path(path) && now.is_some_and(|now| now != *was)
    });
    let texts = texts.map(|(path, _)| path).collect::<HashSet<_>>();
    if there.is_disjoint(&here) && texts.is_empty() {
        return Ok(false);
    }
    let mut came = HashSet::new();
    for path in &there {
        let (was, studio) = (read(baseline, path)?, read(sides.studio, path)?);
        let was = ids(&was).collect::<HashSet<_>>();
        came.extend((ids(&studio).filter(|id| !was.contains(id))).map(str::to_string));
    }
    if !beside_a_removal {
        for path in &there {
            if !ids(&*read(baseline, path)?).any(|id| came.contains(id)) {
                continue;
            }
            let is_edited =
                |(id, path): (&String, &PathBuf)| came.contains(id) && texts.contains(path);
            if here.contains(path)
                || !texts.is_empty()
                    && script_paths_by_settings_id(&baseline.entries, path)?
                        .iter()
                        .any(is_edited)
            {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    let mut removed = HashSet::new();
    for path in there.intersection(&here) {
        let (was, files) = (read(baseline, path)?, read(sides.editor, path)?);
        let held = ids(&files).collect::<HashSet<_>>();
        removed.extend((ids(&was).filter(|id| !held.contains(id))).map(str::to_string));
    }
    if removed.is_empty() {
        return Ok(false);
    }
    for (_, path) in store_paths(sides.editor) {
        for id in ids(&*read(sides.editor, path)?) {
            removed.remove(id);
        }
    }
    let mut came = HashSet::new();
    for path in there.iter().filter(|_| !removed.is_empty()) {
        let (was, studio) = (read(baseline, path)?, read(sides.studio, path)?);
        let was = ids(&was).collect::<HashSet<_>>();
        let id = |row: usize| studio.instances[row].settings_id.as_str();
        let above = |row: &usize| studio.instances[*row].parent_index;
        let new = (0..studio.instances.len()).filter(|row| !was.contains(id(*row)));
        let beside = new.filter(|row| {
            std::iter::successors(Some(*row), above).any(|row| removed.contains(id(row)))
        });
        came.extend(beside.map(|row| id(row).to_string()));
    }
    for path in there.iter().filter(|_| !came.is_empty()) {
        if ids(&*read(baseline, path)?).any(|id| came.contains(id)) {
            return Ok(true);
        }
    }
    Ok(false)
}

impl MovedAcross {
    pub(super) fn find(
        sides: &SnapshotSides<'_>,
        differences: Option<&HashSet<PathBuf>>,
        (by, are_circles_found): (ConflictSide, bool),
    ) -> Result<Option<Self>> {
        let Some(baseline) = sides.baseline else {
            return Ok(None);
        };
        let changed = (store_paths(baseline).chain(store_paths(sides.editor)))
            .filter(|(_, path)| baseline.entries.get(*path) != sides.editor.entries.get(*path))
            .collect::<BTreeMap<_, _>>();
        if changed.len() < 2 {
            return Ok(None);
        }
        let read = |project: &ProjectSnapshot| -> Result<Documents> {
            (changed.iter())
                .filter_map(|(service, path)| match project.entries.get(*path)? {
                    SnapshotEntry::File(bytes) => Some((service, bytes)),
                    _ => None,
                })
                .map(|(service, bytes)| {
                    Ok((service.clone(), SettingsBytecode::held_structure(bytes)?))
                })
                .collect()
        };
        let last = read(baseline)?;
        let mut now = read(sides.editor)?;
        let mut stay = HashSet::new();
        let mut found = Self {
            files: ProjectSnapshot::default(),
            differences: differences.cloned(),
            circles: Vec::new(),
            by,
            away: Vec::new(),
            scripts: Vec::new(),
        };
        let mut bench = None;
        let (both_stores, was) = (OnceCell::new(), OnceCell::new());
        while let Some((from, to, parent, taken)) = taken_across(&last, &now, &stay) {
            let was = was.get_or_init(|| parents(&last));
            let both = moved_in_studio_too(changed[&to], sides, was, &now[&to], &taken)?;
            if !both.is_empty() {
                stay.extend(both);
                continue;
            }
            if bench.is_none() {
                found.files = sides.editor.clone();
                bench = Some(Bench::new(sides.editor)?);
            }
            let bench = bench.as_ref().expect("it is made above");
            let of = (&*taken, &stay);
            let both = moved_along_too(changed[&to], sides, was, &now[&to], of)?;
            if let Some((parent, along)) = both {
                stay.extend(along.iter().cloned());
                let there = &now[&to];
                found.take_back(
                    bench,
                    (there, to.clone()),
                    (there, &to),
                    (parent, along, false),
                )?;
                let store = bench.read(&to)?;
                now.insert(to, Arc::new(store));
                continue;
            }
            if are_circles_found && both_stores.get().is_none() {
                let _ = both_stores.set(BothStores::read(sides, &last)?);
            }
            let circled = both_stores.get().and_then(Option::as_ref);
            let circled = circled.filter(|both| both.are_circled(&now, &parent, &taken));
            if let Some(both) = circled {
                let path = changed[&from];
                let circle = circle_of((path, by), (&last[&from], &now[&to], both), &taken[0])?;
                found.circles.push(circle);
            }
            let is_circled = circled.is_some();
            let away = [from.clone(), to.clone()];
            found.take_back(
                bench,
                (&last[&from], from),
                (&now[&to], &to),
                (parent, taken, is_circled),
            )?;
            for service in away {
                let store = bench.read(&service)?;
                now.insert(service, Arc::new(store));
            }
        }
        let Some(bench) = bench else {
            return Ok(None);
        };
        let stores = bench.give(&mut found.files)?;
        if let Some(differences) = &mut found.differences {
            differences.extend(stores);
        }
        Ok(Some(found))
    }

    /// Puts what a folder of `to` took back into `from`, for good where that is
    /// circled.
    fn take_back(
        &mut self,
        bench: &Bench,
        (last, from): (&SettingsBytecode, String),
        (now, to): (&SettingsBytecode, &str),
        (parent, taken, is_circled): (String, Vec<String>, bool),
    ) -> Result<()> {
        // Both sides can have moved something from there to there.
        let folder = format!("{:?}\0{from}\0{to}\0{parent}", self.by);
        let folder = format!("moved{}", short_hash(&folder));
        let mark = format!("{folder}to");
        let mut ops = vec![
            json!({ "op": "add", "service": to, "parent": parent, "name": mark, "class": "Folder", "id": mark }),
            json!({ "op": "add", "service": to, "parent": parent, "name": folder, "class": "Folder", "id": folder, "ref": "folder" }),
        ];
        ops.extend(
            taken
                .iter()
                .map(|id| json!({ "op": "move", "service": to, "path": id, "parent": "#folder" })),
        );
        if is_circled {
            ops.remove(0);
        }
        let files = bench.scripts(to, &taken)?;
        let held = bench.script_files(to)?;
        bench.change(&json!(ops))?;
        let (id, _) = bench
            .named(to, &folder)?
            .context("The folder is made above")?;
        bench.across((to, &id), (&from, &root_id(&bench.read(&from)?)?))?;
        let moved = files.into_iter().zip(bench.scripts(&from, &taken)?);
        let moved = moved.filter_map(|(was, stands)| Some((was?, stands?)));
        // The namesakes they stood before have other files without them.
        let mut left = bench.script_files(to)?;
        let left = held
            .into_iter()
            .filter_map(|(id, was)| Some((was, left.remove(&id)?)))
            .filter(|(was, now)| was != now && other_file_form(was).as_ref() != Some(now));
        let texts = moved.chain(left).filter_map(|(was, stands)| {
            let (was, source) = script_taken(&mut self.files, was)?;
            Some((was, stands, source))
        });
        for (was, stands, source) in texts.collect::<Vec<_>>() {
            let is_moved = holds(&stands, &folder);
            let folders = (stands.ancestors().skip(1)).take_while(|path| match is_moved {
                true => holds(path, &folder),
                false => !was.starts_with(path),
            });
            for path in folders {
                (self.files.entries).or_insert(path.to_path_buf(), SnapshotEntry::Directory);
                self.differences.iter_mut().for_each(|paths| {
                    paths.insert(path.to_path_buf());
                });
            }
            self.differences.iter_mut().for_each(|paths| {
                paths.insert(stands.clone());
            });
            self.files.entries.insert(stands, source);
            self.scripts.push(was);
        }
        let row = |document: &SettingsBytecode, id: &str| {
            row_of(document, id).context("A moved instance has a row")
        };
        let above = taken.iter().map(|id| {
            let above = |row: &usize| last.instances[*row].parent_index;
            let above = std::iter::successors(above(&row(last, id)?), above);
            let above = above.map(|row| last.instances[row].settings_id.clone());
            Ok((id.clone(), above.collect::<Vec<_>>()))
        });
        let mut was = names_to(last, row(last, &taken[0])?);
        was.pop();
        self.away.push(Away {
            above: above.collect::<Result<_>>()?,
            was,
            to: names_to(now, row(now, &parent)?),
            first: now.instances[row(now, &taken[0])?].name.clone(),
            from,
            folder,
            mark,
        });
        Ok(())
    }

    /// Has what the instances leave name targets by their places in the merge.
    /// `studio` can have added a reference there to what the files renamed in
    /// another store, which can have lost instances to this one meanwhile.
    fn refer_from_there(
        &self,
        studio: &ProjectSnapshot,
        merged: &mut ProjectSnapshot,
        changes: &MergeChanges,
    ) -> Result<()> {
        let left = self.away.iter().map(|away| &away.from);
        let left = left.collect::<HashSet<_>>();
        let stores = store_paths(merged)
            .map(|(service, path)| (left.contains(&service), path.clone()))
            .collect::<Vec<_>>();
        let mut apart = Vec::new();
        for (_, path) in stores.iter().cloned() {
            let sides = [studio, merged].map(|side| side.entries.get(&path));
            if let [
                Some(SnapshotEntry::File(was)),
                Some(SnapshotEntry::File(is)),
            ] = sides
                && !same_structure_frame(was, is)
            {
                let was = match changes.aligned_studio.get(&path) {
                    Some(aligned) => aligned.bare(),
                    None => SettingsBytecode::decode_structure(was)?,
                };
                apart.push((path, [was, SettingsBytecode::decode_structure(is)?]));
            }
        }
        let places = PlacesTaken::between(apart)?;
        for (_, path) in (stores.into_iter()).filter(|(left, _)| *left && !places.is_empty()) {
            if let Some(SnapshotEntry::File(store)) = merged.entries.get_mut(&path)
                && let Some(named) = places.named_in_store(store)?
            {
                *store = named.into();
            }
        }
        Ok(())
    }

    /// Moves what still stands in those folders of the merged project to
    /// where the marks are, and names it by that in the conflicts. Where the
    /// folder that took them is gone, they are back where they were, with what
    /// the other side still has there.
    pub(super) fn settle(
        self,
        sides: &SnapshotSides<'_>,
        merged: &mut ProjectSnapshot,
        conflicts: &mut [Conflict],
        changes: &mut MergeChanges,
    ) -> Result<()> {
        self.refer_from_there(sides.studio, merged, changes)?;
        let bench = Bench::new(merged)?;
        let mut brought = HashSet::new();
        let (mut placed, mut vacated) = (Vec::new(), self.scripts);
        for away in self.away.iter().rev() {
            let from = away.from.as_str();
            let Some((folder, _)) = bench.named(from, &away.folder)? else {
                continue;
            };
            let mut held = bench.children(from, &folder)?;
            let mut mark = None;
            for service in bench.stores.keys() {
                if mark.is_none() {
                    let found = bench.named(service, &away.mark)?;
                    mark = found.map(|(id, parent)| (service.as_str(), id, parent));
                }
            }
            let remove = |service, id| json!({ "op": "remove", "service": service, "path": id });
            let to = |service, id, parent| json!({ "op": "move", "service": service, "path": id, "parent": parent });
            let [mut files, mut stand] = match &mark {
                Some(_) => Default::default(),
                None => bench.follow_parents(away, &mut held)?,
            };
            files.extend(bench.scripts(from, &held)?);
            let mut service = from;
            if let Some((now, mark, parent)) = &mark {
                service = now;
                let store = bench.read(service)?;
                let above = |row: &usize| store.instances[*row].parent_index;
                let mut rows = std::iter::successors(row_of(&store, parent), above);
                if rows.any(|row| store.instances[row].settings_id == folder) {
                    return Err(Misplaced.into());
                }
                let mut folder = folder;
                if service != from {
                    folder = bench.across((from, &folder), (service, parent))?;
                    held = bench.children(service, &folder)?;
                }
                let mut ops = (held.iter())
                    .map(|id| to(service, id.clone(), parent.clone()))
                    .collect::<Vec<_>>();
                ops.extend([remove(service, folder), remove(service, mark.clone())]);
                bench.change(&json!(ops))?;
            } else {
                let mut parents = away.parents(&mut bench.read(from)?, &held);
                let last = bench.read(from)?;
                if (parents.iter()).any(|(_, parent)| row_of(&last, parent).is_none()) {
                    let store = &bench.stores[from];
                    let other = other_store(sides, store)?;
                    let paths = source_paths_by_settings_index(&other, store)?;
                    for (_, parent) in &parents {
                        let Some(row) = row_of(&other, parent) else {
                            continue;
                        };
                        let back = bench.bring_back(from, &other, row)?;
                        let ids = back.iter().map(|row| &other.instances[*row].settings_id);
                        brought.extend(ids.cloned());
                        for path in back.iter().filter_map(|row| paths[*row].as_ref()) {
                            let forms = [Some(path.clone()), other_file_form(path)];
                            let source = (forms.into_iter().flatten())
                                .find_map(|path| sides.studio.entries.get(&path));
                            if let Some(source) = source {
                                merged.entries.insert(path.clone(), source.clone());
                                placed.push(path.clone());
                            }
                        }
                    }
                    let mut now = bench.read(from)?;
                    parents = away.parents(&mut now, &held);
                    parents.retain(|(_, parent)| row_of(&now, parent).is_some());
                }
                let mut ops = (parents.into_iter())
                    .map(|(id, parent)| to(from, id.to_string(), parent.to_string()))
                    .collect::<Vec<_>>();
                ops.push(remove(from, folder));
                bench.change(&json!(ops))?;
            }
            stand.extend(bench.scripts(service, &held)?);
            let mut now = stand.into_iter();
            for was in files {
                let taken = was.clone().and_then(|was| script_taken(merged, was));
                let stood = taken.as_ref().map(|(was, _)| was.clone());
                vacated.extend(stood.or(was));
                if let (Some((_, source)), Some(Some(now))) = (taken, now.next()) {
                    merged.entries.insert(now.clone(), source);
                    placed.push(now);
                }
            }
        }
        changes.stands_twice |= !bench.new_ids(merged)?.is_subset(&brought);
        // The last first here too: it may have taken from what an earlier one holds.
        for away in self.away.iter().rev() {
            let parent = &away.above[0].1[0];
            let goes_back = row_of(&bench.read(&away.from)?, parent).is_some()
                || row_of(&other_store(sides, &bench.stores[&away.from])?, parent).is_some();
            let back = format!("puts it back under {}", away.was.join("/"));
            let stays = |path: &PathBuf| !holds(path, &away.folder);
            merged.entries.retain(|path, _| stays(path));
            changes.editor.retain(stays);
            changes.studio.retain(stays);
            for conflict in conflicts.iter_mut().chain(&mut changes.settled) {
                conflict.stands_at(&[away.from.clone(), away.folder.clone()], &away.to);
                if goes_back && conflict.detail.contains(&away.mark) {
                    conflict.detail = conflict.detail.replace("removes it", &back);
                }
                conflict.stands_at(
                    std::slice::from_ref(&away.mark),
                    std::slice::from_ref(&away.first),
                );
            }
        }
        for path in bench.give(merged)? {
            use crate::settings::equivalence::{
                SettingsAlignment, align_settings_bytes_to_reference,
            };
            // A script that had or lost a child by this has its other form.
            let paths = script_paths_of(&scripts_document(merged.entries.get(&path))?, &path)?;
            for (id, held) in paths_as_held(paths.clone(), |path| merged.entries.contains_key(path))
            {
                if held != paths[&id]
                    && let Some(source) = merged.entries.remove(&held)
                {
                    merged.entries.insert(paths[&id].clone(), source);
                    placed.push(paths[&id].clone());
                    vacated.push(held);
                }
            }
            let Some(SnapshotEntry::File(mut store)) = merged.entries.get(&path).cloned() else {
                continue;
            };
            // What was put back can stand behind its namesakes there, which names
            // their files. Studio gets them in the order of the files.
            let ordered = match sides.editor.entries.get(&path) {
                Some(SnapshotEntry::File(files)) => super::studio_order::named_as(files, &store)?,
                _ => None,
            };
            if let Some(ordered) = ordered {
                store = ordered.into();
                let entry = SnapshotEntry::File(store.clone());
                let named = script_paths_of(&scripts_document(Some(&entry))?, &path)?;
                let moves = (paths.into_iter())
                    .map(|(id, was)| (was, named[&id].clone()))
                    .filter(|(was, now)| was != now)
                    .filter_map(|(was, now)| {
                        let source = merged.entries.remove(&was)?;
                        vacated.push(was);
                        Some((now, source))
                    })
                    .collect::<Vec<_>>();
                placed.extend(moves.iter().map(|(now, _)| now.clone()));
                merged.entries.extend(moves);
                merged.entries.insert(path.clone(), entry);
            }
            let same = |side: &ProjectSnapshot| match side.entries.get(&path) {
                Some(SnapshotEntry::File(held)) => anyhow::Ok(matches!(
                    align_settings_bytes_to_reference(held, &store)?,
                    SettingsAlignment::Equivalent
                )),
                _ => Ok(false),
            };
            if same(sides.editor)? {
                let held = sides.editor.entries[&path].clone();
                merged.entries.insert(path.clone(), held);
                changes.editor.remove(&path);
            } else {
                changes.editor.insert(path.clone());
            }
            if same(sides.studio)? {
                changes.studio.remove(&path);
            } else {
                changes.studio.insert(path);
            }
        }
        vacated.extend(drop_left_files(&self.away, sides, merged)?);
        settle_placed_scripts(
            sides,
            &mut merged.entries,
            changes,
            &placed,
            &vacated,
            BTreeSet::new(),
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::support::{settings_document, settings_instance};

    /// The stores of two services, each with the id of its root and the ids, the
    /// classes and the parents of what stands in it. The names are the ids up to a `~`.
    type Store<'a> = (&'a str, &'a [(&'a str, &'a str, usize)]);

    fn side(stores: [Store<'_>; 2]) -> ProjectSnapshot {
        let services = ["ReplicatedStorage", "ServerStorage"]
            .into_iter()
            .zip(stores);
        let entries = services.map(|(service, (root, rows))| {
            let root = settings_instance(root, service, service, None);
            let rows = rows.iter();
            let rows = rows.map(|(id, class, above)| {
                let name = id.split('~').next().unwrap_or(id);
                settings_instance(*id, name, *class, Some(*above))
            });
            let store = settings_document([root].into_iter().chain(rows).collect());
            let store = SnapshotEntry::file(encode_settings_bytecode(&store).unwrap());
            (
                service_settings_path(&Path::new("src").join(service)),
                store,
            )
        });
        ProjectSnapshot {
            entries: entries.collect(),
        }
    }

    fn sides<'a>([last, files, studio]: [&'a ProjectSnapshot; 3]) -> SnapshotSides<'a> {
        SnapshotSides {
            baseline: Some(last),
            editor: files,
            studio,
            paired: None,
            aligned: None,
            lost: &[],
            circles: &[],
            beside: None,
        }
    }

    const KIT: (&str, &str, usize) = ("kit", "Folder", 0);
    const BOX: (&str, &str, usize) = ("box", "Folder", 0);

    #[test]
    fn a_merge_holds_what_both_sides_have_and_that_once() -> Result<()> {
        let both = side([("a", &[KIT, BOX]), ("b", &[])]);
        let without = side([("a", &[BOX]), ("b", &[])]);
        let twice = side([("a", &[KIT, BOX]), ("b", &[KIT])]);
        let new = side([("a", &[BOX]), ("b", &[])]);
        let roots = side([("a", &[KIT, BOX]), ("a", &[])]);
        for (what, sides_of, merged, holds) in [
            ("all of it", [&both, &both, &both], &both, true),
            ("one twice", [&both, &both, &both], &twice, false),
            ("a new one twice", [&new, &both, &new], &twice, true),
            ("an id of two stores", [&twice, &both, &both], &twice, true),
            (
                "one that both have is gone",
                [&both, &both, &both],
                &without,
                false,
            ),
            (
                "one that Studio removed is gone",
                [&both, &both, &without],
                &without,
                true,
            ),
            (
                "two services of one id",
                [&both, &both, &both],
                &roots,
                true,
            ),
        ] {
            assert_eq!(holds_each_once(&sides(sides_of), merged)?, holds, "{what}");
        }
        Ok(())
    }

    #[test]
    fn stores_share_ids_by_what_stands_in_them_alone() -> Result<()> {
        let apart = side([("a", &[KIT]), ("b", &[BOX])]);
        let roots = side([("a", &[KIT]), ("a", &[BOX])]);
        let shared = side([("a", &[KIT]), ("b", &[KIT])]);
        for (given, shares) in [
            ([&apart, &apart, &apart], false),
            ([&roots, &roots, &roots], false),
            ([&shared, &apart, &apart], true),
            ([&apart, &shared, &apart], true),
            ([&apart, &apart, &shared], true),
        ] {
            assert_eq!(shares_ids(&sides(given))?, shares);
        }
        Ok(())
    }

    #[test]
    fn only_what_the_project_lacks_is_new_on_the_bench() -> Result<()> {
        let project = side([("a", &[KIT]), ("b", &[BOX])]);
        let bench = Bench::new(&project)?;
        assert!(bench.new_ids(&project)?.is_empty());
        let service = "ServerStorage";
        bench.change(&json!([
            { "op": "add", "service": service, "parent": "box", "name": "Pin", "class": "Folder", "id": "pin" },
        ]))?;
        assert_eq!(bench.new_ids(&project)?, HashSet::from(["pin".into()]));
        Ok(())
    }

    /// Of what goes back, one's parent stands in another service by now.
    #[test]
    fn what_goes_back_follows_its_parent_to_another_service() -> Result<()> {
        let (tool, pin) = (("tool", "ModuleScript", 2), ("pin", "ModuleScript", 2));
        let taken = ("taken", "Folder", 0);
        let project = side([("a", &[KIT, taken, tool, pin]), ("b", &[BOX])]);
        let bench = Bench::new(&project)?;
        let above = [("tool", "box"), ("pin", "kit")];
        let above =
            above.map(|(id, parent)| (id.to_string(), vec![parent.to_string(), "a".into()]));
        let away = Away {
            from: "ReplicatedStorage".into(),
            folder: "taken".into(),
            mark: "mark".into(),
            above: above.into(),
            to: Vec::new(),
            first: String::new(),
            was: Vec::new(),
        };
        let mut held = vec!["tool".to_string(), "pin".to_string()];
        let moved = bench.follow_parents(&away, &mut held)?;
        let paths = [
            "src/ReplicatedStorage/taken/tool.luau",
            "src/ServerStorage/box/tool.luau",
        ];
        assert_eq!(moved, paths.map(|path| vec![Some(PathBuf::from(path))]));
        assert_eq!(held, ["pin"]);
        let there = bench.read("ServerStorage")?;
        let row = there.instances.iter().position(|row| row.name == "tool");
        let names = names_to(&there, row.context("It did not go there")?);
        assert_eq!(names, ["ServerStorage", "box", "tool"]);
        assert_eq!(bench.children("ReplicatedStorage", "taken")?, ["pin"]);
        Ok(())
    }

    /// The other side can have an instance here by what it moved around it, which
    /// this side left where it was.
    #[test]
    fn what_both_sides_moved_here_stays_where_each_moved_it() {
        let store = |rows: &[(&str, usize)]| {
            let root = settings_instance("root", "Workspace", "Workspace", None);
            let rows = rows.iter();
            let rows = rows.map(|(id, above)| settings_instance(*id, *id, "Folder", Some(*above)));
            settings_document([root].into_iter().chain(rows).collect())
        };
        let was = HashMap::from([("pin", "kit"), ("kit", "far")]);
        let alone = store(&[("pin", 0)]);
        let (along, both) = (
            store(&[("kit", 0), ("pin", 1)]),
            store(&[("kit", 0), ("pin", 0)]),
        );
        for (other, stays) in [
            (&alone, true),
            (&along, false),
            (&both, true),
            (&store(&[]), false),
        ] {
            let [files, other] = [&alone, other].map(|store| Took::new(store, &was));
            assert_eq!(files.stays_with(&other, "pin"), stays);
        }
    }

    fn held(side: &ProjectSnapshot) -> (PathBuf, Arc<SettingsBytecode>) {
        let (path, store) = side.entries.iter().next_back().unwrap();
        let SnapshotEntry::File(store) = store else {
            panic!("no store")
        };
        let store = SettingsBytecode::held_structure(store).unwrap();
        (path.clone(), store)
    }

    /// The files moved a script before its namesake, each of which takes the file
    /// of the other by that.
    #[test]
    fn a_script_moved_before_its_namesake_keeps_its_text() -> Result<()> {
        let script = |id, above| (id, "ModuleScript", above);
        let (moved, own, part) = (script("Main~1", 0), script("Main~2", 0), script("Part", 1));
        let with_texts = |stores: [Store<'_>; 2]| -> Result<ProjectSnapshot> {
            let mut side = side(stores);
            for (path, id) in texts(&side)? {
                let text = SnapshotEntry::file(format!("return '{id}'").into_bytes());
                for folder in path
                    .ancestors()
                    .skip(1)
                    .filter(|path| path.parent().is_some())
                {
                    (side.entries).insert(folder.to_path_buf(), SnapshotEntry::Directory);
                }
                side.entries.insert(path, text);
            }
            Ok(side)
        };
        let last = with_texts([("a", &[moved]), ("b", &[own, part])])?;
        let files = with_texts([("a", &[]), ("b", &[moved, own, script("Part", 2)])])?;
        let studio = with_texts([("a", &[moved]), ("b", &[own, part, ("New", "Folder", 0)])])?;
        let (merged, asked, changes) = super::super::merge::merge_snapshots_with_changes(
            Some(&last),
            &files,
            &studio,
            ConflictPreference::None,
            None,
        )?;
        assert!(asked.is_empty(), "{asked:?}");
        let held = texts(&merged)?;
        assert_eq!(held.len(), 3);
        for (path, id) in held {
            let text = SnapshotEntry::file(format!("return '{id}'").into_bytes());
            assert!(merged.entries[&path] == text, "{}", path.display());
        }
        let paths = [&files, &studio]
            .into_iter()
            .flat_map(|side| side.entries.keys());
        for path in paths.filter(|path| !is_store_path(path)) {
            for (side, changed) in [(&files, &changes.editor), (&studio, &changes.studio)] {
                let differs = side.entries.get(path) != merged.entries.get(path);
                assert_eq!(changed.contains(path), differs, "{}", path.display());
            }
        }
        Ok(())
    }

    /// The files of the scripts of `side` with their ids.
    fn texts(side: &ProjectSnapshot) -> Result<Vec<(PathBuf, String)>> {
        let mut texts = Vec::new();
        for (_, path) in store_paths(side) {
            let scripts = scripts_document(side.entries.get(path))?;
            let paths = script_paths_of(&scripts, path)?;
            texts.extend(paths.into_iter().map(|(id, path)| (path, id)));
        }
        Ok(texts)
    }

    #[test]
    fn what_studio_moved_too_stays_whatever_its_id() -> Result<()> {
        let last = side([("a", &[KIT]), ("b", &[BOX])]);
        let files = side([("a", &[]), ("b", &[BOX, KIT])]);
        let (store, now) = held(&files);
        let was = HashMap::from([("kit", "a"), ("box", "b")]);
        for (there, stays) in [("kit", true), ("kit~2", true), ("other", false)] {
            let studio = side([("a", &[]), ("b", &[BOX, (there, "Folder", 0)])]);
            let sides = sides([&last, &files, &studio]);
            let both = moved_in_studio_too(&store, &sides, &was, &now, &["kit".into()])?;
            assert_eq!(both.contains("kit"), stays, "{there}");
        }
        Ok(())
    }

    fn found(sides: &SnapshotSides<'_>) -> Result<MovedAcross> {
        let found = MovedAcross::find(sides, None, (ConflictSide::Editor, false))?;
        found.context("The files moved something to another service")
    }

    #[test]
    fn what_both_sides_moved_into_a_moved_folder_is_taken_out_of_it_once() -> Result<()> {
        let row = |id, above| (id, "Folder", above);
        let last = side([("a", &[KIT]), ("b", &[BOX, row("pin", 0), row("rod", 0)])]);
        let files = side([("a", &[]), ("b", &[BOX, KIT, row("pin", 2), row("rod", 3)])]);
        let studio = side([("a", &[KIT]), ("b", &[BOX, row("pin", 1), row("rod", 1)])]);
        let found = found(&sides([&last, &files, &studio]))?;
        let from = found.away.iter().map(|away| away.from.as_str());
        assert_eq!(
            from.collect::<Vec<_>>(),
            ["ServerStorage", "ReplicatedStorage"]
        );
        Ok(())
    }

    /// What the merge of the stores left of a move, and whether an instance would
    /// stand twice by it, or none where it would stand in itself.
    #[test]
    fn what_a_merge_left_of_a_move_stands_once_or_says_so() -> Result<()> {
        type Rows<'a> = &'a [(&'a str, &'a str, usize)];
        let (new, home) = (("new", "Folder", 0), ("home", "Folder", 0));
        let kit = ("kit", "Folder", 1);
        let (in_box, in_new, in_home): (Rows<'_>, Rows<'_>, Rows<'_>) =
            (&[BOX, kit], &[new, kit], &[home, kit]);
        let cases: [(&str, [Rows<'_>; 2], Rows<'_>, Option<bool>); 3] = [
            ("in itself", [&[KIT], &[BOX]], in_box, None),
            ("both parents gone", [in_home, &[]], in_new, Some(false)),
            ("there already", [&[KIT], &[BOX]], in_box, Some(true)),
        ];
        for (what, last, files, twice) in cases {
            let last = side([("a", last[0]), ("b", last[1])]);
            let files = side([("a", &[]), ("b", files)]);
            let sides = sides([&last, &files, &last]);
            let found = found(&sides)?;
            let (folder, mark) = (found.away[0].folder.clone(), found.away[0].mark.clone());
            let folder = (folder.as_str(), "Folder", 0);
            let mark = |above| (mark.as_str(), "Folder", above);
            let mut merged = match twice {
                None => side([
                    ("a", &[folder, kit, ("box", "Folder", 2), mark(3)]),
                    ("b", &[]),
                ]),
                Some(false) => side([("a", &[folder, kit]), ("b", &[])]),
                Some(true) => side([("a", &[folder, kit]), ("b", &[BOX, mark(1), KIT])]),
            };
            let mut changes = MergeChanges::default();
            let settled = found.settle(&sides, &mut merged, &mut [], &mut changes);
            let Some(twice) = twice else {
                assert!(settled.unwrap_err().is::<Misplaced>(), "{what}");
                continue;
            };
            settled.context(what)?;
            assert_eq!(changes.stands_twice, twice, "{what}");
        }
        Ok(())
    }

    /// The files moved the kit here and others of this service into it, which Studio
    /// moved in this service as well.
    #[test]
    fn what_goes_along_into_a_moved_folder_is_what_both_sides_moved() -> Result<()> {
        let folder = |id, above| (id, "Folder", above);
        let (pin, rod, own) = (folder("pin", 1), folder("rod", 1), folder("own", 1));
        let last = side([("a", &[KIT]), ("b", &[BOX])]);
        let studio = side([("a", &[]), ("b", &[BOX, pin, rod, own, folder("new", 1)])]);
        let was = [
            ("kit", "a"),
            ("box", "b"),
            ("pin", "b"),
            ("rod", "b"),
            ("own", "pin"),
        ];
        let was = HashMap::from(was);
        let into = folder("kit", 0);
        type Rows<'a> = &'a [(&'a str, &'a str, usize)];
        type Along<'a> = Option<(&'a str, &'a [&'a str])>;
        let cases: [(&str, Rows<'_>, &[&str], Along<'_>); 7] = [
            (
                "one",
                &[BOX, into, folder("pin", 2)],
                &[],
                Some(("kit", &["pin"])),
            ),
            (
                "one that stays already",
                &[BOX, into, folder("pin", 2)],
                &["pin"],
                None,
            ),
            ("one elsewhere", &[BOX, into, folder("pin", 1)], &[], None),
            ("a new one", &[BOX, into, folder("new", 2)], &[], None),
            (
                "two",
                &[BOX, into, folder("pin", 2), folder("rod", 2)],
                &[],
                Some(("kit", &["pin", "rod"])),
            ),
            (
                "one below the other",
                &[BOX, into, folder("pin", 2), folder("rod", 3)],
                &[],
                Some(("kit", &["pin"])),
            ),
            (
                "one that only came along",
                &[BOX, into, folder("own", 4), folder("pin", 2)],
                &[],
                Some(("kit", &["pin"])),
            ),
        ];
        for (what, rows, stay, along) in cases {
            let files = side([("a", &[]), ("b", rows)]);
            let (store, now) = held(&files);
            let sides = sides([&last, &files, &studio]);
            let stay = stay.iter().map(ToString::to_string).collect();
            let found = moved_along_too(&store, &sides, &was, &now, (&["kit".into()], &stay))?;
            let along = along.map(|(parent, ids)| {
                let ids = ids.iter().map(ToString::to_string);
                (parent.to_string(), ids.collect::<Vec<_>>())
            });
            assert_eq!(found, along, "{what}");
        }
        Ok(())
    }

    /// What stood above the other at the last sync stands below it where the
    /// files took both.
    #[test]
    fn what_goes_back_goes_below_what_went_back_before_it() {
        let mut store = settings_document(vec![
            settings_instance("root", "Workspace", "Workspace", None),
            settings_instance("taken", "Taken", "Folder", Some(0)),
            settings_instance("inner", "Inner", "Folder", Some(1)),
            settings_instance("outer", "Outer", "Folder", Some(2)),
        ]);
        let ids = ["outer", "inner", "root"].map(String::from);
        let [outer, inner, root] = ids.clone();
        let away = Away {
            from: "Workspace".into(),
            folder: "taken".into(),
            mark: "mark".into(),
            above: vec![
                (outer.clone(), vec![root.clone()]),
                (inner, vec![outer, root]),
            ],
            to: Vec::new(),
            first: String::new(),
            was: Vec::new(),
        };
        let parents = away.parents(&mut store, &ids);
        assert_eq!(parents, [("outer", "root"), ("inner", "outer")]);
    }

    /// A capture gives each service the same id, which does not hide that an
    /// instance moved from one right into another.
    #[test]
    fn what_both_sides_moved_into_the_same_service_stands_there_and_asks_nothing() -> Result<()> {
        let (shelf, tool) = (("shelf", "Folder", 0), ("tool", "Folder", 0));
        let made = ("made", "Folder", 0);
        for roots in [["a", "b"], ["1", "1"]] {
            let project = |below: [&[(&str, &str, usize)]; 2]| {
                side([(roots[0], below[0]), (roots[1], below[1])])
            };
            for (what, last, files, studio, stand) in [
                (
                    "right into it",
                    project([&[KIT], &[]]),
                    project([&[made], &[KIT]]),
                    project([&[], &[KIT]]),
                    &["kit"][..],
                ),
                (
                    "along with another and right into it",
                    project([&[KIT, shelf, ("tool", "Folder", 2)], &[]]),
                    project([&[shelf], &[KIT, ("tool", "Folder", 1)]]),
                    project([&[KIT, shelf], &[tool]]),
                    &["kit", "tool"],
                ),
            ] {
                let (merged, asked, _) = super::super::merge::merge_snapshots_with_changes(
                    Some(&last),
                    &files,
                    &studio,
                    ConflictPreference::None,
                    None,
                )?;
                assert_eq!(asked.len(), 0, "{what} {roots:?}: {asked:?}");
                let mut stands = Vec::new();
                for (_, path) in store_paths(&merged) {
                    let store = super::settings_document(merged.entries.get(path))?;
                    stands.extend(below_root(&store).map(str::to_string));
                }
                for id in ["kit", "tool"] {
                    let count = stands.iter().filter(|one| *one == id).count();
                    let once = usize::from(stand.contains(&id));
                    assert_eq!(count, once, "{what} {roots:?}: {stands:?}");
                }
            }
        }
        Ok(())
    }
}
