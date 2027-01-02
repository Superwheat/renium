//! Scripts whose file went from the files and that hold instances: the files'
//! store has a folder in the place of each. Studio may have edited or moved
//! the script, a decision may keep its file, and that can be back, so a merge
//! takes them as the scripts they were. Those without a file afterwards are
//! folders.

use super::file_edits::is_lost_text;
use super::merge::source_paths_by_settings_index;
use super::unlike_rows::rows_changed;
use super::*;
use crate::editor::document::{change_class, restore_script};
use crate::project::storage::store_service_name;
use crate::settings::bytecode::blocks::same_structure_frame;
use crate::snapshot::export::is_store_path;

/// The files' side of a merge with those as scripts, and their ids.
pub(super) struct LostFiles {
    pub(super) files: ProjectSnapshot,
    pub(super) scripts: HashSet<String>,
}

impl LostFiles {
    pub(super) fn find(sides: &SnapshotSides<'_>) -> Result<Option<Self>> {
        let Some(baseline) = sides.baseline else {
            return Ok(None);
        };
        let held = |path: &Path| (baseline.entries.get(path)).filter(|last| !is_lost_text(last));
        let last = |path: &Path| match held(path) {
            Some(SnapshotEntry::File(last)) => Some(last),
            _ => None,
        };
        let changed = (sides.editor.entries.iter())
            .filter(|(path, _)| is_store_path(path))
            .filter_map(|(path, store)| match store {
                SnapshotEntry::File(store) => Some((store_service_name(path)?, (path, store))),
                _ => None,
            })
            .filter(|(_, (path, store))| {
                last(path).is_none_or(|last| !same_structure_frame(last, store))
            })
            .collect::<BTreeMap<_, _>>();
        let of_class = |store: &[u8], is: fn(&str) -> bool| -> Result<Vec<String>> {
            let store = SettingsBytecode::held_structure(store)?;
            let rows = store.instances.iter().filter(|row| is(&row.class_name));
            Ok(rows.map(|row| row.settings_id.clone()).collect())
        };
        let mut were = HashSet::new();
        for store in changed.values().filter_map(|(path, _)| last(path)) {
            were.extend(of_class(store, is_lua_source_class)?);
        }
        let mut any = false;
        for (_, store) in changed.values().filter(|_| !were.is_empty()) {
            let folders = of_class(store, |class| class == "Folder")?;
            any |= folders.iter().any(|id| were.contains(id));
        }
        if !any {
            return Ok(None);
        }
        let mut known = BTreeMap::new();
        let mut stays = HashSet::new();
        for (service, (path, store)) in &changed {
            for instance in scripts_document(held(path))?.instances {
                let here = (service, instance.settings_id.clone());
                let script = Some(instance).filter(|row| is_lua_source_class(&row.class_name));
                known.insert(here, script);
            }
            let ids = of_class(store, |_| true)?;
            stays.extend(ids.into_iter().map(|id| (service, id)));
        }
        // Two stores may have an id in common.
        let moved = (known.iter().filter(|(here, _)| !stays.contains(*here)))
            .filter_map(|((_, id), script)| Some((id, script.as_ref()?)))
            .collect::<HashMap<_, _>>();
        let mut found = None;
        for (service, (path, bytes)) in &changed {
            let was = |id: &String| match known.get(&(service, id.clone())) {
                Some(script) => script.as_ref(),
                None => moved.get(id).copied(),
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
                .insert((*path).clone(), SnapshotEntry::file(store));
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
                SnapshotEntry::file(store)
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
