//! Scripts that a store of the files has no instance of while their files are
//! there: Git can bring a store back from before they were synced. A script
//! goes with its file, so a push and a merge read the store with them.

use super::lost_stores::gone_with_stores;
use super::merge::source_paths_by_settings_index;
use super::*;
use crate::snapshot::export::is_store_path;

/// The scripts `change` would remove whose files are there, by their rows in
/// `previous`.
fn kept_scripts(
    store: &Path,
    change: &PreparedEditorSettingsChange,
    has_file: &dyn Fn(&Path) -> bool,
) -> Result<Vec<usize>> {
    let ids = (change.current.instances.iter())
        .filter(|instance| is_lua_source_class(&instance.class_name))
        .map(|instance| instance.settings_id.as_str())
        .collect::<HashSet<_>>();
    let removed = |instance: &SettingsBytecodeInstance| {
        is_lua_source_class(&instance.class_name) && !ids.contains(instance.settings_id.as_str())
    };
    if !change.previous.instances.iter().any(removed) {
        return Ok(Vec::new());
    }
    let taken = (source_paths_by_settings_index(&change.current, store)?.into_iter())
        .flatten()
        .collect::<HashSet<_>>();
    let files = source_paths_by_settings_index(&change.previous, store)?;
    // Without what stood below it a script goes by the other form of its file.
    let is_kept = |file: &PathBuf| {
        let other = other_file_form(file);
        let is_there = |file: &PathBuf| has_file(file);
        let goes_by_other = other
            .as_ref()
            .is_some_and(|other| is_there(other) != is_there(file) && taken.contains(other));
        !taken.contains(file)
            && !goes_by_other
            && (is_there(file) || other.as_ref().is_some_and(is_there))
    };
    Ok((change.previous.instances.iter().zip(files).enumerate())
        .filter(|(_, (instance, file))| removed(instance) && file.as_ref().is_some_and(&is_kept))
        .map(|(row, _)| row)
        .collect())
}

/// `files` with each store as holding its `kept_scripts`, if any has some.
pub(super) fn with_kept_scripts(
    files: &ProjectSnapshot,
    prepared: &HashMap<PathBuf, PreparedEditorSettingsChange>,
    has_file: &dyn Fn(&Path) -> bool,
) -> Result<Option<ProjectSnapshot>> {
    let mut whole = None;
    for (path, change) in prepared {
        let kept = kept_scripts(path, change, has_file)?;
        if kept.is_empty() {
            continue;
        }
        let mut store = settings_document(files.entries.get(path))?;
        let mut rows = (store.instances.iter().enumerate())
            .map(|(row, instance)| (instance.settings_id.clone(), row))
            .collect();
        for row in kept {
            give_instance(&mut store, &change.previous, row, &mut rows);
        }
        (whole.get_or_insert_with(|| files.clone()).entries).insert(
            path.clone(),
            SnapshotEntry::file(encode_settings_bytecode(&store)?),
        );
    }
    Ok(whole)
}

/// Writes the stores of `whole`, `files` with its `kept_scripts`, over those of
/// the project: a script no store has would stay in Studio when its file goes.
/// Whether all are written. One that changed since `files` was read stays.
pub(super) fn give_back(
    root: &Path,
    files: &ProjectSnapshot,
    whole: &ProjectSnapshot,
) -> Result<bool> {
    for (path, store) in &whole.entries {
        let held = files.entries.get(path);
        let SnapshotEntry::File(bytes) = store else {
            continue;
        };
        if held == Some(store) {
            continue;
        }
        let file = root.join(path);
        let _lock = crate::bytecode::acquire_settings_file_lock(&file)?;
        let now = reach(&file, |at| unless_gone(fs::read(at)))?.map(SnapshotEntry::file);
        if now.as_ref() != held {
            return Ok(false);
        }
        crate::system::files::atomic_write_file(&file, bytes)?;
    }
    Ok(true)
}

/// The last sync with the scripts whose files it had and the files lack in its
/// stores, as Studio holds them: one that a push made has no instance in the
/// files' store until a pull. `None` where its stores have them all.
pub(super) fn with_synced_scripts(sides: &SnapshotSides<'_>) -> Result<Option<ProjectSnapshot>> {
    let Some(last) = sides.baseline else {
        return Ok(None);
    };
    let is_gone = |path: &Path| {
        let holds = |side: &ProjectSnapshot| side.entries.contains_key(path);
        is_source_path(path) && holds(last) && !holds(sides.editor) && holds(sides.studio)
    };
    let gone = last.entries.keys().filter(|path| is_gone(path));
    let gone = gone.collect::<Vec<_>>();
    let stores = (last.entries.iter()).filter(|(path, _)| !gone.is_empty() && is_store_path(path));
    let mut prepared = HashMap::new();
    for (store, held) in stores {
        let of_it = std::slice::from_ref(store);
        let mut gone = gone_with_stores(of_it, gone.iter().copied(), &|_| false).peekable();
        let studio = sides.aligned.unwrap_or(sides.studio).entries.get(store);
        let Some(studio) = studio.filter(|_| gone.peek().is_some()) else {
            continue;
        };
        let named = script_paths_by_settings_id(&last.entries, store)?;
        let named = named.values().collect::<HashSet<_>>();
        if gone.all(|path| named.contains(path)) {
            continue;
        }
        let current = settings_document(Some(held))?;
        let mut previous = settings_document(Some(studio))?;
        align_settings_ids_to_reference(&current, &mut previous);
        let change = PreparedEditorSettingsChange { previous, current };
        prepared.insert(store.clone(), change);
    }
    with_kept_scripts(last, &prepared, &is_gone)
}

/// The files with the scripts in their stores that the last sync had, whose
/// files are there still and that a merge has `dropped`: Studio has them
/// elsewhere, or no more. `None` where the stores have them all.
pub(super) fn with_moved_scripts(
    sides: &SnapshotSides<'_>,
    dropped: &HashSet<&PathBuf>,
) -> Result<Option<ProjectSnapshot>> {
    let Some(last) = sides.baseline else {
        return Ok(None);
    };
    let files = sides.editor;
    let is_dropped = |path: &Path| dropped.contains(&path.to_path_buf());
    let mut prepared = HashMap::new();
    for (store, held) in last.entries.iter().filter(|(path, _)| is_store_path(path)) {
        let of_it = std::slice::from_ref(store);
        let mut dropped = gone_with_stores(of_it, dropped.iter().copied(), &|_| false).peekable();
        let now = files.entries.get(store);
        if dropped.peek().is_none() || now.is_none_or(|now| now == held) {
            continue;
        }
        let named = script_paths_by_settings_id(&files.entries, store)?;
        let named = named.values().collect::<HashSet<_>>();
        if dropped.all(|path| named.contains(path)) {
            continue;
        }
        let (previous, current) = (settings_document(Some(held))?, settings_document(now)?);
        let change = PreparedEditorSettingsChange { previous, current };
        prepared.insert(store.clone(), change);
    }
    with_kept_scripts(files, &prepared, &is_dropped)
}

/// Adds the instance `from` has at `row`, below what holds it there or what has
/// the place of that by now: its files stand in the folder of both.
pub(super) fn give_instance(
    store: &mut SettingsBytecode,
    from: &SettingsBytecode,
    row: usize,
    rows: &mut HashMap<String, usize>,
) -> usize {
    let instance = &from.instances[row];
    if let Some(held) = rows.get(&instance.settings_id) {
        return *held;
    }
    let parent = (instance.parent_index).map(|parent| {
        let taken = in_its_place(store, from, parent, rows);
        taken.unwrap_or_else(|| give_instance(store, from, parent, rows))
    });
    let same = |held: &SettingsBytecodeInstance| {
        held.parent_index == parent
            && held.name == instance.name
            && held.class_name == instance.class_name
    };
    let given = store.instances.iter().position(same).unwrap_or_else(|| {
        store.instances.push(SettingsBytecodeInstance {
            parent_index: parent,
            ..instance.clone()
        });
        store.instances.len() - 1
    });
    rows.insert(instance.settings_id.clone(), given);
    given
}

/// The one instance of `store` where `from` has the one at `row`, which it does
/// not hold.
fn in_its_place(
    store: &SettingsBytecode,
    from: &SettingsBytecode,
    row: usize,
    rows: &HashMap<String, usize>,
) -> Option<usize> {
    let instance = &from.instances[row];
    let above = instance.parent_index?;
    if rows.contains_key(&instance.settings_id) {
        return None;
    }
    let parent = (rows.get(&from.instances[above].settings_id).copied())
        .or_else(|| in_its_place(store, from, above, rows))?;
    let only = |side: &SettingsBytecode, parent: usize| {
        let mut named = (side.instances.iter().enumerate())
            .filter(|(_, held)| held.parent_index == Some(parent) && held.name == instance.name);
        let (row, _) = named.next()?;
        named.next().is_none().then_some(row)
    };
    only(from, above)?;
    only(store, parent)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A store without its scripts removes those whose files are gone too.
    #[test]
    fn a_store_from_before_its_scripts_keeps_those_that_have_files() -> Result<()> {
        const STORE: &str = "src/ReplicatedStorage/__roblox_sync_settings.renium";
        const NESTED: &str = "src/ReplicatedStorage/Folder/Nested.luau";
        const PLAIN: &str = "src/ReplicatedStorage/Plain.luau";
        let root = crate::tests::support::project_dir("kept-scripts");
        let _cleanup = OnDrop::new(|| _ = fs::remove_dir_all(&root));
        let file = root.join("renium.project.jsonc");
        let _selection = crate::app::context::select_automation_for_thread(None, file, None);
        let project = |rows: &[&str], files: &[&str]| -> Result<ProjectSnapshot> {
            let instance = |(id, class, parent): (&str, &str, Option<usize>)| {
                SettingsBytecodeInstance::new(id.into(), id.into(), class.into(), parent)
            };
            let all = [
                ("ReplicatedStorage", "ReplicatedStorage", None),
                ("Folder", "Folder", Some(0)),
                ("Nested", "ModuleScript", Some(1)),
                ("Plain", "ModuleScript", Some(0)),
            ];
            let store = encode_settings_bytecode(&SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances: (all.into_iter())
                    .filter(|(id, ..)| rows.contains(id))
                    .map(instance)
                    .collect(),
            })?;
            let mut entries = PathMap::from([(STORE.into(), SnapshotEntry::file(store))]);
            for file in files {
                entries.insert(file.into(), SnapshotEntry::file(b"return 1"));
            }
            Ok(ProjectSnapshot { entries })
        };
        let rows = ["ReplicatedStorage", "Folder", "Nested", "Plain"];
        let synced = project(&rows, &[NESTED, PLAIN])?;
        let cases = [
            (&rows[..1], &[NESTED, PLAIN][..], &[][..]),
            (&rows[..2], &[NESTED, PLAIN], &[]),
            (&rows[..3], &[NESTED, PLAIN], &[]),
            (&rows[..1], &[PLAIN], &[NESTED, STORE]),
            (&rows[..1], &[NESTED], &[PLAIN, STORE]),
            (&rows[..1], &[], &[NESTED, PLAIN, STORE]),
        ];
        // A push made them, and no pull gave their instances to the store.
        for ((held, files, removed), pulled) in
            (cases.into_iter()).flat_map(|case| [(case, true), (case, false)])
        {
            let editor = project(held, files)?;
            let last = match pulled {
                true => synced.clone(),
                false => project(held, &[NESTED, PLAIN])?,
            };
            let (merged, conflicts, changes) = merge_snapshots_with_changes(
                Some(&last),
                &editor,
                &synced,
                ConflictPreference::None,
                None,
            )?;
            assert!(conflicts.is_empty(), "{held:?} {files:?}");
            let kept = |file: &&str| merged.entries.contains_key(Path::new(file));
            assert_eq!(
                [NESTED, PLAIN].into_iter().filter(kept).collect::<Vec<_>>(),
                files,
                "{held:?} {pulled}"
            );
            let mut sent = changes.studio.into_iter().collect::<Vec<_>>();
            sent.sort_by_key(|path| (path == Path::new(STORE), path.clone()));
            let removed = removed.iter().map(PathBuf::from).collect::<Vec<_>>();
            assert_eq!(sent, removed, "{held:?} {files:?} {pulled}");
        }
        Ok(())
    }
}
