//! Stores the last sync knew and the files lost: deleted, or taken away by
//! Git for the moment. Such a store says nothing of its service, and neither
//! does what is gone with it. The scripts whose files are there still go to
//! Studio, and no push writes the store for them: it would hold them alone.
//! A merge reads what is gone as the last sync left it (`with_lost_stores`).

use super::moved_files::left_by_a_move;
use super::*;
use crate::project::storage::store_target;
use crate::snapshot::export::is_store_path;
use std::ops::Bound;

/// The stores of `services` that are not there, from the project's root.
pub(super) fn stores_not_there(root: &Path, source: &Path, services: &[String]) -> Vec<PathBuf> {
    let own = (services.iter()).map(|service| service_settings_path(&source.join(service)));
    let mapped = (crate::project::storage::mapped_stores(root).into_iter())
        .filter(|(target, _)| services.contains(&target[0]))
        .map(|(_, store)| store);
    own.chain(mapped)
        .filter(|store| !store.exists())
        .filter_map(|store| Some(store.strip_prefix(root).ok()?.to_path_buf()))
        .collect()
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

/// Those of `services` that the last sync with Studio had.
pub(super) fn lost_stores(
    context: &BoundContext,
    bridge: &BridgeServer,
    services: &[String],
) -> Result<Vec<PathBuf>> {
    let (root, source) = (Path::new(&context.root), Path::new(&context.source));
    let mut lost = stores_not_there(root, source, services);
    if !lost.is_empty() {
        let synced = synced_files(context, bridge)?;
        lost.retain(|store| synced.hashes.contains_key(store));
    }
    Ok(lost)
}

/// The files with a store for each of the `differences` where no sync had
/// one: what `studio` holds, without the scripts that a sync had and the
/// files lost, as far as the push `names` them.
pub(super) fn with_stores_never_had(
    source: &Path,
    synced: &SyncedFiles,
    (project, studio): (&ProjectSnapshot, &ProjectSnapshot),
    differences: &HashSet<PathBuf>,
    names: &dyn Fn(&Path) -> bool,
) -> Result<Option<(ProjectSnapshot, Vec<PathBuf>)>> {
    let mut given = None;
    let gone = |file: &PathBuf| {
        synced.hashes.contains_key(file) && !project.entries.contains_key(file) && names(file)
    };
    if !synced
        .hashes
        .keys()
        .any(|file| is_source_path(file) && gone(file))
    {
        return Ok(None);
    }
    let never_had = |path: &&PathBuf| {
        is_store_path(path)
            && !project.entries.contains_key(*path)
            && !synced.hashes.contains_key(*path)
    };
    for path in differences.iter().filter(never_had) {
        let Some(service) = service_of(path) else {
            continue;
        };
        let mut store = settings_document(studio.entries.get(path))?;
        let files = source_paths_by_settings_index(&store, path)?;
        let scripts = (files.iter().enumerate())
            .filter(|(_, file)| file.as_ref().is_some_and(gone))
            .map(|(row, _)| row)
            .collect::<Vec<_>>();
        if scripts.is_empty() {
            continue;
        }
        let folder = source.join(&service);
        crate::editor::paths::remove_scripts_without_files(&mut store, &service, &folder, scripts)?;
        let (files, stores) = given.get_or_insert_with(|| (project.clone(), Vec::new()));
        let store = SnapshotEntry::File(encode_settings_bytecode(&store)?);
        files.entries.insert(path.clone(), store);
        stores.push(path.clone());
    }
    Ok(given)
}

/// The services that have a store the files lost since `synced`, also those
/// whose folder went too.
pub(super) fn services_without_store(
    (root, source): (&Path, &Path),
    synced: &SyncedFiles,
) -> HashSet<String> {
    let stores = synced.hashes.keys().filter(|path| is_store_path(path));
    let services = stores.filter_map(|store| store_target(store)?.into_iter().next());
    let lost = |service: &String| {
        let gone = stores_not_there(root, source, std::slice::from_ref(service));
        gone.iter().any(|store| synced.hashes.contains_key(store))
    };
    let services = services.collect::<HashSet<_>>();
    services.into_iter().filter(lost).collect()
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
    let mut lost = stores_not_there(root, source, services);
    lost.retain(|store| synced.hashes.contains_key(store));
    if lost.is_empty() {
        return HashSet::new();
    }
    let has_file = |path: &Path| root.join(path).exists();
    gone_with_stores(&lost, synced.hashes.keys(), &has_file)
        .filter(|path| !left_by_a_move((root, source), path, followed))
        .cloned()
        .collect()
}

/// The folders of the scripts of the `lost` stores.
fn folders_of(lost: &[PathBuf]) -> ScopeSet {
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
        let from = (Bound::Included(folder), Bound::Unbounded);
        (scripts.entries.range::<Path, _>(from))
            .take_while(|(other, _)| other.starts_with(folder))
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
