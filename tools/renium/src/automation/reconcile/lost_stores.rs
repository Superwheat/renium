//! Stores the last sync knew and the files lost: deleted, or taken away by
//! Git for the moment. Such a store says nothing of its service, and neither
//! does what is gone with it. The scripts whose files are there still go to
//! Studio, and no push writes the store for them: it would hold them alone.
//! A merge reads what is gone as the last sync left it (`with_lost_stores`).

use super::*;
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
/// Studio: it is a store, or a store its service `had` is gone too.
pub(crate) fn lost_with_a_store(
    [root, source]: [&Path; 2],
    path: &Path,
    had: impl Fn(&Path) -> bool,
) -> bool {
    let service = || crate::editor::paths::service_from_changed_path(source, &root.join(path));
    is_store_path(path)
        || service().is_some_and(|service| {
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

/// Those of `services` that have a store the files lost since `synced`.
pub(super) fn services_without_store(
    (root, source): (&Path, &Path),
    services: Vec<String>,
    synced: &SyncedFiles,
) -> HashSet<String> {
    let lost = |service: &String| {
        let gone = stores_not_there(root, source, std::slice::from_ref(service));
        gone.iter().any(|store| synced.hashes.contains_key(store))
    };
    services.into_iter().filter(lost).collect()
}

/// The folders of the scripts of the `lost` stores.
fn script_folders(lost: &[PathBuf]) -> ScopeSet {
    let folder = |store: &PathBuf| {
        if (store.file_name())
            .is_some_and(|name| name == crate::system::files::SERVICE_SETTINGS_FILE_NAME)
        {
            return store.parent().map(Path::to_path_buf);
        }
        let project = crate::app::context::project_override()?;
        let root = project.parent()?;
        let folder = crate::project::storage::source_directory(&root.join(store));
        folder.strip_prefix(root).ok().map(Path::to_path_buf)
    };
    ScopeSet::new(&lost.iter().filter_map(folder).collect::<Vec<_>>())
}

/// Puts each script that `changes` makes in Studio beside the `lost` stores
/// at `Name.luau` where nothing stands below it, as Studio is read back: its
/// file may be `Name/init.luau` for what only the lost store held.
pub(super) fn settle_new_scripts(
    lost: &[PathBuf],
    studio: &ProjectSnapshot,
    merged: &mut ProjectSnapshot,
    changes: &mut MergeChanges,
) {
    let folders = script_folders(lost);
    let holds_none = |path: &Path| {
        let folder = path.parent().unwrap_or(path);
        let from = (Bound::Included(folder), Bound::Unbounded);
        (merged.entries.range::<Path, _>(from))
            .take_while(|(other, _)| other.starts_with(folder))
            .all(|(other, _)| other == path || !is_source_path(other))
    };
    let moved = (changes.studio.iter())
        .filter(|path| folders.contains(path) && !studio.entries.contains_key(*path))
        .filter(|path| merged.entries.contains_key(*path) && holds_none(path))
        .filter_map(|path| Some((path.clone(), script_file_form(path, false)?)))
        .collect::<Vec<_>>();
    for (path, plain) in moved {
        changes.studio.remove(&path);
        changes.studio.insert(plain.clone());
        if let Some(text) = merged.entries.remove(&path) {
            merged.entries.insert(plain, text);
        }
    }
}

/// Those of the `synced` paths that are gone with the `lost` stores: files of
/// their services, in either form a script's has.
pub(super) fn gone_with_stores<'a>(
    lost: &[PathBuf],
    synced: impl Iterator<Item = &'a PathBuf>,
    has_file: &dyn Fn(&Path) -> bool,
) -> impl Iterator<Item = &'a PathBuf> {
    let folders = script_folders(lost);
    let gone = move |path: &&PathBuf| {
        let other = [true, false].map(|holds| script_file_form(path, holds));
        !(other.iter().flatten().chain([*path])).any(|path| has_file(path))
    };
    synced
        .filter(move |path| folders.contains(path))
        .filter(gone)
}
