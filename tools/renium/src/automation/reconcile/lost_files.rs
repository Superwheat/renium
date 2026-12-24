//! Scripts whose file is gone from the files and that hold instances: the
//! files' store has a folder in the place of each. Studio may have edited or
//! moved the script, and a decision may keep its file, so a merge takes them
//! as the scripts they were. Those without a file afterwards are folders.

use super::merge::source_paths_by_settings_index;
use super::unlike_rows::rows_changed;
use super::*;
use crate::editor::document::{change_class, restore_script};
use crate::project::storage::store_service_name;
use crate::snapshot::export::is_store_path;

/// The files' side of a merge with those as scripts, and their ids.
pub(super) struct LostFiles {
    pub(super) files: ProjectSnapshot,
    scripts: HashSet<String>,
}

impl LostFiles {
    pub(super) fn find(sides: &SnapshotSides<'_>) -> Result<Option<Self>> {
        let Some(baseline) = sides.baseline else {
            return Ok(None);
        };
        let files = &sides.editor.entries;
        let lost = |path: &PathBuf| is_source_path(path) && !files.contains_key(path);
        if !baseline.entries.keys().any(lost) {
            return Ok(None);
        }
        let changed = (files.iter())
            .filter(|(path, store)| {
                is_store_path(path) && baseline.entries.get(*path) != Some(*store)
            })
            .filter_map(|(path, store)| Some((store_service_name(path)?, (path, store))))
            .collect::<BTreeMap<_, _>>();
        let mut scripts = HashMap::new();
        let mut known = HashSet::new();
        for (service, (path, _)) in &changed {
            let last = scripts_document(baseline.entries.get(*path))?;
            let paths = script_paths_by_settings_id(&baseline.entries, path)?;
            for instance in last.instances {
                let id = instance.settings_id.clone();
                if paths.get(&id).is_some_and(lost) {
                    scripts.insert((service, id.clone()), instance);
                }
                known.insert((service, id));
            }
        }
        let mut found = None;
        for (service, (path, store)) in changed.iter().filter(|_| !scripts.is_empty()) {
            let SnapshotEntry::File(bytes) = store else {
                continue;
            };
            let was = |id: &String| {
                let here = (service, id.clone());
                if known.contains(&here) {
                    return scripts.get(&here);
                }
                changed
                    .keys()
                    .find_map(|other| scripts.get(&(other, id.clone())))
            };
            let structure = SettingsBytecode::decode_structure(bytes)?;
            let folders = (structure.instances.iter().enumerate())
                .filter(|(_, instance)| instance.class_name == "Folder")
                .filter_map(|(row, instance)| Some((row, was(&instance.settings_id)?)))
                .collect::<BTreeMap<_, _>>();
            if folders.is_empty() {
                continue;
            }
            let rows = folders.keys().copied().collect::<Vec<_>>();
            let store = rows_changed(bytes, &rows, |document| {
                for (row, script) in &folders {
                    restore_script(&mut document.instances[*row], script);
                }
                Ok(())
            })?;
            let found = found.get_or_insert_with(|| Self {
                files: sides.editor.clone(),
                scripts: HashSet::new(),
            });
            found
                .files
                .entries
                .insert((*path).clone(), SnapshotEntry::File(store));
            let ids = folders
                .keys()
                .map(|row| &structure.instances[*row].settings_id);
            found.scripts.extend(ids.cloned());
        }
        Ok(found)
    }

    pub(super) fn settle(
        self,
        sides: &SnapshotSides<'_>,
        merged: &mut ProjectSnapshot,
        changes: &mut MergeChanges,
    ) -> Result<()> {
        let changed = |path: &&PathBuf| {
            is_store_path(path)
                && (self.files.entries.get(*path) != sides.editor.entries.get(*path)
                    || changes.editor.contains(*path)
                    || changes.studio.contains(*path))
        };
        let stores = merged.entries.keys().filter(changed).cloned();
        for path in stores.collect::<Vec<_>>() {
            let document = scripts_document(merged.entries.get(&path))?;
            let files = source_paths_by_settings_index(&document, &path)?;
            let (kept, gone) = (document.instances.iter().zip(files).enumerate())
                .filter(|(_, (instance, _))| self.scripts.contains(&instance.settings_id))
                .filter_map(|(row, (_, file))| Some((row, file?)))
                .partition::<Vec<_>, _>(|(_, file)| merged.entries.contains_key(file));
            if !kept.is_empty() {
                changes.editor.insert(path.clone());
            }
            if gone.is_empty() {
                continue;
            }
            let rows = gone.into_iter().map(|(row, _)| row).collect::<Vec<_>>();
            let Some(SnapshotEntry::File(held)) = merged.entries.get(&path) else {
                continue;
            };
            let mut scripts = Vec::with_capacity(rows.len());
            let store = rows_changed(held, &rows, |document| {
                for row in &rows {
                    scripts.push(document.instances[*row].clone());
                    change_class(&mut document.instances[*row], "Folder");
                }
                Ok(())
            })?;
            if changes.studio.insert(path.clone()) {
                let studio = settings_document(merged.entries.get(&path))?;
                changes.aligned_studio.insert(path.clone(), studio);
            } else if let Some(studio) = changes.aligned_studio.get_mut(&path) {
                read_as(studio, &scripts);
            }
            let store = if changes.editor.contains(&path) {
                SnapshotEntry::File(store)
            } else {
                sides.editor.entries[&path].clone()
            };
            merged.entries.insert(path, store);
        }
        Ok(())
    }
}

/// Gives Studio's document of a merge the values of `scripts` where it holds
/// those unread, which says Studio has them so.
fn read_as(studio: &mut SettingsBytecode, scripts: &[SettingsBytecodeInstance]) {
    let scripts = (scripts.iter())
        .map(|script| (script.settings_id.as_str(), script))
        .collect::<HashMap<_, _>>();
    for instance in &mut studio.instances {
        if crate::settings::held::stands_unchanged(&instance.properties)
            && let Some(script) = scripts.get(instance.settings_id.as_str())
        {
            instance.properties.clone_from(&script.properties);
            instance.attributes.clone_from(&script.attributes);
        }
    }
}
