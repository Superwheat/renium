//! Stores the last sync knew and the files lost: deleted, or taken away by
//! Git for the moment. Such a store says nothing of its service, and neither
//! does what is gone with it. The scripts whose files are there still go to
//! Studio, and no push writes the store for them: it would hold them alone.

use super::*;
use crate::snapshot::export::is_store_path;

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

/// Lets what Studio holds of the `lost` stores and their scripts stand in the
/// project where it has nothing, and answers where.
pub(super) fn stand_in(
    root: &Path,
    lost: &[PathBuf],
    project: &mut ProjectSnapshot,
    studio: &ProjectSnapshot,
) -> HashSet<PathBuf> {
    let scripts = |store: &PathBuf| {
        let folder = crate::project::storage::source_directory(&root.join(store));
        folder.strip_prefix(root).ok().map(Path::to_path_buf)
    };
    let scopes = (lost.iter().cloned()).chain(lost.iter().filter_map(scripts));
    let scopes = ScopeSet::new(&scopes.collect::<Vec<_>>());
    let given = (studio.entries.iter())
        .filter(|(path, _)| !lost.is_empty() && scopes.contains(path))
        .filter(|(path, _)| !project.entries.contains_key(*path))
        .map(|(path, entry)| (path.clone(), entry.clone()))
        .collect::<Vec<_>>();
    let paths = given.iter().map(|(path, _)| path.clone()).collect();
    project.entries.extend(given);
    paths
}
