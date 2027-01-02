//! Stores the last sync knew and the files lost: deleted, or taken away by
//! Git for the moment. Such a store says nothing of its service, and neither
//! does what is gone with it. The scripts whose files are there still go to
//! Studio, and no push writes the store for them: it would hold them alone.
//! A merge reads what is gone as the last sync left it (`with_lost_stores`).

use super::merge::source_paths_by_settings_index;
use super::moved_files::left_by_a_move;
use super::*;
use crate::bytecode::references::set_reference_target;
use crate::bytecode::store_index::StoreIndex;
use crate::project::storage::store_target;
use crate::settings::bytecode::{settings_reference_index, visit_reference_objects_mut};
use crate::settings::instance::remove_instances_at_indices;
use crate::snapshot::export::{SettledFiles, is_store_path};
use crate::system::files::sha256_hex;

/// The stores of `services`, there or not.
fn stores_of(root: &Path, source: &Path, services: &[String]) -> impl Iterator<Item = PathBuf> {
    let own = (services.iter()).map(|service| service_settings_path(&source.join(service)));
    let mapped = (crate::project::storage::mapped_stores(root).into_iter())
        .filter(|(target, _)| services.contains(&target[0]))
        .map(|(_, store)| store);
    own.chain(mapped)
}

/// The stores of `services` that are not there, from the project's root.
pub(super) fn stores_not_there(root: &Path, source: &Path, services: &[String]) -> Vec<PathBuf> {
    stores_of(root, source, services)
        .filter(|store| !store.exists())
        .filter_map(|store| Some(store.strip_prefix(root).ok()?.to_path_buf()))
        .collect()
}

/// The `services` a pull is for. Where the files lost a store of one, also
/// those with an edited store: only these tell what moved from or to it.
pub(crate) fn with_edited_beside_lost(
    context: &BoundContext,
    synced: &SyncedFiles,
    mut services: Vec<String>,
) -> Vec<String> {
    let (root, source) = (Path::new(&context.root), Path::new(&context.source));
    let had = |store: &Path| synced.hashes.contains_key(store);
    if stores_lost([root, source], &services, had).is_empty() {
        return services;
    }
    let edited = |store: PathBuf| {
        let last = (store.strip_prefix(root).ok()).and_then(|store| synced.hashes.get(store));
        fs::read(&store).is_ok_and(|bytes| Some(&sha256_hex(&bytes)) != last)
    };
    for service in sync_services() {
        if !services.contains(&service)
            && stores_of(root, source, std::slice::from_ref(&service)).any(edited)
        {
            services.push(service);
        }
    }
    services
}

/// Whether the store at `path` is that of a project in a folder which the `files` lost
/// since the last sync as a whole: then it is deleted and not lost.
pub(super) fn went_with_its_library(
    path: &Path,
    [last, files]: [&PathMap<SnapshotEntry>; 2],
) -> bool {
    let folders = path.ancestors().skip(1);
    let mut folders = folders.filter(|folder| !folder.as_os_str().is_empty());
    folders.any(|folder| {
        let gone = |project: PathBuf| last.contains_key(&project) && !files.contains_key(&project);
        config::default_projects_of(folder).any(gone)
    })
}

/// Takes the stores that went with their libraries out of `merged` where nothing of
/// Studio's own stays in them.
pub(super) fn drop_stores_of_libraries(
    sides: &SnapshotSides<'_>,
    merged: &mut ProjectSnapshot,
    changes: &mut MergeChanges,
) -> Result<()> {
    let Some(baseline) = sides.baseline else {
        return Ok(());
    };
    let files = &sides.editor.entries;
    let gone = baseline.entries.keys().filter(|path| {
        is_store_path(path)
            && !files.contains_key(*path)
            && merged.entries.contains_key(*path)
            && went_with_its_library(path, [&baseline.entries, files])
    });
    for path in gone.cloned().collect::<Vec<_>>() {
        let left = settings_document(merged.entries.get(&path))?;
        if left.instances.len() > 1 {
            continue;
        }
        merged.entries.remove(&path);
        changes.aligned_studio.remove(&path);
        if sides.studio.entries.contains_key(&path) {
            changes.studio.insert(path);
        }
    }
    Ok(())
}

/// Whether `path`, which is gone from the project at `root`, says nothing of
/// Studio: it is a store, or a store its service `had` is gone too, and it is
/// no script whose file has its other form now.
pub(crate) fn lost_with_a_store(
    [root, source]: [&Path; 2],
    path: &Path,
    had: impl Fn(&Path) -> bool,
) -> bool {
    if is_store_path(path) {
        return true;
    }
    let path = root.join(path);
    !other_file_form(&path).is_some_and(|other| other.exists())
        && crate::editor::paths::service_from_changed_path(source, &path).is_some_and(|service| {
            let gone = stores_not_there(root, source, &[service]);
            gone.iter().any(|store| had(store))
        })
}

/// The stores of `services` that the last sync `had` and the files lost, from
/// the project's root.
pub(super) fn stores_lost(
    [root, source]: [&Path; 2],
    services: &[String],
    had: impl Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let mut lost = stores_not_there(root, source, services);
    lost.retain(|store| had(store));
    still_gone(root, lost)
}

/// `stores_lost` since the last sync with Studio.
pub(super) fn lost_stores(
    context: &BoundContext,
    bridge: &BridgeServer,
    services: &[String],
) -> Result<Vec<PathBuf>> {
    let folders = [Path::new(&context.root), Path::new(&context.source)];
    if stores_not_there(folders[0], folders[1], services).is_empty() {
        return Ok(Vec::new());
    }
    let synced = synced_files(context, bridge)?;
    let had = |store: &Path| synced.hashes.contains_key(store);
    Ok(stores_lost(folders, services, had))
}

/// `stores_lost` since the last sync, `synced`, of the services that `paths`
/// are in. Which these are can take a listing of all that the project maps,
/// so that is looked up only where some service lost a store.
pub(super) fn lost_beside(
    context: &BoundContext,
    synced: &SyncedFiles,
    paths: &[PathBuf],
) -> Vec<PathBuf> {
    let folders = [Path::new(&context.root), Path::new(&context.source)];
    let had = |store: &Path| synced.hashes.contains_key(store);
    let lost = stores_lost(folders, &sync_services(), had);
    if lost.is_empty() {
        return lost;
    }
    let paths = paths.iter().cloned().collect();
    stores_lost(folders, &services_for_snapshot_paths(context, &paths), had)
}

/// The files with a store for each of the `differences` where no sync had
/// one: what `studio` holds, without the scripts that a sync `had` and the
/// empty `folders` that the files lost, as far as the push `names` them.
pub(super) fn with_stores_never_had(
    source: &Path,
    had: &dyn Fn(&Path) -> bool,
    (project, studio): (&ProjectSnapshot, &ProjectSnapshot),
    (differences, folders): (&HashSet<PathBuf>, &[PathBuf]),
    names: &dyn Fn(&Path) -> bool,
) -> Result<Option<(ProjectSnapshot, Vec<PathBuf>)>> {
    let mut given = None;
    let has_file = |file: &Path| project.entries.contains_key(file);
    let gone = |file: &PathBuf| {
        had(file)
            && !has_file(file)
            && !other_file_form(file).is_some_and(|other| has_file(&other))
            && names(file)
    };
    let folders = (folders.iter()).filter(|folder| !has_file(folder) && names(folder));
    let folders = folders.collect::<Vec<_>>();
    if folders.is_empty() && !(differences.iter()).any(|file| is_source_path(file) && gone(file)) {
        return Ok(None);
    }
    let never_had = |path: &&PathBuf| is_store_path(path) && !has_file(path) && !had(path);
    for path in differences.iter().filter(never_had) {
        let Some(service) = service_of(path) else {
            continue;
        };
        let mut store = settings_document(studio.entries.get(path))?;
        let emptied = empty_folders_at(&store, path, &folders)?;
        if !emptied.is_empty() {
            crate::settings::instance::remove_instances_at_indices(&mut store, &emptied, true)?;
        }
        let files = source_paths_by_settings_index(&store, path)?;
        let scripts = (files.iter().enumerate())
            .filter(|(_, file)| file.as_ref().is_some_and(gone))
            .map(|(row, _)| row)
            .collect::<Vec<_>>();
        if scripts.is_empty() && emptied.is_empty() {
            continue;
        }
        let folder = source.join(&service);
        crate::editor::paths::remove_scripts_without_files(&mut store, &service, &folder, scripts)?;
        let (files, stores) = given.get_or_insert_with(|| (project.clone(), Vec::new()));
        let store = SnapshotEntry::file(encode_settings_bytecode(&store)?);
        files.entries.insert(path.clone(), store);
        stores.push(path.clone());
    }
    Ok(given)
}

/// The Folders of the `store` at `path` that stand for these `folders` and hold
/// nothing else.
fn empty_folders_at(
    store: &SettingsBytecode,
    path: &Path,
    folders: &[&PathBuf],
) -> Result<Vec<usize>> {
    let source = super::merge::script_folder_in_project(path)?;
    let rows = &store.instances;
    let mut found = Vec::new();
    for folder in folders {
        let Ok(below) = folder.strip_prefix(&source) else {
            continue;
        };
        let root = rows.iter().position(|row| row.parent_index.is_none());
        let row = below.iter().try_fold(root, |above, part| {
            let is_it = |row: &SettingsBytecodeInstance| {
                row.parent_index == above
                    && row.class_name == "Folder"
                    && part == &*crate::system::files::sanitized_name(&row.name)
            };
            rows.iter().position(is_it).map(Some)
        });
        found.extend(row.flatten().filter(|row| Some(*row) != root));
    }
    loop {
        let stays = |row: &usize| {
            let holds = |(at, below): (usize, &SettingsBytecodeInstance)| {
                below.parent_index == Some(*row) && !found.contains(&at)
            };
            rows.iter().enumerate().any(holds)
        };
        let Some(at) = found.iter().position(stays) else {
            return Ok(found);
        };
        found.remove(at);
    }
}

/// The files a pull of `services` writes again with the stores the files lost
/// since `synced`: those that are gone too and did not move, as `followed` has
/// it.
pub(crate) fn gone_with_their_stores(
    context: &BoundContext,
    synced: &SyncedFiles,
    services: &[String],
    followed: &[Followed],
) -> HashSet<PathBuf> {
    let (root, source) = (Path::new(&context.root), Path::new(&context.source));
    let had = |store: &Path| synced.hashes.contains_key(store);
    let lost = stores_lost([root, source], services, had);
    if lost.is_empty() {
        return HashSet::new();
    }
    let has_file = |path: &Path| root.join(path).exists();
    let followed = followed.iter();
    let followed = followed.filter(|moved| !moved.stood_there(root, synced));
    let followed = followed.collect::<Vec<_>>();
    gone_with_stores(&lost, synced.hashes.keys(), &has_file)
        .filter(|path| !left_by_a_move(root, path, &followed))
        .cloned()
        .collect()
}

/// Whether `files` are those of a project shared with Rojo at a commit from
/// before Renium: no store is left at all. Its folders still say which scripts
/// there are, and Studio alone what no file holds, so nothing is to be asked.
pub(super) fn is_from_before_renium(files: &PathMap<SnapshotEntry>) -> bool {
    !files.keys().any(|path| is_store_path(path))
        && crate::app::context::project_override()
            .and_then(|project| crate::project::config::load_project(Some(&project), None).ok())
            .is_some_and(|project| project.shares_with_rojo())
}

/// The folders of the scripts of the `lost` stores.
pub(super) fn folders_of(lost: &[PathBuf]) -> ScopeSet {
    let project = crate::app::context::project_override().unwrap_or_default();
    let root = project.parent().unwrap_or(&project);
    let folders = script_folders(root, lost).into_iter();
    ScopeSet::new(&folders.map(|(_, folder)| folder).collect::<Vec<_>>())
}

/// Which of the `scripts` of the `lost` stores go by the other form of their
/// file, from where to where: Git takes a store away together with what is
/// below a script, so its file changes its form where its instance does not.
/// The first of `sides` that has the script says which it is, and of a `new`
/// one what stands below it.
pub(super) fn scripts_in_other_form(
    scripts: &ProjectSnapshot,
    lost: &[PathBuf],
    sides: &[&ProjectSnapshot],
    new: bool,
) -> Vec<[PathBuf; 2]> {
    let folders = folders_of(lost);
    let holds_scripts = |path: &Path| {
        let init = script_file_form(path, true);
        let folder = init.as_deref().unwrap_or(path).parent().unwrap_or(path);
        (scripts.entries.at_and_below(folder))
            .any(|(other, _)| other != path && is_source_path(other))
    };
    let goes = |path: &PathBuf| {
        let other = other_file_form(path).filter(|other| !scripts.entries.contains_key(other))?;
        let forms =
            |side: &&ProjectSnapshot| [path, &other].map(|form| side.entries.contains_key(form));
        let goes = match sides.iter().map(forms).find(|forms| forms.contains(&true)) {
            Some([stays, _]) => !stays,
            None => new && script_file_form(path, holds_scripts(path)).is_some(),
        };
        goes.then(|| [path.clone(), other])
    };
    (scripts.entries.keys())
        .filter(|path| is_source_path(path) && folders.contains(path))
        .filter_map(goes)
        .collect()
}

/// Whether `now` is the folder that a store has in the place of the script
/// `was`: that holds instances and its file is gone.
pub(super) fn stands_for_script(
    now: &SettingsBytecodeInstance,
    was: &SettingsBytecodeInstance,
) -> bool {
    now.class_name == "Folder" && is_lua_source_class(&was.class_name)
}

/// Whether one of the two is the folder that stands for the script the other
/// is.
pub(super) fn are_script_and_folder(
    one: &SettingsBytecodeInstance,
    other: &SettingsBytecodeInstance,
) -> bool {
    stands_for_script(one, other) || stands_for_script(other, one)
}

/// Takes out of the `lost` stores, which `files` hold as the `last` sync left
/// them, what another store of the files took since: the files say that it is
/// there now. The script files it had go with it where they are `given` back
/// like the stores. Answers the files of the scripts that went, in both forms.
pub(super) fn leave_what_moved(
    files: &mut ProjectSnapshot,
    last: &ProjectSnapshot,
    lost: &[PathBuf],
    given: &dyn Fn(&Path) -> bool,
) -> Result<Vec<PathBuf>> {
    let structure = |entry: Option<&SnapshotEntry>| match entry {
        Some(SnapshotEntry::File(bytes)) => SettingsBytecode::decode_structure(bytes).map(Some),
        _ => Ok(None),
    };
    let mut stood = HashMap::new();
    for store in lost {
        for row in structure(files.entries.get(store))?.map_or_else(Vec::new, |held| held.instances)
        {
            if row.parent_index.is_some() {
                stood.insert(row.settings_id.clone(), row);
            }
        }
    }
    if stood.is_empty() {
        return Ok(Vec::new());
    }
    let mut stand = HashMap::new();
    for (path, now) in &files.entries {
        let was = last.entries.get(path);
        if !is_store_path(path) || lost.contains(path) || was == Some(now) {
            continue;
        }
        let Some(now) = structure(Some(now))? else {
            continue;
        };
        let was = structure(was)?;
        let was = was.iter().flat_map(|was| &was.instances);
        let was = was.map(|row| &row.settings_id).collect::<HashSet<_>>();
        let mut above = store_target(path).unwrap_or_default();
        above.pop();
        let mut index = StoreIndex::new(&now);
        for (row, instance) in now.instances.iter().enumerate() {
            let id = &instance.settings_id;
            let is_same = |stood: &SettingsBytecodeInstance| {
                stood.class_name == instance.class_name || stands_for_script(instance, stood)
            };
            if stood.get(id).is_some_and(is_same) && !was.contains(id) {
                let mut place = index.path(&now, row);
                place.put_below(&above);
                stand.insert(id.clone(), place);
            }
        }
    }
    let mut went = Vec::new();
    for store in lost.iter().filter(|_| !stand.is_empty()) {
        let mut document = settings_document(files.entries.get(store))?;
        let took = (document.instances.iter().enumerate())
            .filter(|(_, instance)| instance.parent_index.is_some())
            .filter_map(|(row, instance)| Some((row, stand.get_key_value(&instance.settings_id)?)))
            .collect::<HashMap<_, _>>();
        if took.is_empty() {
            continue;
        }
        for instance in &mut document.instances {
            for record in [&mut instance.properties, &mut instance.attributes] {
                visit_reference_objects_mut(record, |reference| {
                    let named = reference.get("instanceIndex");
                    let named = named.and_then(settings_reference_index);
                    if let Some((id, place)) = named.and_then(|row| took.get(&row)) {
                        set_reference_target(reference, id, place);
                    }
                });
            }
        }
        let scripts = source_paths_by_settings_index(&document, store)?;
        let rows = took.into_keys().collect::<Vec<_>>();
        for row in remove_instances_at_indices(&mut document, &rows, true)? {
            for script in scripts[row].iter() {
                let forms = [Some(script.clone()), other_file_form(script)];
                for form in forms.into_iter().flatten() {
                    if given(&form) {
                        files.entries.remove(&form);
                    }
                    went.push(form);
                }
            }
        }
        let held = SnapshotEntry::file(encode_settings_bytecode(&document)?);
        files.entries.insert(store.clone(), held);
    }
    Ok(went)
}

/// Has the last sync, which `files` keeps, hold what a push of the `project`
/// moved out of the `lost` stores at its new place alone.
pub(super) fn remember_what_moved(
    files: &SyncedFiles,
    project: &ProjectSnapshot,
    lost: &[PathBuf],
    settled: &mut SettledFiles,
) -> Result<()> {
    let (mut last, mut now) = (ProjectSnapshot::default(), ProjectSnapshot::default());
    for store in lost {
        let held = match settled.get(store) {
            Some(Some(digest)) => files.kept_as(store, digest),
            _ => files.kept(store),
        };
        let held = held.map(SnapshotEntry::file);
        for side in [&mut last, &mut now] {
            (side.entries).extend(held.clone().map(|held| (store.clone(), held)));
        }
    }
    for (path, entry) in project
        .entries
        .iter()
        .filter(|(path, _)| is_store_path(path))
    {
        let was = files.kept(path).map(SnapshotEntry::file);
        if was.as_ref() != Some(entry) {
            now.entries.insert(path.clone(), entry.clone());
            last.entries.extend(was.map(|was| (path.clone(), was)));
        }
    }
    let went = leave_what_moved(&mut now, &last, lost, &|_| true)?;
    for store in lost {
        if let Some(SnapshotEntry::File(held)) = now.entries.get(store)
            && last.entries.get(store) != now.entries.get(store)
        {
            settled.insert(store.clone(), Some(files.keep(store, held)?));
        }
    }
    let went = went
        .into_iter()
        .filter(|script| files.hashes.contains_key(script));
    settled.extend(went.map(|script| (script, None)));
    Ok(())
}

/// Takes the instances that `goes` names by their ids out of a store of `side`.
fn take_out(side: &mut ProjectSnapshot, store: &Path, goes: impl Fn(&str) -> bool) -> Result<()> {
    let mut document = settings_document(side.entries.get(store))?;
    let rows = (document.instances.iter().enumerate())
        .filter(|(_, row)| goes(&row.settings_id))
        .map(|(row, _)| row)
        .collect::<Vec<_>>();
    if !rows.is_empty() {
        remove_instances_at_indices(&mut document, &rows, true)?;
        let held = SnapshotEntry::file(encode_settings_bytecode(&document)?);
        side.entries.insert(store.to_path_buf(), held);
    }
    Ok(())
}

/// Takes the scripts whose files are gone since the `last` sync out of the
/// `lost` stores, which `files` hold as that sync left them: before Renium,
/// the files alone say which scripts there are.
pub(super) fn leave_scripts_without_a_file(
    files: &mut ProjectSnapshot,
    last: &ProjectSnapshot,
    lost: &[PathBuf],
) -> Result<()> {
    for store in lost {
        let mut gone = script_paths_by_settings_id(&last.entries, store)?;
        let has_file = |path: &Path| files.entries.contains_key(path);
        gone.retain(|_, path| {
            last.entries.contains_key(&*path)
                && !has_file(path)
                && !other_file_form(path).is_some_and(|other| has_file(&other))
        });
        if !gone.is_empty() {
            take_out(files, store, |id| gone.contains_key(id))?;
        }
    }
    Ok(())
}

/// The stores of the `last` sync where `files` from before Renium get none,
/// without the scripts whose files are gone: one that a start writes there
/// stands in the way of Git's next switch. `None` where the files get stores.
pub(super) fn stores_left_out(
    files: &ProjectSnapshot,
    last: Option<&StoredSnapshot>,
    (root, key): (&Path, &str),
) -> Result<Option<ProjectSnapshot>> {
    let had = |last: &&StoredSnapshot| last.file_digests(is_store_path).next().is_some();
    let Some(last) = last.filter(had) else {
        return Ok(None);
    };
    if !is_from_before_renium(&files.entries) {
        return Ok(None);
    }
    let last = last.load(root, key)?;
    let stores = (last.entries.iter()).filter(|(path, _)| is_store_path(path));
    let stores = stores.map(|(path, store)| (path.clone(), store.clone()));
    let mut left_out = files.clone();
    left_out.entries.extend(stores);
    let held = left_out.entries.keys().filter(|path| is_store_path(path));
    let held = held.cloned().collect::<Vec<_>>();
    leave_scripts_without_a_file(&mut left_out, &last, &held)?;
    left_out.entries.retain(|path, _| is_store_path(path));
    Ok(Some(left_out))
}

/// Takes the scripts that a push moved out of the `lost` stores off both the
/// files' copy of these and the `last` sync's, which still has them as they
/// were: their files are gone and not `given` back, and `studio` has none there.
pub(super) fn leave_what_a_push_moved(
    [files, last]: [&mut ProjectSnapshot; 2],
    studio: &ProjectSnapshot,
    lost: &[PathBuf],
    given: &dyn Fn(&Path) -> bool,
) -> Result<()> {
    for store in lost {
        let has_file = |path: &Path| files.entries.contains_key(path);
        let mut moved = script_paths_by_settings_id(&last.entries, store)?;
        moved.retain(|_, path| {
            last.entries.contains_key(&*path)
                && !given(path)
                && !has_file(path)
                && !other_file_form(path).is_some_and(|other| has_file(&other))
        });
        if moved.is_empty() {
            continue;
        }
        for row in scripts_document(studio.entries.get(store))?.instances {
            moved.remove(&row.settings_id);
        }
        for side in [&mut *files, &mut *last] {
            take_out(side, store, |id| moved.contains_key(id))?;
        }
        last.entries
            .retain(|path, _| !moved.values().any(|file| file == path));
    }
    Ok(())
}

/// Has the `files` name the scripts of the `lost` stores as `studio` does,
/// which can have moved them since the last sync: without its store a file
/// that stands where its script was then is that of no new one.
pub(super) fn name_scripts_as_studio<'a>(
    files: &mut std::borrow::Cow<ProjectSnapshot>,
    synced: &SyncedFiles,
    studio: &ProjectSnapshot,
    lost: impl Iterator<Item = &'a PathBuf>,
) -> Result<()> {
    let mut moved = Vec::new();
    for store in lost {
        let (Some(held), Some(SnapshotEntry::File(there))) =
            (synced.kept(store), studio.entries.get(store))
        else {
            continue;
        };
        let held = with_ids_since(&held, there)?.map_or(held, FileBytes::from);
        let last = PathMap::from_iter([(store.clone(), SnapshotEntry::file(held))]);
        let mut now = script_paths_by_settings_id(&studio.entries, store)?;
        for (id, was) in script_paths_by_settings_id(&last, store)? {
            let Some(now) = now.remove(&id).filter(|now| *now != was) else {
                continue;
            };
            let forms = [Some(was.clone()), other_file_form(&was)]
                .into_iter()
                .flatten();
            let file = forms
                .into_iter()
                .find(|file| files.entries.contains_key(file) && synced.hashes.contains_key(file));
            let taken = [Some(now.clone()), other_file_form(&now)];
            let is_free = |path: &PathBuf| !files.entries.contains_key(path);
            if let Some(file) = file
                && taken.iter().flatten().all(is_free)
            {
                moved.push((file, now));
            }
        }
    }
    if moved.is_empty() {
        return Ok(());
    }
    let entries = &mut files.to_mut().entries;
    for (file, now) in moved {
        if let Some(text) = entries.remove(&file) {
            entries.insert(now, text);
        }
    }
    Ok(())
}

/// Those of the `synced` paths that are gone with the `lost` stores: files of
/// their services, in either form a script's has.
pub(super) fn gone_with_stores<'a>(
    lost: &[PathBuf],
    synced: impl Iterator<Item = &'a PathBuf>,
    has_file: &dyn Fn(&Path) -> bool,
) -> impl Iterator<Item = &'a PathBuf> {
    let folders = folders_of(lost);
    let gone = move |path: &&PathBuf| {
        !has_file(path) && !other_file_form(path).is_some_and(|other| has_file(&other))
    };
    synced
        .filter(move |path| folders.contains(path))
        .filter(gone)
}

/// A store goes with the library it is of once the files lost that, and nothing else
/// does.
#[test]
fn the_store_of_a_library_goes_with_it_alone() -> Result<()> {
    use crate::tests::support::{settings_document, settings_instance};
    let store = |rows: &[&str]| {
        let root = settings_instance("lib", "Lib", "ModuleScript", None);
        let rows = rows.iter();
        let rows = rows.map(|name| settings_instance(*name, *name, "Folder", Some(0)));
        let store = settings_document([root].into_iter().chain(rows).collect());
        SnapshotEntry::file(encode_settings_bytecode(&store).unwrap())
    };
    let own = PathBuf::from("lib/instances/Lib.renium");
    let (project, root_project) = ("lib/default.project.json", "default.project.json");
    let script = PathBuf::from("lib/src/init.luau");
    let text = || SnapshotEntry::file(b"{}".to_vec());
    let side = |names: &[&str], stores: &[(&Path, SnapshotEntry)]| {
        let named = names.iter().map(|name| (PathBuf::from(name), text()));
        let stores = stores.iter();
        let stores = stores.map(|(path, store)| (path.to_path_buf(), store.clone()));
        ProjectSnapshot {
            entries: named.chain(stores).collect(),
        }
    };
    let (empty, edited) = (store(&[]), store(&["Studios"]));
    let (is, edited) = ((&*own, empty.clone()), (&*own, edited));
    let all = [project, root_project];
    let last = side(&all, &[is.clone(), (&script, text())]);
    for (what, files, studio, merged, goes) in [
        (
            "the library is gone",
            side(&all[1..], &[]),
            true,
            Some(&is),
            true,
        ),
        (
            "Studio has it no more",
            side(&all[1..], &[]),
            false,
            Some(&is),
            true,
        ),
        (
            "Studio has more in it",
            side(&all[1..], &[]),
            true,
            Some(&edited),
            false,
        ),
        (
            "the merge left it out",
            side(&all[1..], &[]),
            true,
            None,
            false,
        ),
        ("the library stays", side(&all, &[]), true, Some(&is), false),
        (
            "its store stays",
            side(&all[1..], std::slice::from_ref(&is)),
            true,
            Some(&is),
            false,
        ),
        (
            "another project is gone",
            side(&all[..1], &[]),
            true,
            Some(&is),
            false,
        ),
    ] {
        let stores = |has: bool| has.then(|| is.clone()).into_iter().collect::<Vec<_>>();
        let studio_has = studio;
        let studio = side(&[], &stores(studio));
        let sides = SnapshotSides {
            baseline: Some(&last),
            editor: &files,
            studio: &studio,
            paired: None,
            aligned: None,
            lost: &[],
            circles: &[],
            beside: None,
        };
        let held = merged.cloned().into_iter().collect::<Vec<_>>();
        let held = [&held[..], &[(&*script, text())]].concat();
        let mut merged = side(&[], &held);
        let before = merged.clone();
        let mut changes = MergeChanges::default();
        changes
            .aligned_studio
            .insert(own.clone(), settings_document(Vec::new()));
        drop_stores_of_libraries(&sides, &mut merged, &mut changes)?;
        let mut expected = before;
        if goes {
            expected.entries.remove(&own);
        }
        assert!(merged == expected, "{what}");
        assert_eq!(changes.aligned_studio.contains_key(&own), !goes, "{what}");
        let told = (goes && studio_has).then(|| own.clone());
        assert_eq!(changes.studio, told.into_iter().collect(), "{what}");
    }
    Ok(())
}

#[test]
fn only_a_folder_stands_for_a_script_whose_file_is_gone() {
    let [folder, script, part] = ["Folder", "ModuleScript", "Part"].map(|class| {
        SettingsBytecodeInstance::new("id".into(), "Box".into(), class.into(), Some(0))
    });
    assert!(stands_for_script(&folder, &script));
    for (now, was) in [(&part, &script), (&folder, &part), (&script, &folder)] {
        assert!(!stands_for_script(now, was), "{}", now.class_name);
    }
    assert!(are_script_and_folder(&script, &folder));
    assert!(!are_script_and_folder(&script, &part));
}
