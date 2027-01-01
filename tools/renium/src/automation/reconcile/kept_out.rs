//! What the project's `filters` keep out of a push as whole instances: it is
//! no part of the push and stays work of the files, as an edit that nobody
//! sent does. Single fields are left out as the push is written.

use super::common_state::{script_folders, without_changes_of};
use super::merge::{paths_as_held, script_paths_of};
use super::*;
use crate::editor::paths::{build_editor_instance_paths, infer_editor_source_path_spec_in_service};
use crate::project::config::{
    FilterDirection, FilterRule, filter_allows_instance, filter_candidate_fields,
    filter_path_segments,
};
use crate::project::storage::store_target;
use crate::snapshot::export::is_store_path;

#[derive(Default)]
pub(super) struct KeptOut {
    /// The stores as both sides hold them once the rest of a push went.
    pub(super) stores: BTreeMap<PathBuf, FileBytes>,
    pub(super) scripts: BTreeSet<PathBuf>,
}

fn allows(
    rules: &[FilterRule],
    instance: &SettingsBytecodeInstance,
    path: &[String],
) -> Result<bool> {
    let fields = filter_candidate_fields(&instance.properties, &instance.attributes);
    let path = filter_path_segments(path);
    let (id, name) = (&instance.settings_id, &instance.name);
    let candidate = fields.candidate(id, &path, name, &instance.class_name);
    filter_allows_instance(rules, FilterDirection::FilesToStudio, &candidate)
}

/// The rules of the project at `root` that can keep a whole instance out.
pub(super) fn rules_of_instances(root: &Path) -> Result<Option<Vec<FilterRule>>> {
    let rules = crate::editor::sync::files_to_studio_filter_rules(root)?;
    Ok(rules.filter(|rules| {
        let mut rules = rules.iter();
        rules.any(|rule| rule.property.is_none() && rule.attribute.is_none())
    }))
}

impl KeptOut {
    /// Of what differs between the `files` and Studio, which the `last` sync
    /// left otherwise.
    pub(super) fn of(
        context: &BoundContext,
        rules: &[FilterRule],
        [last, files, studio]: [&ProjectSnapshot; 3],
        (settled, differences): (&BTreeMap<PathBuf, FileBytes>, &HashSet<PathBuf>),
    ) -> Result<Self> {
        let root = Path::new(&context.root);
        let services = services_for_snapshot_paths(context, differences);
        let mut out = Self::default();
        let (mut known, mut above) = (HashSet::new(), HashSet::new());
        let stores = (studio.entries.keys())
            .filter(|path| is_store_path(path))
            .filter_map(|path| Some((path, store_target(path)?)))
            .filter(|(_, target)| target.first().is_some_and(|name| services.contains(name)))
            .collect::<Vec<_>>();
        for (path, target) in &stores {
            let Some((name, holders)) = target.split_last() else {
                continue;
            };
            let now = settled.get(*path).cloned().map(SnapshotEntry::File);
            let now = now.as_ref().or_else(|| files.entries.get(*path));
            let was = (last.entries.get(*path)).or_else(|| studio.entries.get(*path));
            let (Some(SnapshotEntry::File(now)), Some(SnapshotEntry::File(was))) = (now, was)
            else {
                continue;
            };
            let there = studio.entries.get(*path);
            let (now, was) = (
                SnapshotEntry::File(now.clone()),
                SnapshotEntry::File(was.clone()),
            );
            let sides = [(Some(&was), last), (there, studio), (Some(&now), files)];
            let mut ids = HashSet::new();
            let mut scripts = Vec::new();
            for (store, side) in sides {
                let document = settings_document(store)?;
                let places = build_editor_instance_paths(&document, name);
                for (instance, place) in document.instances.iter().zip(places) {
                    let Some(place) = place else {
                        continue;
                    };
                    let place = [holders, &place.path_segments].concat();
                    if !allows(rules, instance, &place)? {
                        ids.insert(instance.settings_id.clone());
                        above.insert(place);
                    }
                }
                let named = script_paths_of(&document, path)?;
                scripts.extend(paths_as_held(named, |path| side.entries.contains_key(path)));
            }
            for (id, script) in scripts {
                if ids.contains(&id) && differences.contains(&script) {
                    out.scripts.insert(script.clone());
                }
                known.insert(script);
            }
            if differences.contains(*path)
                && let (SnapshotEntry::File(was), SnapshotEntry::File(now)) = (&was, &now)
                && let Some(both) = without_changes_of([was, now], &ids)?
            {
                out.stores.insert((*path).clone(), both);
            }
        }
        // A new script has its file before it has a row in a store.
        for (store, folder) in script_folders(root, stores.iter().map(|(path, _)| *path)) {
            let Some(target) = store_target(store) else {
                continue;
            };
            let new = (differences.iter())
                .filter(|path| is_source_path(path) && path.starts_with(&folder))
                .filter(|path| !known.contains(*path));
            for path in new {
                let (folder, file) = (root.join(&folder), root.join(path));
                let Some(spec) =
                    infer_editor_source_path_spec_in_service(&folder, &target[0], &file)
                else {
                    continue;
                };
                let script = SettingsBytecodeInstance::new(
                    String::new(),
                    spec.instance_name.clone(),
                    spec.class_name.clone(),
                    None,
                );
                let place = [&target[..], &spec.path_segments[1..]].concat();
                let is_below = (1..place.len()).any(|depth| above.contains(&place[..depth]));
                if is_below || !allows(rules, &script, &place)? {
                    out.scripts.insert(path.clone());
                }
            }
        }
        Ok(out)
    }
}
