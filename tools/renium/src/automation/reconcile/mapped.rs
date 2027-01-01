//! Where the project mapped its files at the last sync. What Studio still has
//! at such a place, once the project maps it no more and no file makes it, is
//! neither new in Studio nor removed there: a sync stops and says so.

use super::*;
use crate::editor::sync::studio_service_instances;
use crate::snapshot::export::{SettledFiles, is_store_path, service_publish_paths};
use crate::system::files::{atomic_write_note, exact_path_key, read_file_if_present};

/// What the project maps, by the places of the instances.
pub(crate) type Mapped = BTreeMap<Vec<String>, String>;

/// The file of these beside the `state` of the last sync.
fn mapped_path(state: &Path) -> PathBuf {
    state.with_extension("").with_extension("mapped")
}

fn last_mapped(path: &Path) -> Result<Mapped> {
    let bytes = read_file_if_present(path)?;
    Ok((bytes.and_then(|bytes| rmp_serde::from_slice(&bytes).ok())).unwrap_or_default())
}

/// Keeps where the project mapped its files of the `services` both sides now
/// hold alike, which the `state` of their last sync tells. It is `now` what
/// the project mapped as that sync began: it can map others since.
pub(crate) fn remember_mapped(
    (root, mut now): (&Path, Mapped),
    state: &Path,
    services: &[String],
) -> Result<()> {
    let path = mapped_path(state);
    let last = last_mapped(&path)?;
    let sources = now.values().cloned().collect::<HashSet<_>>();
    let mut others = last.clone();
    now.retain(|target, _| services.contains(&target[0]));
    others.retain(|target, _| !services.contains(&target[0]));
    now.append(&mut others);
    if now != last {
        let given_up = last
            .iter()
            .filter(|(target, _)| services.contains(&target[0]) && !now.contains_key(*target))
            // Mapped to another place, they are no less synced.
            .filter(|(_, source)| !sources.contains(*source))
            .collect::<Vec<_>>();
        forget_unmapped((root, state), &given_up, &now)?;
        atomic_write_note(&path, &rmp_serde::to_vec(&now)?)?;
    }
    Ok(())
}

/// Takes the folders `given_up`, which the project does not sync any more, out
/// of the last sync with their stores, so that they are new once it maps them
/// again. What it maps `now` stays.
fn forget_unmapped(
    (root, state): (&Path, &Path),
    given_up: &[(&Vec<String>, &String)],
    now: &Mapped,
) -> Result<()> {
    if given_up.is_empty() {
        return Ok(());
    }
    super::common_state::wait_until_settled(state);
    if let Some(files) = SyncedFiles::read(state.to_path_buf())? {
        let mut synced = service_publish_paths(root, Path::new("src"), &sync_services())?;
        let is_given_up = |place: &[String]| {
            given_up.iter().any(|(target, _)| place.starts_with(target))
                && !now.keys().any(|target| place.starts_with(target))
        };
        let stores = files.hashes.keys().filter(|path| is_store_path(path));
        let of = crate::project::storage::store_target;
        let stores = stores.filter(|path| of(path).is_some_and(|it| is_given_up(&it)));
        let mut gone = stores.cloned().collect::<Vec<_>>();
        // The folder of a service's stores has the others too.
        synced.retain(|path| !gone.iter().any(|store| store.starts_with(path)));
        let sources = given_up.iter().map(|(_, source)| Path::new(source));
        let sources = sources.map(|source| config::files_of(source).to_path_buf());
        let sources = sources.collect::<Vec<_>>();
        synced.retain(|path| !sources.contains(path));
        gone.extend(sources);
        files.remember(&gone, &synced, &PathMap::new(), SettledFiles::new())?;
    }
    Ok(())
}

/// Refuses a sync of `services` while Studio has something at a place that
/// the project no longer maps.
pub(crate) fn refuse_unmapped(
    bridge: &BridgeServer,
    (root, state): (&Path, &Path),
    services: &[String],
) -> Result<()> {
    let gone = unmapped_in_studio(bridge, (root, state), services)?;
    if !gone.is_empty() {
        bail!(unmapped_message(root, &gone)?);
    }
    Ok(())
}

/// The places in `services` that the project no longer maps and where Studio
/// still has something.
pub(crate) fn unmapped_in_studio(
    bridge: &BridgeServer,
    (root, state): (&Path, &Path),
    services: &[String],
) -> Result<Mapped> {
    let mut gone = last_mapped(&mapped_path(state))?;
    gone.retain(|target, _| services.contains(&target[0]));
    if gone.is_empty() {
        return Ok(gone);
    }
    config::retain_unmade(root, &mut gone)?;
    let of = gone.keys().map(|target| target[0].clone());
    for service in of.collect::<BTreeSet<_>>() {
        let (held, _) = studio_service_instances(bridge, &service)?;
        gone.retain(|target, _| {
            target[0] != service || held.iter().any(|row| row.path_segments == *target)
        });
    }
    Ok(gone)
}

/// The places that the project maps only since the last sync and whose files
/// that sync had elsewhere. Nothing removed these files in Studio.
pub(crate) fn mapped_anew(root: &Path, state: &Path) -> Result<Mapped> {
    let last = last_mapped(&mapped_path(state))?;
    if last.is_empty() {
        return Ok(last);
    }
    let mut anew = config::mapped_places(root)?;
    anew.retain(|target, _| !last.contains_key(target));
    if anew.is_empty() {
        return Ok(anew);
    }
    let files = super::types::last_synced_files(state).unwrap_or_default();
    anew.retain(|_, source| files.held_below(root, config::files_of(Path::new(source))));
    Ok(anew)
}

pub(crate) fn unmapped_message(root: &Path, gone: &Mapped) -> Result<String> {
    let project = config::load_project(None, Some(root))?.path;
    let project = exact_path_key(project.strip_prefix(root).unwrap_or(&project));
    let places = (gone.iter())
        .map(|(target, source)| format!("{source} to {}", target.join(".")))
        .collect::<Vec<_>>();
    let services = (gone.keys().map(|target| target[0].as_str())).collect::<BTreeSet<_>>();
    Ok(format!(
        "{project} no longer maps {}, which Studio still has. Rename or delete it in Studio, or let `rbx ps -s {} --replace-studio` make Studio as the files have it. Nothing was changed.",
        places.join(" and "),
        Vec::from_iter(services).join(",")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder both sides gave up is new once the project maps it again.
    #[test]
    fn the_last_sync_forgets_a_folder_that_is_mapped_no_more() -> Result<()> {
        let root = crate::tests::support::temp_dir("mapped-no-more");
        let maps = |sources: &[&str]| {
            let mounts = (sources.iter())
                .map(|name| json!({"source": format!("src/{name}"), "target": format!("ReplicatedStorage.{name}")}))
                .collect::<Vec<_>>();
            let project = json!({"schemaVersion": 1, "mounts": mounts});
            fs::write(root.join("renium.project.jsonc"), project.to_string())
        };
        let state = pull_state_path(&root, "pair");
        fs::create_dir_all(state.parent().context("A state has a folder")?)?;
        let services = ["ReplicatedStorage".to_string()];
        let held = [
            "instances/ReplicatedStorage/box.renium",
            "src/box/A.luau",
            "instances/ReplicatedStorage/extra.renium",
            "src/extra/A.luau",
        ]
        .map(PathBuf::from);
        for name in ["box", "extra"] {
            fs::create_dir_all(root.join("src").join(name))?;
        }
        maps(&["box", "extra"])?;
        let files = SyncedFiles {
            path: state.clone(),
            ..Default::default()
        };
        let hashes = held.iter().map(|path| (path.clone(), "digest".into()));
        files.advance(&held, &[], hashes, SettledFiles::new())?;
        for (sources, known) in [
            (&["box", "extra"][..], 4),
            (&["box"][..], 2),
            (&["box", "extra"][..], 2),
        ] {
            maps(sources)?;
            let now = config::mapped_places(&root)?;
            // The project maps all of them again before the sync is noted.
            maps(&["box", "extra"])?;
            remember_mapped((&root, now), &state, &services)?;
            let files = SyncedFiles::read(state.clone())?.context("The last sync is noted")?;
            let known = BTreeSet::from_iter(&held[..known]);
            assert!(
                files.hashes.keys().collect::<BTreeSet<_>>() == known,
                "{sources:?}"
            );
        }
        // Of the places that are new, one has files the last sync had elsewhere.
        assert!(mapped_anew(&root, &state)?.is_empty());
        let mounts = [("box", "box"), ("box", "Moved"), ("extra", "Else")].map(
            |(name, target)| json!({"source": format!("src/{name}"), "target": format!("ReplicatedStorage.{target}")}),
        );
        let project = json!({"schemaVersion": 1, "mounts": mounts});
        fs::write(root.join("renium.project.jsonc"), project.to_string())?;
        let anew = mapped_anew(&root, &state)?;
        assert!(
            anew.into_keys()
                .eq([["ReplicatedStorage", "Moved"].map(String::from).to_vec()])
        );
        // Once it is there, the next place it gets is no less another one.
        for place in ["ReplicatedStorage.Moved", "ServerStorage.Moved"] {
            let mounts = json!([{"source": "src/box", "target": place}]);
            let project = json!({"schemaVersion": 1, "mounts": mounts});
            fs::write(root.join("renium.project.jsonc"), project.to_string())?;
            assert_eq!(mapped_anew(&root, &state)?.len(), 1, "{place}");
            remember_mapped((&root, config::mapped_places(&root)?), &state, &services)?;
        }
        Ok(())
    }
}
