//! The order in which Studio holds same-named siblings, by which a push names
//! them. A push leaves what stood in Studio in its order, however the files
//! have it, and puts what comes behind it, so the state it holds of Studio
//! has to stand in that order and not in the files'.

use std::ops::Bound;

use super::merge::{script_paths_of, scripts_document};
use super::unlike_rows::{store_changed, with_the_files_ids};
use super::*;
use crate::editor::paths::build_editor_instance_paths_for_indices;
use crate::settings::bytecode::blocks::{
    EditedStore, decode_rows_with_structure, is_block_store, same_structure_frame,
};
use crate::settings::bytecode::{for_each_reference, for_each_reference_mut};
use crate::settings::equivalence::{
    canonicalize_instances, settings_documents_positionally_equivalent,
};
use crate::settings::instance::{order_reparented_instances_last, rows_by_id};
use crate::snapshot::export::is_store_path;
use crate::system::files::read_file_if_present;

/// The stores whose siblings Studio has in another order than the files.
pub(super) type StudiosOrder = BTreeMap<PathBuf, InStudio>;

/// The instances of a store of the files as Studio has them.
#[derive(Clone)]
pub(crate) struct InStudio {
    store: SettingsBytecode,
    apart: Apart,
    /// Of the same-named ones.
    places: Vec<Place>,
}

/// The siblings of a store that Studio has in another order than the files, in
/// that order.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Apart {
    pub(crate) ids: Vec<String>,
    /// Whether that moves one among those of its name.
    pub(crate) namesakes: bool,
}

/// The path of an instance and its ordinals in one copy, with those it has in
/// another where they are others.
type Place = ((Vec<String>, Vec<usize>), Vec<usize>);

#[derive(Clone, Default)]
pub(crate) struct Places(ahash::AHashMap<(Vec<String>, Vec<usize>), Vec<usize>>);

impl Places {
    /// Gives the instance at `segments` its other place.
    fn stand(&self, segments: &[String], ordinals: &mut Vec<usize>) {
        if !self.0.is_empty()
            && let Some(place) = (self.0).get(&(segments.to_vec(), ordinals.clone()))
        {
            ordinals.clone_from(place);
        }
    }

    pub(crate) fn name(&self, change: &mut EditorPropertyChange) {
        if self.0.is_empty() {
            return;
        }
        self.stand(&change.path_segments, &mut change.path_ordinals);
        for value in change.properties.values_mut() {
            refer_by(value, self);
        }
    }

    /// Has an import, made from the files, put its roots at the other places.
    pub(crate) fn name_import(&self, import: &mut crate::editor::types::EditorBinaryImport) {
        if self.0.is_empty() {
            return;
        }
        for group in import.groups.iter_mut().filter(|group| group.additive) {
            for root in &mut group.root_paths {
                self.stand(&root.path_segments, &mut root.path_ordinals);
            }
        }
        import.imported = std::sync::OnceLock::new();
        let by_path = std::mem::take(&mut import.post_apply_properties_by_path);
        import.post_apply_properties_by_path = (by_path.into_iter())
            .map(|(key, names)| {
                let Some((path, numbers)) = key.rsplit_once('\u{1}') else {
                    return (key, names);
                };
                let segments = path.split('\0').map(str::to_owned).collect::<Vec<_>>();
                let numbers = numbers.split_terminator('\0').map(str::parse);
                let Ok(mut ordinals) = numbers.collect::<std::result::Result<Vec<_>, _>>() else {
                    return (key, names);
                };
                self.stand(&segments, &mut ordinals);
                let key = crate::bytecode::edit::instance_path_parts_key(&segments, &ordinals);
                (key, names)
            })
            .collect();
    }

    /// Has the references of `store` that lead to these places name the other
    /// ones.
    pub(crate) fn refer(&self, store: &mut Vec<u8>) -> Result<()> {
        if !is_block_store(store) {
            return Ok(());
        }
        let services = (self.0.keys())
            .map(|(segments, _)| segments[0].as_str())
            .collect::<ahash::AHashSet<_>>();
        let into_them = |value: &Value| {
            let mut found = false;
            for_each_reference(value, &mut |reference| {
                found |= (reference.get("pathSegments"))
                    .and_then(|segments| segments[0].as_str())
                    .is_some_and(|service| services.contains(service));
            });
            found
        };
        let (mut document, mut edited) = EditedStore::decode(store)?;
        edited.materialize_where(&mut document, Some(&services), into_them)?;
        for instance in &mut document.instances {
            for value in instance.properties.values_mut() {
                refer_by(value, self);
            }
        }
        *store = edited.encode(&document)?;
        Ok(())
    }
}

/// Where the files have the instance at a place of Studio's.
fn told_by_studio(((segments, files), studio): Place) -> Place {
    ((segments, studio), files)
}

fn places_apart(from: &SettingsBytecode, to: &SettingsBytecode) -> Vec<Place> {
    let paths = |store: &SettingsBytecode| {
        let rows = (0..store.instances.len()).collect::<Vec<_>>();
        let service = store_service(store).unwrap_or_default();
        build_editor_instance_paths_for_indices(store, service, &rows)
    };
    let (here, there) = rayon::join(|| paths(from), || paths(to));
    let stood = rows_by_id(&from.instances, &to.instances);
    (here.into_iter())
        .filter_map(|(row, here)| {
            let there = there.get(&stood[row]?)?;
            (there.path_segments == here.path_segments && there.path_ordinals != here.path_ordinals)
                .then(|| {
                    let place = (here.path_segments, here.path_ordinals);
                    (place, there.path_ordinals.clone())
                })
        })
        .collect()
}

/// That order once Studio holds what `files` say. `studio` is what it held
/// before, under the ids of the files' where a store could take them, and
/// `prepared` has the stores a comparison paired.
pub(super) fn studios_order(
    files: &ProjectSnapshot,
    studio: &ProjectSnapshot,
    prepared: &HashMap<PathBuf, PreparedEditorSettingsChange>,
) -> Result<StudiosOrder> {
    (files.entries.par_iter())
        .filter_map(|(path, files)| {
            let (SnapshotEntry::File(files), Some(SnapshotEntry::File(studio))) =
                (files, studio.entries.get(path))
            else {
                return None;
            };
            if files == studio || !is_store_path(path) {
                return None;
            }
            let order = match prepared.get(path) {
                Some(change) => Ok(in_studios_order(&change.current, &change.previous)),
                None => order_of_copies(files, studio),
            };
            Some(order.transpose()?.map(|order| (path.clone(), order)))
        })
        .collect()
}

/// The order of the instances of `files` in Studio's copy of the store.
pub(super) fn order_of_copies(files: &[u8], studio: &[u8]) -> Result<Option<InStudio>> {
    if same_structure_frame(files, studio) {
        return Ok(None);
    }
    let read = |store: &[u8]| SettingsBytecode::held_structure(store);
    let (here, there) = rayon::join(|| read(files), || read(studio));
    let (here, there) = (here?, there?);
    let told = here.instances.len() == there.instances.len()
        && (rows_by_id(&here.instances, &there.instances).iter())
            .zip(&here.instances)
            .all(|(was, now)| {
                was.is_some_and(|was| {
                    let was = &there.instances[was];
                    was.name == now.name && was.class_name == now.class_name
                })
            });
    if told {
        return Ok(in_studios_order(&here, &there));
    }
    let mut names = ahash::AHashSet::with_capacity(here.instances.len());
    if (here.instances.iter()).all(|row| names.insert((row.parent_index, row.name.as_str()))) {
        return Ok(None);
    }
    let read = |store: &[u8]| settings_document(Some(&SnapshotEntry::File(store.to_vec())));
    let (here, there) = rayon::join(|| read(files), || read(studio));
    let (here, mut there) = (here?, there?);
    if settings_documents_positionally_equivalent(&here, &there)
        || !align_settings_ids_to_reference(&here, &mut there)
    {
        return Ok(None);
    }
    Ok(in_studios_order(&here, &there))
}

/// The instances of `files` as they stand in Studio, which held `studio`
/// before, where that moves one among its siblings.
fn in_studios_order(files: &SettingsBytecode, studio: &SettingsBytecode) -> Option<InStudio> {
    let (store, apart) = moved_apart(files, studio)?;
    let places = match apart.namesakes {
        true => places_apart(files, &store),
        false => Vec::new(),
    };
    Some(InStudio {
        store,
        apart,
        places,
    })
}

pub(super) fn moved_apart(
    files: &SettingsBytecode,
    studio: &SettingsBytecode,
) -> Option<(SettingsBytecode, Apart)> {
    let in_place = files.instances.len() == studio.instances.len()
        && (files.instances.par_iter().zip(&studio.instances)).all(|(now, was)| {
            now.settings_id == was.settings_id
                && now.parent_index == was.parent_index
                && now.class_name == was.class_name
        });
    if in_place {
        return None;
    }
    let stood = rows_by_id(&files.instances, &studio.instances);
    let mut last = vec![None; files.instances.len()];
    let mut places = Vec::with_capacity(files.instances.len());
    let (mut replaced, mut holders) = (Vec::new(), ahash::AHashSet::new());
    for (row, instance) in files.instances.iter().enumerate() {
        let place = match stood[row].map(|was| (was, &studio.instances[was])) {
            Some((at, was)) if was.class_name == instance.class_name => {
                let parent = instance.parent_index.and_then(|parent| stood[parent]);
                (usize::from(parent != was.parent_index), at)
            }
            // Another class is another instance, put behind the rest.
            Some((at, _)) => {
                replaced.push(at);
                (2, row)
            }
            None => (2, row),
        };
        places.push(place);
        if let Some(parent) = instance.parent_index
            && last[parent].replace(place) > Some(place)
        {
            holders.insert(parent);
        }
    }
    if holders.is_empty() {
        return None;
    }
    let mut last = ahash::AHashMap::new();
    let mut namesakes = false;
    for (instance, place) in files.instances.iter().zip(places) {
        if let Some(parent) = instance
            .parent_index
            .filter(|parent| holders.contains(parent))
        {
            let before = last.insert((parent, instance.name.as_str()), place);
            namesakes |= before > Some(place);
        }
    }
    let (mut store, mut studio) = (files.bare(), studio.bare());
    for row in replaced {
        studio.instances[row].settings_id.clear();
    }
    order_reparented_instances_last(&mut store, &studio)?;
    let holders = (holders.iter())
        .map(|holder| files.instances[*holder].settings_id.as_str())
        .collect::<ahash::AHashSet<_>>();
    let stand_apart = |row: &&SettingsBytecodeInstance| {
        let holder = row.parent_index.map(|holder| &store.instances[holder]);
        holder.is_some_and(|holder| holders.contains(holder.settings_id.as_str()))
    };
    let ids = store.instances.iter().filter(stand_apart);
    let ids = ids.map(|row| row.settings_id.clone()).collect();
    Some((store, Apart { ids, namesakes }))
}

/// The stores whose same-named siblings `studio`, with the ids of the
/// `files`', has in another order, with the instances of either.
fn stores_in_disorder(
    files: &ProjectSnapshot,
    studio: &ProjectSnapshot,
) -> Result<BTreeMap<PathBuf, [Arc<SettingsBytecode>; 2]>> {
    (studio.entries.par_iter())
        .filter_map(|(path, studio)| {
            let (SnapshotEntry::File(studio), Some(SnapshotEntry::File(files))) =
                (studio, files.entries.get(path))
            else {
                return None;
            };
            if studio == files || !is_store_path(path) || same_structure_frame(files, studio) {
                return None;
            }
            let read = |store: &[u8]| SettingsBytecode::held_structure(store);
            let pair = read(files).and_then(|files| Ok([files, read(studio)?]));
            let pair = pair.map(|[files, studio]| {
                let (_, apart) = moved_apart(&files, &studio)?;
                (apart.namesakes).then(|| (path.clone(), [files, studio]))
            });
            pair.transpose()
        })
        .collect()
}

/// The stores that a comparison of the `compared` files leaves out, where a
/// reference to one of same-named siblings names it by another place in Studio
/// than in the project at `root`.
pub(super) fn stores_beside(
    root: &Path,
    synced: &SyncedFiles,
    compared: &ProjectSnapshot,
) -> Result<StudiosOrder> {
    let mut beside = StudiosOrder::new();
    for (path, apart) in kept_order(&synced.path)? {
        let file = root.join(&path);
        if !apart.namesakes || compared.entries.contains_key(&path) || !file.is_file() {
            continue;
        }
        let Some(held) = synced.kept(&path) else {
            continue;
        };
        let store = as_kept(&SettingsBytecode::decode_structure(&held)?, &apart);
        let places = places_apart(&SettingsBytecode::read_structure_file(&file)?, &store);
        let store = InStudio {
            store,
            apart,
            places,
        };
        beside.insert(path, store);
    }
    Ok(beside)
}

/// The stores whose order the references and script files of a held copy of
/// Studio go by, wherever that is not the one the copy has them in.
pub(super) type HeldNames = BTreeMap<PathBuf, Vec<u8>>;

/// Has the references and the script files of `studio` name each instance by
/// the place it has in the files, as those do, or by Studio's in a store that
/// is in no other order there, and answers the script files that this moved, or
/// `None` where all did. What was `captured` goes by Studio's order until then,
/// and the rest by the `held` names. `aligned` is `studio` with the ids of the
/// files', and `order` has the stores that neither of them has.
fn refer_as_the_files(
    files: &ProjectSnapshot,
    aligned: &ProjectSnapshot,
    studio: &mut ProjectSnapshot,
    (captured, held): (impl Fn(&Path) -> bool + Sync, &HeldNames),
    order: &StudiosOrder,
) -> Result<Option<Vec<PathBuf>>> {
    let mut stores = stores_in_disorder(files, aligned)?;
    let beside = (order.iter())
        .filter(|(path, _)| !files.entries.contains_key(*path))
        .flat_map(|(_, store)| store.places.iter().cloned().map(told_by_studio));
    let places = (stores.values()).flat_map(|[files, studio]| places_apart(studio, files));
    let by_studio = Places(places.chain(beside).collect());
    let bytes = |side: &ProjectSnapshot, path: &Path| match side.entries.get(path) {
        Some(SnapshotEntry::File(store)) => Some(store.clone()),
        _ => None,
    };
    for (path, named) in held.iter().filter(|(path, _)| !captured(path)) {
        if let (false, Some(files), Some(stands)) = (
            stores.contains_key(path),
            bytes(files, path),
            bytes(aligned, path),
        ) && !same_structure_frame(&files, named)
        {
            let stands = SettingsBytecode::held_structure(&stands)?;
            stores.insert(path.clone(), [stands.clone(), stands]);
        }
    }
    let (mut by_held, mut moved) = (Places::default(), Vec::new());
    for (path, [wanted, stands]) in &stores {
        let named = match held.get(path) {
            Some(named) => SettingsBytecode::held_structure(named)?,
            None => stands.clone(),
        };
        by_held.0.extend(places_apart(&named, wanted));
        let named = if captured(path) { stands } else { &named };
        let moves = renamed_scripts(aligned, path, [named, wanted])?;
        moved.extend(moves.iter().map(|(from, _)| from.clone()));
        move_files(studio, moves);
    }
    if by_studio.0.is_empty() && by_held.0.is_empty() {
        return Ok(None);
    }
    let stores = (studio.entries.par_iter_mut()).filter(|(path, _)| is_store_path(path));
    stores.try_for_each(|(path, entry)| match entry {
        SnapshotEntry::File(store) if captured(path) => by_studio.refer(store),
        SnapshotEntry::File(store) => by_held.refer(store),
        _ => Ok(()),
    })?;
    Ok(Some(moved))
}

/// The script files of the store at `path` of `side` that are others by the
/// second order of its instances than by the first.
fn renamed_scripts(
    side: &ProjectSnapshot,
    path: &Path,
    orders: [&SettingsBytecode; 2],
) -> Result<Vec<(PathBuf, PathBuf)>> {
    let scripts = scripts_document(side.entries.get(path))?;
    let paths = |like: &SettingsBytecode| {
        let mut ordered = scripts.clone();
        order_reparented_instances_last(&mut ordered, like);
        script_paths_of(&ordered, path)
    };
    let [from, to] = [paths(orders[0])?, paths(orders[1])?];
    let moves = (from.into_iter()).map(|(id, from)| (from, to[&id].clone()));
    Ok(moves.filter(|(from, to)| from != to).collect())
}

/// What Studio held at the `paths` of a push, for its undo: by the names and the
/// order of the `last` sync, which is what the files get back, where `studio`
/// goes by others. That is the order of the `files` where it has namesakes in
/// another, else its own. `aligned` is it with the ids of the files', and the
/// script files that this moves go to the `paths`. `apart` is the order kept
/// beside that sync, and what is `unsaid` stays out of it.
pub(super) fn as_last_synced(
    (last, apart, unsaid): (&SyncedFiles, &KeptOrder, &super::silence::Unsaid),
    [files, aligned, studio]: [&ProjectSnapshot; 3],
    captured: impl Fn(&Path) -> bool,
    paths: &mut HashSet<PathBuf>,
) -> Result<Option<ProjectSnapshot>> {
    let (mut moves, mut places) = (Vec::new(), Places::default());
    let mut stores = Vec::new();
    for path in paths.iter().filter(|path| is_store_path(path)) {
        let (Some(SnapshotEntry::File(there)), Some(SnapshotEntry::File(stands))) =
            (files.entries.get(path), aligned.entries.get(path))
        else {
            continue;
        };
        let known = apart.get(path).is_some_and(|apart| apart.namesakes);
        if !known && (!captured(path) || same_structure_frame(there, stands)) {
            continue;
        }
        let Some(synced) = last.kept(path) else {
            continue;
        };
        let read = |store: &[u8]| SettingsBytecode::held_structure(store);
        let [there, stands, synced] = [read(there)?, read(stands)?, read(&synced)?];
        let in_disorder = moved_apart(&there, &stands).is_some_and(|(_, apart)| apart.namesakes);
        let named = if in_disorder { &there } else { &stands };
        let renamed = renamed_scripts(aligned, path, [named, &synced])?;
        let [from, to] = [named, &synced].map(|like| {
            let mut ordered = stands.bare();
            order_reparented_instances_last(&mut ordered, like);
            ordered
        });
        let moved = places_apart(&from, &to);
        if !moved.is_empty() {
            moves.extend(renamed);
            places.0.extend(moved);
            stores.push((path.clone(), synced));
        }
    }
    if stores.is_empty() && !paths.iter().any(|path| unsaid.contains_key(path)) {
        return Ok(None);
    }
    let held =
        |(path, _): &(&PathBuf, &SnapshotEntry)| !is_store_path(path) || paths.contains(*path);
    let entries = studio.entries.iter().filter(held);
    let entries = entries.map(|(path, entry)| (path.clone(), entry.clone()));
    let mut before = ProjectSnapshot {
        entries: entries.collect(),
    };
    super::silence::leave_unsaid(&mut before, unsaid)?;
    paths.extend(
        moves
            .iter()
            .flat_map(|(from, to)| [from.clone(), to.clone()]),
    );
    move_files(&mut before, moves);
    for (path, synced) in stores {
        if let Some(SnapshotEntry::File(store)) = before.entries.get_mut(&path) {
            *store = in_order(store, &synced)?;
        }
    }
    if places.0.is_empty() {
        return Ok(Some(before));
    }
    (before.entries.par_iter_mut()).try_for_each(|(path, entry)| match entry {
        SnapshotEntry::File(store) if is_store_path(path) => places.refer(store),
        _ => Ok(()),
    })?;
    Ok(Some(before))
}

/// The ids of the files' for the instances of the stores that were `captured`
/// and have same-named siblings in the order `kept` of them, where what those
/// hold does not speak against it.
pub(super) fn ids_in_kept_order(
    files: &ProjectSnapshot,
    studio: &ProjectSnapshot,
    kept: &KeptOrder,
    captured: impl Fn(&Path) -> bool,
) -> Result<HashMap<PathBuf, Vec<String>>> {
    let mut told = HashMap::new();
    let apart = kept
        .iter()
        .filter(|(path, apart)| apart.namesakes && captured(path));
    for (path, apart) in apart {
        let sides = [files, studio].map(|side| side.entries.get(path));
        if let [
            Some(SnapshotEntry::File(files)),
            Some(SnapshotEntry::File(studio)),
        ] = sides
            && let Some(ids) = ids_as_kept([files, studio], apart)?
        {
            told.insert(path.clone(), ids);
        }
    }
    Ok(told)
}

fn ids_as_kept([files, studio]: [&[u8]; 2], apart: &Apart) -> Result<Option<Vec<String>>> {
    let read = |store: &[u8]| SettingsBytecode::held_structure(store);
    let (here, there) = (read(files)?, read(studio)?);
    let service = store_service(&here).unwrap_or_default();
    let places = |store: &SettingsBytecode| {
        let rows = (0..store.instances.len()).collect::<Vec<_>>();
        let paths = build_editor_instance_paths_for_indices(store, service, &rows);
        let paths = paths.into_iter();
        paths.map(|(row, path)| ((path.path_segments, path.path_ordinals), row))
    };
    let rows_there = places(&there).collect::<ahash::AHashMap<_, _>>();
    let row_of = (here.instances.iter().enumerate())
        .map(|(row, instance)| (instance.settings_id.as_str(), row))
        .collect::<ahash::AHashMap<_, _>>();
    // The instances of the files at each row of Studio's store.
    let stand = |store: &SettingsBytecode| {
        let mut stand = vec![None; there.instances.len()];
        for (place, row) in places(store) {
            let at = *rows_there.get(&place)?;
            let row = *row_of.get(store.instances[row].settings_id.as_str())?;
            let same_class = here.instances[row].class_name == there.instances[at].class_name;
            stand[at] = same_class.then_some(row);
        }
        stand.into_iter().collect::<Option<Vec<_>>>()
    };
    let (Some(in_place), Some(as_kept)) = (stand(&here), stand(&as_kept(&here, apart))) else {
        return Ok(None);
    };
    let moved = (0..in_place.len()).filter(|at| in_place[*at] != as_kept[*at]);
    let moved = moved.collect::<Vec<_>>();
    let mut rows = moved.iter().map(|at| as_kept[*at]).collect::<Vec<_>>();
    rows.sort_unstable();
    let instances = |store: &[u8], structure: &SettingsBytecode, rows: &[usize]| {
        let mut read = decode_rows_with_structure(store, &structure.instances, rows)?;
        canonicalize_instances(&mut read)?;
        anyhow::Ok(rows.iter().copied().zip(read).collect::<HashMap<_, _>>())
    };
    let (ours, theirs) = (
        instances(files, &here, &rows)?,
        instances(studio, &there, &moved)?,
    );
    let alike = |stand: &[usize]| {
        let same =
            |at: &&usize| instance_values_equal(Some(service), &ours[&stand[**at]], &theirs[*at]);
        moved.iter().filter(same).count()
    };
    let ids = || {
        as_kept
            .iter()
            .map(|row| here.instances[*row].settings_id.clone())
    };
    Ok((alike(&as_kept) >= alike(&in_place)).then(|| ids().collect()))
}

/// `studio` with the ids of the files', once it names its instances as those
/// do, and the script files that this moved (`refer_as_the_files`).
pub(super) fn aligned_as_the_files(
    files: &ProjectSnapshot,
    studio: &mut ProjectSnapshot,
    kept: impl Fn(&Path) -> Option<Vec<String>> + Sync,
    synced: impl Fn(&Path) -> Option<Vec<u8>> + Sync,
    named: (impl Fn(&Path) -> bool + Sync, &HeldNames),
    beside: &StudiosOrder,
) -> Result<(ProjectSnapshot, Vec<PathBuf>)> {
    let aligned = with_the_files_ids(files, studio, (&kept, &synced));
    Ok(
        match refer_as_the_files(files, &aligned, studio, named, beside)? {
            Some(moved) => (with_the_files_ids(files, studio, (kept, synced)), moved),
            None => (aligned, Vec::new()),
        },
    )
}

/// `studio`, a store, in the order of `files` where it has same-named siblings
/// in another.
pub(super) fn named_as(files: &[u8], studio: &[u8]) -> Result<Option<Vec<u8>>> {
    if same_structure_frame(files, studio) {
        return Ok(None);
    }
    let read = |store: &[u8]| SettingsBytecode::held_structure(store);
    let (files, stands) = (read(files)?, read(studio)?);
    let apart = moved_apart(&files, &stands).filter(|(_, apart)| apart.namesakes);
    apart.map(|_| in_order(studio, &files)).transpose()
}

/// Moves each file from its first path to its second, with the folders that
/// these take.
fn move_files(side: &mut ProjectSnapshot, moves: Vec<(PathBuf, PathBuf)>) {
    let entries = &mut side.entries;
    let texts = (moves.iter())
        .map(|(from, _)| entries.remove(from))
        .collect::<Vec<_>>();
    for ((_, to), text) in moves.iter().zip(texts) {
        entries.extend(text.map(|text| (to.clone(), text)));
        for folder in to.ancestors().skip(1) {
            if entries.contains_key(folder) {
                break;
            }
            entries.insert(folder.into(), SnapshotEntry::Directory);
        }
    }
    for (from, _) in &moves {
        for folder in from.ancestors().skip(1) {
            let behind = (Bound::Excluded(folder), Bound::Unbounded);
            let mut behind = entries.range::<Path, _>(behind);
            if behind
                .next()
                .is_some_and(|(path, _)| path.starts_with(folder))
            {
                break;
            }
            entries.remove(folder);
        }
    }
}

/// `studio`, whose references and script files name instances as the `files`
/// do (`refer_as_the_files`), with the stores that it has in another order put
/// in that of the files, and those stores.
pub(super) fn in_order_of_the_files(
    files: &ProjectSnapshot,
    studio: &ProjectSnapshot,
) -> Result<Option<(ProjectSnapshot, HashSet<PathBuf>)>> {
    let stores = stores_in_disorder(files, studio)?;
    if stores.is_empty() {
        return Ok(None);
    }
    let mut ordered = studio.clone();
    for (path, [files, _]) in &stores {
        let Some(SnapshotEntry::File(store)) = ordered.entries.get_mut(path) else {
            continue;
        };
        *store = in_order(store, files)?;
    }
    Ok(Some((ordered, stores.into_keys().collect())))
}

/// `store` with its instances in the order they have in `like`.
fn in_order(store: &[u8], like: &SettingsBytecode) -> Result<Vec<u8>> {
    let structure = SettingsBytecode::held_structure(store)?;
    store_changed(store, &structure, &[], |document| {
        order_reparented_instances_last(document, like);
        Ok(())
    })
}

/// `refer_as_the_files` for what Studio holds after a push of `sent`, which
/// left it in `order`.
pub(super) fn refer_as_sent(
    order: &StudiosOrder,
    sent: &ProjectSnapshot,
    studio: &mut ProjectSnapshot,
) -> Result<()> {
    if order.values().any(|store| store.apart.namesakes) {
        let aligned = with_the_files_ids(sent, studio, (|_| None, |_| None));
        let captured = (|_: &Path| true, &HeldNames::new());
        refer_as_the_files(sent, &aligned, studio, captured, order)?;
    }
    Ok(())
}

fn refer_by(value: &mut Value, places: &Places) {
    for_each_reference_mut(value, &mut |reference| {
        let named = |key: &str| reference.get(key).cloned();
        let place = named("pathSegments").zip(named("pathOrdinals"));
        let place = place.and_then(|(segments, ordinals)| {
            let segments = serde_json::from_value(segments).ok()?;
            (places.0).get(&(segments, serde_json::from_value(ordinals).ok()?))
        });
        if let Some(place) = place {
            reference.insert("pathOrdinals".into(), json!(place));
        }
    });
}

/// Has `changes`, which the files made, name each instance by the place it has
/// in Studio.
pub(super) fn name_in_order(changes: &mut EditorChangeSet, order: &StudiosOrder) {
    if order.is_empty() {
        return;
    }
    let places = order.values().flat_map(|store| store.places.clone());
    let places = Places(places.collect());
    let upserts = (changes.instance_changes.iter_mut())
        .filter(|change| change.mode == "upsertInstances")
        .flat_map(|change| &mut change.instances);
    for row in upserts {
        places.stand(&row.path_segments, &mut row.path_ordinals);
    }
    for change in &mut changes.source_changes {
        places.stand(&change.path_segments, &mut change.path_ordinals);
    }
    for change in &mut changes.geometry_readbacks {
        places.stand(&change.path_segments, &mut change.path_ordinals);
    }
    for change in &mut changes.property_changes {
        places.name(change);
    }
    changes.places = places;
}

/// Puts the instances of each store of `held` in `order`, and answers what
/// `held` had there, which is what the files hold.
pub(super) fn stand_in_order(
    held: &mut ProjectSnapshot,
    order: &StudiosOrder,
) -> Result<BTreeMap<PathBuf, Option<SnapshotEntry>>> {
    let mut files = BTreeMap::new();
    for (path, order) in order {
        let Some(SnapshotEntry::File(store)) = held.entries.get(path) else {
            continue;
        };
        let ordered = in_order(store, &order.store)?;
        let was = (held.entries).insert(path.clone(), SnapshotEntry::File(ordered));
        files.insert(path.clone(), was);
    }
    Ok(files)
}

/// `now`, a store as Studio holds it once it took a change, in the order it
/// has there where that is another: what the change made or moved comes behind
/// its siblings, which stood as in `was`.
pub(super) fn stood_behind([was, now]: [&[u8]; 2]) -> Result<Option<Vec<u8>>> {
    if same_structure_frame(was, now) {
        return Ok(None);
    }
    let read = |store: &[u8]| SettingsBytecode::held_structure(store);
    let (then, stands) = rayon::join(|| read(was), || read(now));
    let (then, stands) = (then?, stands?);
    let order = moved_apart(&stands, &then);
    order.map(|(order, _)| in_order(now, &order)).transpose()
}

/// The siblings of each store of `StudiosOrder` that stand apart. A pull that
/// leaves such a store as it is tells by them which instance of it Studio's
/// references name.
pub(crate) type KeptOrder = BTreeMap<PathBuf, Apart>;

/// How the siblings of the stores that a command changed stand in Studio now.
pub(crate) type NewOrder = Vec<(PathBuf, Option<Apart>)>;

/// The file for it, beside the last sync whose state is at `state`.
fn order_file(state: &Path) -> PathBuf {
    state.with_extension("order.rmp")
}

pub(crate) fn kept_order(state: &Path) -> Result<KeptOrder> {
    let kept = read_file_if_present(&order_file(state))?;
    Ok(kept.map_or_else(Default::default, |kept| {
        rmp_serde::from_slice(&kept).unwrap_or_default()
    }))
}

/// Keeps `order` of the stores that were `compared`.
pub(crate) fn keep_order(
    state: &Path,
    order: &StudiosOrder,
    compared: impl Fn(&Path) -> bool,
) -> Result<()> {
    keep_changed_order(state, |kept| {
        kept.retain(|path, _| !compared(path));
        kept.extend((order.iter()).map(|(path, store)| (path.clone(), store.apart.clone())));
    })
}

/// Keeps `order` of its stores.
pub(super) fn keep_new_order(state: &Path, order: NewOrder) -> Result<()> {
    if order.is_empty() {
        return Ok(());
    }
    keep_changed_order(state, |kept| {
        for (path, apart) in order {
            match apart {
                Some(apart) => drop(kept.insert(path, apart)),
                None => drop(kept.remove(&path)),
            }
        }
    })
}

/// How the siblings of the store at `path`, kept beside the last sync at
/// `state`, stand in Studio once it took what made `now` of `was`.
pub(super) fn new_order(
    (state, path): (&Path, &Path),
    [was, now]: [&SettingsBytecode; 2],
) -> Result<Option<Apart>> {
    let kept = kept_order(state)?;
    let stood = kept.get(path).map(|apart| as_kept(was, apart));
    let apart = moved_apart(now, stood.as_ref().unwrap_or(was));
    Ok(apart.map(|(_, apart)| apart))
}

fn keep_changed_order(state: &Path, change: impl FnOnce(&mut KeptOrder)) -> Result<()> {
    let before = kept_order(state)?;
    let mut kept = before.clone();
    change(&mut kept);
    if kept == before {
        return Ok(());
    }
    if kept.is_empty() {
        return Ok(fs::remove_file(order_file(state))?);
    }
    atomic_write_file(&order_file(state), &rmp_serde::to_vec(&kept)?)
}

/// The places Studio's instances have in the stores of the project at `root`
/// that are in another `order` there and not `pulled`.
pub(crate) fn places_in_files(
    root: &Path,
    order: &KeptOrder,
    pulled: impl Fn(&Path) -> bool,
) -> Result<Places> {
    let order = still_in_order(root, order, |path| !pulled(path), |_| Ok(None))?;
    let places = order.into_values().flat_map(|store| store.places);
    Ok(Places(places.map(told_by_studio).collect()))
}

/// `name_in_order` for `changes` of the project at `root` that were not
/// compared with Studio, by the last sync at `state` and the order kept beside
/// it. What the push makes, all but the `edited` instances, comes behind its
/// siblings there.
pub(crate) fn name_in_kept_order(
    changes: &mut EditorChangeSet,
    root: &Path,
    state: &Path,
    edited: &[crate::editor::types::EditedValues],
) -> Result<()> {
    let edited = crate::editor::types::EditedValues::names_by_id(edited);
    let is_new = |row: &crate::editor::types::EditorInstanceDescriptor| {
        !row.anchor_only && row.ambiguous_siblings && !edited.contains_key(row.settings_id.as_str())
    };
    let mut kept = kept_order(state)?;
    let mut held = BTreeMap::new();
    let mut synced = None;
    for change in &mut changes.instance_changes {
        let rows = &change.instances;
        if change.mode != "upsertInstances"
            || !rows.iter().any(is_new)
            || !(rows.iter()).any(|row| row.anchor_only && row.ambiguous_siblings)
        {
            continue;
        }
        let synced = synced.get_or_insert_with(|| last_synced_files(state));
        let Some((path, store)) =
            (synced.as_ref()).and_then(|files| files.store_of(&change.service))
        else {
            continue;
        };
        let store = SettingsBytecode::decode_structure(&store)?;
        // The rows go in several requests, and only the first of them knows
        // which instances there are others'.
        if change.instances.len() > crate::studio::native::editor::INSTANCE_BATCH_SIZE {
            let known = (store.instances.iter())
                .map(|row| row.settings_id.as_str())
                .collect::<ahash::AHashSet<_>>();
            for row in &mut change.instances {
                row.recreate |= is_new(row) && !known.contains(row.settings_id.as_str());
            }
        }
        kept.entry(path.clone()).or_default();
        held.insert(path, store);
    }
    let order = still_in_order(root, &kept, |_| true, |path| Ok(held.remove(path)))?;
    name_in_order(changes, &order);
    Ok(())
}

/// Has the targets a chunk is `given`, named as in the files of the last sync,
/// name each instance by its place in Studio.
pub(crate) fn place_targets(given: &mut Value, synced: &SyncedFiles) -> Result<()> {
    let mut kept = kept_order(&synced.path)?;
    kept.retain(|_, apart| apart.namesakes);
    if kept.is_empty() {
        return Ok(());
    }
    let mut asked = BTreeMap::<String, ahash::AHashSet<String>>::new();
    each_target(given, &mut |names, _, id| {
        if let Some(service) = names[0].as_str() {
            let ids = asked.entry(service.to_owned()).or_default();
            ids.insert(id.to_owned());
        }
    });
    let mut places = ahash::AHashMap::new();
    for (service, ids) in asked {
        let Some((path, store)) = synced.store_of(&service) else {
            continue;
        };
        let Some(apart) = kept.get(&path) else {
            continue;
        };
        let studio = as_kept(&SettingsBytecode::decode_structure(&store)?, apart);
        let rows = (studio.instances.iter().enumerate())
            .filter(|(_, row)| ids.contains(&row.settings_id))
            .map(|(row, _)| row)
            .collect::<Vec<_>>();
        for (row, path) in build_editor_instance_paths_for_indices(&studio, &service, &rows) {
            let id = studio.instances[row].settings_id.clone();
            let place = (json!(path.path_segments), json!(path.path_ordinals));
            places.insert((service.clone(), id), place);
        }
    }
    each_target(given, &mut |names, ordinals, id| {
        let service = names[0].as_str().unwrap_or_default();
        if let Some((segments, there)) = places.get(&(service.to_owned(), id.to_owned()))
            && segments == names
        {
            ordinals.clone_from(there);
        }
    });
    Ok(())
}

/// The targets in `given` that `given_target` made of stored instances: their
/// names, ordinals and ids.
fn each_target(given: &mut Value, see: &mut impl FnMut(&Value, &mut Value, &str)) {
    match given.as_array_mut().map(Vec::as_mut_slice) {
        Some([names, ordinals, Value::String(id)]) if names.is_array() && ordinals.is_array() => {
            see(names, ordinals, id);
        }
        Some(rows) => rows.iter_mut().for_each(|row| each_target(row, see)),
        None => {}
    }
}

/// The `wanted` stores of the project at `root` as Studio has them in `order`.
/// It holds what is `held` of a store, or else what the files have.
fn still_in_order(
    root: &Path,
    order: &KeptOrder,
    wanted: impl Fn(&Path) -> bool,
    mut held: impl FnMut(&Path) -> Result<Option<SettingsBytecode>>,
) -> Result<StudiosOrder> {
    let mut stores = StudiosOrder::new();
    for (path, apart) in order.iter().filter(|(path, _)| wanted(path)) {
        let store = root.join(path);
        if !store.is_file() {
            continue;
        }
        let files = SettingsBytecode::read_structure_file(&store)?;
        let studio = as_kept(held(path)?.as_ref().unwrap_or(&files), apart);
        stores.extend(in_studios_order(&files, &studio).map(|studio| (path.clone(), studio)));
    }
    Ok(stores)
}

/// The instances of `files` as Studio has them, with the siblings that stand
/// `apart` in their order.
fn as_kept(files: &SettingsBytecode, apart: &Apart) -> SettingsBytecode {
    let at = (apart.ids.iter().enumerate())
        .map(|(at, id)| (id.as_str(), at))
        .collect::<ahash::AHashMap<_, _>>();
    let known = (0..files.instances.len())
        .filter(|row| at.contains_key(files.instances[*row].settings_id.as_str()))
        .collect::<Vec<_>>();
    let mut in_order = known.clone();
    in_order.sort_by_key(|row| at[files.instances[*row].settings_id.as_str()]);
    let mut stands = (0..files.instances.len()).collect::<Vec<_>>();
    for (row, stood) in known.into_iter().zip(in_order) {
        stands[stood] = row;
    }
    let mut studio = files.bare();
    for (row, instance) in files.instances.iter().enumerate() {
        let parent_index = instance.parent_index.map(|parent| stands[parent]);
        studio.instances[stands[row]] = SettingsBytecodeInstance {
            parent_index,
            ..instance.bare()
        };
    }
    studio
}

#[test]
fn a_change_names_an_instance_by_its_place_in_studio() {
    let row = |id: &str, class: &str, parent| {
        SettingsBytecodeInstance::new(id.into(), "Same".into(), class.into(), parent)
    };
    let mut root = row("root", "ServerStorage", None);
    root.name = "ServerStorage".into();
    let store = |twins: &[&str]| {
        let twins = twins.iter().map(|id| row(id, "ModuleScript", Some(0)));
        let version = SETTINGS_BINARY_VERSION;
        let instances = std::iter::once(root.clone()).chain(twins).collect();
        SettingsBytecode { version, instances }
    };
    let files = store(&["first", "second", "third"]);
    let studio = in_studios_order(&files, &store(&["first", "third", "second"]));
    let order = BTreeMap::from([("instances/ServerStorage.renium".into(), studio.unwrap())]);
    let mut changes = EditorChangeSet::default();
    let segments = vec!["ServerStorage".to_string(), "Same".to_string()];
    changes
        .source_changes
        .push(crate::editor::types::EditorSourceChange {
            service: "ServerStorage".into(),
            settings_id: None,
            path_segments: segments.clone(),
            path_ordinals: vec![1, 2],
            class_name: "ModuleScript".into(),
            source: Some("return 2".into()),
            deleted: false,
        });
    let link = json!({ "_type": "Ref", "pathSegments": segments, "pathOrdinals": [1, 3] });
    changes.property_changes.push(EditorPropertyChange {
        service: "Workspace".into(),
        settings_id: Some("link".into()),
        path_ordinals: vec![1, 1],
        properties: Map::from_iter([("Value".into(), link)]),
        ..EditorPropertyChange::default()
    });
    let folder = crate::tests::support::temp_dir("kept-order");
    let state = pull_state_path(&folder, "pair");
    let mut targeted = EditorChangeSet {
        source_changes: changes.source_changes.clone(),
        ..EditorChangeSet::default()
    };
    fs::create_dir_all(state.parent().unwrap()).unwrap();
    keep_order(&state, &order, |_| true).unwrap();
    let path = PathBuf::from("instances/ServerStorage.renium");
    let written = folder.join(&path);
    fs::create_dir_all(written.parent().unwrap()).unwrap();
    files.write_file(&written).unwrap();
    name_in_order(&mut changes, &order);
    name_in_kept_order(&mut targeted, &folder, &state, &[]).unwrap();
    assert_eq!(targeted.source_changes[0].path_ordinals, [1, 3]);
    assert_eq!(changes.source_changes[0].path_ordinals, [1, 3]);
    let link = &changes.property_changes[0];
    assert_eq!(link.path_ordinals, [1, 1]);
    assert_eq!(link.properties["Value"]["pathOrdinals"], json!([1, 2]));

    // One that the files put before its siblings comes behind them in Studio.
    let sent = std::slice::from_ref(&path);
    let hashes = crate::snapshot::export::collect_publish_hashes(&folder, sent).unwrap();
    let synced = SyncedFiles {
        path: state.clone(),
        ..Default::default()
    };
    let synced = synced
        .remember(sent, &[], &hashes, BTreeMap::new())
        .unwrap();
    let now = ["new", "first", "second", "third"];
    store(&now).write_file(&written).unwrap();
    let rows = (now.iter().enumerate()).map(|(at, id)| {
        let mut row = crate::editor::types::EditorInstanceDescriptor {
            settings_id: (*id).into(),
            path_segments: segments.clone(),
            path_ordinals: vec![1, at + 1],
            ambiguous_siblings: true,
            ..Default::default()
        };
        row.anchor_only = *id != "new";
        row
    });
    let mut made = EditorChangeSet::default();
    made.instance_changes.push(EditorInstanceChange {
        mode: "upsertInstances".into(),
        service: "ServerStorage".into(),
        allow_deletes: false,
        instances: rows.collect(),
        preserve_instances: Vec::new(),
    });
    name_in_kept_order(&mut made, &folder, &state, &[]).unwrap();
    let rows = made.instance_changes[0].instances.iter();
    let places = rows.map(|row| row.path_ordinals[1]).collect::<Vec<_>>();
    assert_eq!(places, [4, 1, 3, 2]);

    let mut import = crate::editor::sync::sync_tests::replacement_fixture();
    import.groups[0].additive = true;
    let root = crate::editor::types::EditorBinaryRootPath {
        path_segments: segments.clone(),
        path_ordinals: vec![1, 1],
    };
    import.groups[0].root_paths.push(root);
    let key =
        |ordinals: &[usize]| crate::bytecode::edit::instance_path_parts_key(&segments, ordinals);
    let names = std::collections::HashSet::from(["Source".to_owned()]);
    import.post_apply_properties_by_path = HashMap::from([(key(&[1, 1]), names)]);
    assert!(import.imports_path("ServerStorage", &segments, &[1, 1]));
    made.places.name_import(&mut import);
    assert!(import.imports_path("ServerStorage", &segments, &[1, 4]));
    assert!(!import.imports_path("ServerStorage", &segments, &[1, 1]));
    assert!(
        import
            .post_apply_properties_by_path
            .contains_key(&key(&[1, 4]))
    );

    // A chunk is given the places of the files, and the ids beside them.
    let target = |ordinal: usize, id: &str| json!([segments, [1, ordinal], id]);
    let mut given = json!([
        [target(2, "second"), target(3, "third")],
        [[target(1, "new"), 7]]
    ]);
    place_targets(&mut given, &synced).unwrap();
    let expected = json!([
        [target(3, "second"), target(2, "third")],
        [[target(1, "new"), 7]]
    ]);
    assert_eq!(given, expected);
}

/// Studio has what comes back behind its siblings, also behind one that gets
/// the same name later.
#[test]
fn what_a_push_brings_back_stands_last_in_studio() {
    let path = PathBuf::from("instances/Workspace.renium");
    let store = |rows: &[(&str, &str)]| {
        let mut root = SettingsBytecodeInstance::new(
            "root".into(),
            "Workspace".into(),
            "Workspace".into(),
            None,
        );
        root.properties.insert("Gravity".into(), json!(1.0));
        let rows = rows.iter().map(|(id, name)| {
            SettingsBytecodeInstance::new((*id).into(), (*name).into(), "Folder".into(), Some(0))
        });
        let instances = std::iter::once(root).chain(rows).collect();
        let version = SETTINGS_BINARY_VERSION;
        encode_settings_bytecode(&SettingsBytecode { version, instances }).unwrap()
    };
    let side = |store: &[u8]| ProjectSnapshot {
        entries: [(path.clone(), SnapshotEntry::File(store.to_vec()))].into(),
    };
    let ids = |side: &ProjectSnapshot| match &side.entries[&path] {
        SnapshotEntry::File(store) => (SettingsBytecode::decode_structure(store).unwrap())
            .instances
            .into_iter()
            .skip(1)
            .map(|row| row.settings_id)
            .collect::<Vec<_>>(),
        _ => unreachable!(),
    };
    let state = crate::tests::support::temp_dir("new-order").join("pair.pull.rmp");
    let mut was = store(&[("1", "Same"), ("2", "Same"), ("3", "Other")]);
    let (mut studio, mut left) = (side(&was), LeftAlone::default());
    for (rows, stands, namesakes) in [
        (vec![("2", "Same"), ("3", "Other")], vec!["2", "3"], false),
        (
            vec![("1", "Same"), ("2", "Same"), ("3", "Other")],
            vec!["2", "3", "1"],
            true,
        ),
        (
            vec![("1", "Same"), ("2", "Two"), ("3", "Other")],
            vec!["2", "3", "1"],
            false,
        ),
        (
            vec![("1", "Same"), ("2", "Two"), ("3", "Same")],
            vec!["2", "3", "1"],
            true,
        ),
        (vec![("2", "Two"), ("3", "Same")], vec!["2", "3"], false),
    ] {
        let now = store(&rows);
        let sides = store_sides([&was, &now]);
        let read = |store: &[u8]| SettingsBytecode::decode_structure(store).unwrap();
        let apart = new_order((&state, &path), [&read(&was), &read(&now)]).unwrap();
        keep_new_order(&state, vec![(path.clone(), apart)]).unwrap();
        let files = (side(&now), StoreSides::from([(path.clone(), sides)]));
        studio = left.follow(&studio, files).unwrap();
        let (mut settled, mut held) = (left.clone(), studio.clone());
        settled.settle(&mut held).unwrap();
        assert_eq!(ids(&held), stands);
        let in_order = rows.iter().map(|(id, _)| *id).eq(stands.iter().copied());
        assert_eq!(settled.files.contains_key(&path), !in_order);
        let kept = kept_order(&state).unwrap().remove(&path);
        let expected = (!in_order).then(|| Apart {
            ids: stands.iter().map(|id| (*id).to_string()).collect(),
            namesakes,
        });
        assert_eq!(kept, expected);
        was = now;
    }
}
