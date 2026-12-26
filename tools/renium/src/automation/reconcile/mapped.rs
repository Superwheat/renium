//! Where the project mapped its files at the last sync. What Studio still has
//! at such a place, once the project maps it no more and no file makes it, is
//! neither new in Studio nor removed there: a sync stops and says so.

use super::*;
use crate::editor::sync::studio_service_instances;
use crate::system::files::{atomic_write_note, exact_path_key, read_file_if_present};

type Mapped = BTreeMap<Vec<String>, String>;

/// The file of these beside the `state` of the last sync.
fn mapped_path(state: &Path) -> PathBuf {
    state.with_extension("").with_extension("mapped")
}

fn last_mapped(path: &Path) -> Result<Mapped> {
    let bytes = read_file_if_present(path)?;
    Ok((bytes.and_then(|bytes| rmp_serde::from_slice(&bytes).ok())).unwrap_or_default())
}

/// Keeps where the project maps its files of the `services` both sides now
/// hold alike, which the `state` of their last sync tells.
pub(crate) fn remember_mapped(root: &Path, state: &Path, services: &[String]) -> Result<()> {
    let path = mapped_path(state);
    let last = last_mapped(&path)?;
    let mut now = config::mapped_places(root)?;
    let mut others = last.clone();
    now.retain(|target, _| services.contains(&target[0]));
    others.retain(|target, _| !services.contains(&target[0]));
    now.append(&mut others);
    if now != last {
        atomic_write_note(&path, &rmp_serde::to_vec(&now)?)?;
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
    let mut gone = last_mapped(&mapped_path(state))?;
    gone.retain(|target, _| services.contains(&target[0]));
    if gone.is_empty() {
        return Ok(());
    }
    config::retain_unmade(root, &mut gone)?;
    let of = gone.keys().map(|target| target[0].clone());
    for service in of.collect::<BTreeSet<_>>() {
        let (held, _) = studio_service_instances(bridge, &service)?;
        gone.retain(|target, _| {
            target[0] != service || held.iter().any(|row| row.path_segments == *target)
        });
    }
    if gone.is_empty() {
        return Ok(());
    }
    let project = config::load_project(None, Some(root))?.path;
    let project = exact_path_key(project.strip_prefix(root).unwrap_or(&project));
    let places = (gone.iter())
        .map(|(target, source)| format!("{source} to {}", target.join(".")))
        .collect::<Vec<_>>();
    let services = (gone.keys().map(|target| target[0].as_str())).collect::<BTreeSet<_>>();
    bail!(
        "{project} no longer maps {}, which Studio still has. Rename or delete it in Studio, or let `rbx ps -s {} --replace-studio` make Studio as the files have it. Nothing was changed.",
        places.join(" and "),
        Vec::from_iter(services).join(",")
    )
}
