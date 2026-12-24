//! What the files and Studio both hold after a sync of a part: a command's
//! edit that Studio took, or a pull into files with work of their own.

use super::file_edits::held_at_last_sync;
use super::history::{KeptPieces, Sides, SyncHistory, committed_entries, entry_id, held};
use super::replacement::rows_read;
use super::unlike_rows::{instances_apart, instances_at, rows_changed};
use super::*;
use crate::app::context;
use crate::bytecode::edit::{bytecode_service_name, collect_settings_subtree_preorder};
use crate::editor::sync::{send_as_new, widen_target_ids_to_subtrees};
use crate::editor::types::{EditedValues, EditorPropertyFilter};
use crate::project::storage;
use crate::project::version_control::{
    VcConflictKind, VcMergeConflict, VcResolve, merge_settings_documents_resolving,
    merge_stores_by_rows,
};
use crate::settings::instance::remove_instances_at_indices;
use crate::settings::tree::settings_children_by_parent;
use crate::snapshot::export::{SettledFiles, is_store_path};
use crate::system::files::{read_file_if_present, sha256_hex};

/// What a running command changed in the project's files, for the request that
/// has Studio take it: all of its history entry, and of the stores that a
/// `later` request of the command sends only where their instances stand.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct SentEdit {
    entry: String,
    later: Vec<PathBuf>,
}

impl SentEdit {
    /// The changes of this thread's command in the project of `store`.
    pub(crate) fn of(store: &Path, later: &[&Path]) -> Option<Self> {
        let (root, ..) = storage::project_of(store)?;
        let entry = entry_id(&context::running_entry(&root)?);
        let later = later.iter().filter_map(|store| storage::project_of(store));
        Some(Self {
            entry,
            later: later.map(|(_, _, store)| store).collect(),
        })
    }
}

/// What a push sends of the instances of a store.
struct SentRows(HashMap<String, SentRow>);

#[derive(Default)]
struct SentRow {
    /// As a store names them, an attribute with `@` before its name.
    names: BTreeSet<String>,
    every_attribute: bool,
}

impl SentRows {
    /// Of the store `after`, where the last sync has the instances `known`.
    fn of(
        push: &PushEditorChangesArgs,
        (service, after, structure): (&str, &[u8], &SettingsBytecode),
        known: &HashSet<String>,
    ) -> Result<Self> {
        let mut push = push.clone();
        let edited = push.edited_values.iter().flat_map(|edit| &edit.ids);
        let new = edited.filter(|id| !known.contains(*id)).cloned();
        let new = new.collect::<Vec<_>>();
        send_as_new(&mut push, &new);
        let mut filter = EditorPropertyFilter::from_args(&push)?;
        let documents = HashMap::from([(service.to_string(), Some(Arc::new(structure.clone())))]);
        widen_target_ids_to_subtrees(&mut filter, &documents, &push);
        let edited = EditedValues::names_by_id(&push.edited_values);
        let every_attribute = filter.property_names.is_empty();
        let rows = (structure.instances.iter().enumerate())
            .filter(|(_, row)| filter.includes_instance_in(service, &row.settings_id))
            .map(|(row, _)| row)
            .collect::<Vec<_>>();
        let sent = instances_at(after, structure, &rows)?
            .into_iter()
            .map(|row| {
                if let Some(names) = edited.get(row.settings_id.as_str()) {
                    let sent = SentRow {
                        names: (*names).clone(),
                        every_attribute: false,
                    };
                    return (row.settings_id, sent);
                }
                let names = row.properties.into_iter().map(|(name, _)| name);
                let sent = SentRow {
                    names: names
                        .filter(|name| filter.includes_property(name))
                        .collect(),
                    every_attribute,
                };
                (row.settings_id, sent)
            });
        Ok(Self(sent.collect()))
    }

    /// `store` without the values sent. An instance sent that the last sync
    /// lacks gets a value none has, so that it counts as changed.
    fn taken_from(&self, store: &[u8], known: &HashSet<String>) -> Result<Vec<u8>> {
        let instances = SettingsBytecode::decode_structure(store)?.instances;
        let rows = (instances.iter().enumerate())
            .filter(|(_, row)| self.0.contains_key(&row.settings_id))
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        if rows.is_empty() {
            return Ok(store.to_vec());
        }
        rows_changed(store, &rows, |document| {
            for row in &rows {
                let instance = &mut document.instances[*row];
                let sent = &self.0[&instance.settings_id];
                for name in &sent.names {
                    match name.strip_prefix('@') {
                        Some(name) => _ = instance.attributes.remove(name),
                        None => _ = instance.properties.remove(name),
                    }
                }
                if sent.every_attribute {
                    instance.attributes.clear();
                }
                if !known.contains(&instance.settings_id) {
                    instance.properties.insert(String::new(), json!(true));
                }
            }
            Ok(())
        })
    }
}

/// A command's change of a store on top of the last sync's: what both sides
/// did to a value ends as the command left it, and an instance the last sync
/// lacks is new only where it was sent.
struct Sent<'a> {
    unsent: &'a HashSet<String>,
}

impl VcResolve for Sent<'_> {
    fn resolve(&mut self, conflict: &VcMergeConflict) -> Option<bool> {
        let kept = conflict.kind != VcConflictKind::Removal
            || !self.unsent.contains(&conflict.settings_id);
        conflict.decidable.then_some(kept)
    }
}

/// The versions of a store that say what both sides hold of it once Studio
/// took a command: `None` where there is no store.
struct Versions {
    /// What both held.
    base: Option<Vec<u8>>,
    /// The files before the command where they held more than that.
    before: Option<Vec<u8>>,
    after: Option<Vec<u8>>,
    /// Whether the file holds what both do.
    on_disk: bool,
    /// Whether a script may have its file at another path since.
    moves_scripts: bool,
}

/// What a push sends: its arguments, the files it names, and of those the
/// stores it sends a part of.
pub(crate) type SentPush<'a> = (&'a PushEditorChangesArgs, &'a [PathBuf], &'a [PathBuf]);

/// What both sides hold once Studio took `edit`, or of it what a `push` sent.
/// Work in the same files that no command sent stays the files' own.
pub(crate) fn settled_by_edit(
    files: &SyncedFiles,
    root: &Path,
    edit: Option<&SentEdit>,
    push: Option<SentPush<'_>>,
) -> Result<SettledFiles> {
    let entry = edit
        .map(|edit| SyncHistory::of_id(root, &edit.entry))
        .transpose()?;
    let changed = || entry.iter().flat_map(SyncHistory::changed);
    let mut stores = changed()
        .filter(|(path, _)| is_store_path(path))
        .map(|(path, sides)| (path, Some(sides)))
        .collect::<BTreeMap<_, _>>();
    if let Some((_, _, sent)) = push {
        stores.retain(|path, _| sent.contains(path));
        for path in sent {
            stores.entry(path).or_insert(None);
        }
    }
    let mut versions = Vec::new();
    for (path, sides) in stores {
        versions.extend(versions_of(files, root, path, sides)?.map(|store| (path, store)));
    }
    if let (Some(edit), None) = (edit, push) {
        as_moved_alone(&mut versions, &edit.later)?;
    }
    as_studio_moved(&mut versions)?;
    let moves_scripts =
        changed().any(|(path, sides)| !is_store_path(path) && sides.contains(&None));
    let mut settled = SettledFiles::new();
    let mut moving = MovedScripts::new();
    for (path, store) in versions {
        let moves_scripts = moves_scripts || store.moves_scripts;
        let file = store.on_disk.then(|| root.join(path));
        let base = store.base.clone().filter(|_| moves_scripts);
        let Some(both) = settled_store(path, store, push.map(|(push, ..)| push))? else {
            continue;
        };
        let digest = both.as_deref();
        let digest = digest.map(|both| files.keep_store(both, file.as_deref()));
        settled.insert(path.clone(), digest.transpose()?);
        if moves_scripts {
            moving.insert(path, [base, both]);
        }
    }
    let sent = push.map_or(&[][..], |(_, sent, _)| sent);
    for script in sent.iter().filter(|path| !is_store_path(path)) {
        if files.hashes.contains_key(script) {
            continue;
        }
        let stores = files.hashes.keys().filter(|path| is_store_path(path));
        let store = stores
            .map(|store| (store, storage::source_directory(&root.join(store))))
            .filter(|(_, folder)| root.join(script).starts_with(folder))
            .max_by_key(|(_, folder)| folder.components().count());
        if let Some((store, _)) = store {
            let held = || files.store(store);
            moving.entry(store).or_insert_with(|| [held(), held()]);
        }
    }
    settle_scripts(files, root, (moving, sent), &mut settled)?;
    Ok(settled)
}

/// The stores whose scripts may have moved, as both sides held them and as
/// they do now.
type MovedScripts<'a> = BTreeMap<&'a PathBuf, [Option<Vec<u8>>; 2]>;

/// Puts each script of the stores `moving` where its store has it now, with
/// the text it was `sent` with or the one it had.
fn settle_scripts(
    files: &SyncedFiles,
    root: &Path,
    (moving, sent): (MovedScripts<'_>, &[PathBuf]),
    settled: &mut SettledFiles,
) -> Result<()> {
    let scripts = |path: &PathBuf, store: Option<Vec<u8>>| {
        let store = store.map(|store| (path.clone(), SnapshotEntry::File(store)));
        script_paths_by_settings_id(&store.into_iter().collect(), path)
    };
    let mut was = HashMap::new();
    let mut is = Vec::new();
    for (path, [before, both]) in moving {
        was.extend(scripts(path, before)?);
        let now = scripts(path, read_file_if_present(&root.join(path))?)?;
        let sent = now.values().filter(|script| sent.contains(script));
        settled.extend(sent.map(|script| (script.clone(), None)));
        is.push((scripts(path, both)?, now));
    }
    settled.extend(was.values().map(|script| (script.clone(), None)));
    for (is, now) in is {
        for (id, script) in is {
            let held = was.get(&id).and_then(|script| files.hashes.get(script));
            let file = (now.get(&id)).filter(|file| held.is_none() || sent.contains(file));
            let text = file.map(|file| read_file_if_present(&root.join(file)));
            let text = text.transpose()?.flatten().map(|text| sha256_hex(&text));
            settled.insert(script, text.or(held.cloned()));
        }
    }
    Ok(())
}

/// The versions of the store at `path`, which the command changed from the
/// first of `sides` to the second, or sent as it stands. `None` where both
/// sides hold it as they did, or that cannot be told.
fn versions_of(
    files: &SyncedFiles,
    root: &Path,
    path: &Path,
    sides: Option<&Sides>,
) -> Result<Option<Versions>> {
    let base = files.store(path);
    let Some(now) = read_file_if_present(&root.join(path))? else {
        return Ok(Some(Versions {
            base,
            before: None,
            after: None,
            on_disk: false,
            moves_scripts: true,
        }));
    };
    let now_held = held(&now).0;
    let (before, after) = match sides {
        Some([before, Some(after)]) => (before.as_ref(), after),
        _ => (Some(&now_held), &now_held),
    };
    let Some(base) = base else {
        let is_new = before.is_none() && !files.hashes.contains_key(path);
        return Ok(is_new.then_some(Versions {
            base: None,
            before: None,
            after: Some(now),
            on_disk: true,
            moves_scripts: true,
        }));
    };
    let base_held = held(&base).0;
    if base_held == *after {
        return Ok(None);
    }
    let worked_on = before != Some(&base_held);
    let on_disk = *after == now_held && !worked_on;
    let entries = if *after == now_held && (on_disk || before == Some(&now_held)) {
        Vec::new()
    } else {
        committed_entries(root)?
    };
    let pieces = KeptPieces::of(&entries);
    let whole = |held: &_| match held {
        held if *held == now_held => Some(now.clone()),
        held => pieces.whole(held, Some(&now)),
    };
    let (after, before) = (whole(after), before.filter(|_| worked_on).map(whole));
    Ok(after
        .filter(|_| before != Some(None) && (before.is_some() || !worked_on))
        .map(|after| Versions {
            base: Some(base),
            before: before.flatten(),
            after: Some(after),
            on_disk,
            moves_scripts: worked_on,
        }))
}

fn parents_first(store: &SettingsBytecode) -> impl Iterator<Item = &SettingsBytecodeInstance> {
    let children = settings_children_by_parent(store);
    let mut rows = Vec::new();
    let mut instances = store.instances.iter();
    if let Some(root) = instances.position(|instance| instance.parent_index.is_none()) {
        collect_settings_subtree_preorder(&children, root, &mut rows);
    }
    rows.into_iter().map(|row| &store.instances[row])
}

/// A store with the row of each instance.
#[derive(Default)]
struct Rows {
    document: SettingsBytecode,
    at: HashMap<String, usize>,
}

impl Rows {
    fn of(document: SettingsBytecode) -> Self {
        let rows = document.instances.iter().enumerate();
        let at = rows.map(|(row, instance)| (instance.settings_id.clone(), row));
        Self {
            at: at.collect(),
            document,
        }
    }

    fn get(&self, id: &str) -> Option<&SettingsBytecodeInstance> {
        self.at.get(id).map(|row| &self.document.instances[*row])
    }

    fn parent(&self, id: &str) -> Option<&String> {
        let parent = self.get(id)?.parent_index?;
        Some(&self.document.instances[parent].settings_id)
    }

    fn add(&mut self, mut instance: SettingsBytecodeInstance, parent: &str) {
        let id = instance.settings_id.clone();
        instance.parent_index = self.at.get(parent).copied();
        self.at.insert(id, self.document.instances.len());
        self.document.instances.push(instance);
    }
}

/// Leaves in the stores `later` only what a command did to where instances
/// stand and to their names: the values it gave, and the instances it made but
/// for those it put others below, are still to be sent.
fn as_moved_alone(stores: &mut [(&PathBuf, Versions)], later: &[PathBuf]) -> Result<()> {
    if !stores.iter().any(|(path, _)| later.contains(path)) {
        return Ok(());
    }
    let stood = (stores.iter())
        .filter_map(|(_, store)| store.before.clone().or_else(|| store.base.clone()))
        .map(|store| Ok((SettingsBytecode::decode_structure(&store)?, store)))
        .collect::<Result<Vec<_>>>()?;
    for (path, store) in stores {
        let Some(after) = store.after.take_if(|_| later.contains(path)) else {
            continue;
        };
        let before = store.before.as_ref().or(store.base.as_ref());
        let before = before.map(|store| SnapshotEntry::File(store.clone()));
        let structure = SettingsBytecode::decode_structure(&after)?;
        let [_, apart] = instances_apart(before.as_ref(), &SnapshotEntry::File(after.clone()))?;
        let apart = apart.into_iter().map(|instance| instance.settings_id);
        let apart = apart.collect::<HashSet<_>>();
        let rows_of = |store: &SettingsBytecode| {
            let rows = store.instances.iter().enumerate();
            let rows = rows.filter(|(_, instance)| apart.contains(&instance.settings_id));
            rows.map(|(row, _)| row).collect::<Vec<_>>()
        };
        let mut was = HashMap::new();
        for (structure, store) in &stood {
            let rows = rows_of(structure);
            let held = instances_at(store, structure, &rows)?;
            let mut held = rows_read(structure.clone(), &rows, held, false)?.instances;
            was.extend(rows.into_iter().map(|row| {
                let instance = &mut held[row];
                let values = [&mut instance.properties, &mut instance.attributes];
                (instance.settings_id.clone(), values.map(std::mem::take))
            }));
        }
        let mut rows = rows_of(&structure);
        let is_new = |row: &usize| !was.contains_key(&structure.instances[*row].settings_id);
        let made = rows.iter().copied().filter(is_new).collect::<HashSet<_>>();
        let mut unsent = made.clone();
        for row in (0..structure.instances.len()).filter(|row| !made.contains(row)) {
            let mut above = structure.instances[row].parent_index;
            while let Some(row) = above.filter(|row| unsent.remove(row)) {
                above = structure.instances[row].parent_index;
            }
        }
        rows.retain(|row| !unsent.contains(row));
        store.on_disk = false;
        store.after = Some(rows_changed(&after, &rows, |document| {
            for row in &rows {
                let instance = &mut document.instances[*row];
                let held = was.remove(&instance.settings_id).unwrap_or_default();
                [instance.properties, instance.attributes] = held;
            }
            if unsent.is_empty() {
                return Ok(());
            }
            let unsent = unsent.into_iter().collect::<Vec<_>>();
            remove_instances_at_indices(document, &unsent, true).map(drop)
        })?);
    }
    Ok(())
}

/// Has the stores hold what a command moved from one to another as Studio
/// moved it: without work the files alone did on it.
fn as_studio_moved(stores: &mut [(&PathBuf, Versions)]) -> Result<()> {
    let structure = |store: &Option<Vec<u8>>| {
        let store = store.as_deref().map(SettingsBytecode::decode_structure);
        store.transpose().map(|store| store.map(Rows::of))
    };
    let whole = |store: &Option<Vec<u8>>| {
        let store = store.as_deref().map(decode_settings_bytecode);
        store.transpose().map(|store| {
            store.map(|mut store| {
                stabilize_settings_reference_ids(&mut store);
                Rows::of(store)
            })
        })
    };
    for from in 0..stores.len() {
        let [before, after] = [&stores[from].1.before, &stores[from].1.after];
        let Some(before) = structure(before)?.filter(|_| stores.len() > 1) else {
            continue;
        };
        let left = structure(after)?.unwrap_or_default();
        for to in (0..stores.len()).filter(|to| *to != from) {
            let after = structure(&stores[to].1.after)?.unwrap_or_default();
            let moved = |id: &String| before.at.contains_key(id) && !left.at.contains_key(id);
            let here = after.at.into_keys().filter(moved).collect::<HashSet<_>>();
            if here.is_empty() {
                continue;
            }
            let [base, files] = [&stores[from].1.base, &stores[from].1.before].map(whole);
            let (Some(base), Some(files), Some(after)) =
                (base?, files?, whole(&stores[to].1.after)?)
            else {
                continue;
            };
            let (after, went) = with_moved(&base, [&files, &left], &after, &here)?;
            let store = &mut stores[to].1;
            let files = store.before.take().map(|files| without(files, &went));
            store.before = files.transpose()?;
            store.after = Some(encode_settings_bytecode(&after)?);
            store.on_disk = false;
            store.moves_scripts = true;
        }
    }
    Ok(())
}

/// The store `after` with the instances that a command moved `here`, and all
/// below them, as `base` had them, but for what the command changed itself:
/// the files' store they were in went from `before` to `left`. Also gives
/// their ids.
fn with_moved(
    base: &Rows,
    [before, left]: [&Rows; 2],
    after: &Rows,
    here: &HashSet<String>,
) -> Result<(SettingsBytecode, HashSet<String>)> {
    let mut goes = Vec::new();
    let mut places = HashMap::new();
    for both in parents_first(&base.document) {
        let id = &both.settings_id;
        let top = after.parent(id).filter(|_| here.contains(id));
        let place = top.filter(|parent| !here.contains(*parent)).or_else(|| {
            let parent = base.parent(id).filter(|id| places.contains_key(*id))?;
            let stood = before.parent(id) == Some(parent);
            let stays = !stood || here.contains(id) || left.parent(id) == Some(parent);
            stays.then_some(parent)
        });
        let Some(parent) = place else { continue };
        let mut both = both.clone();
        if let (Some(files), Some(now)) = (before.get(id), after.get(id)) {
            if files.name != now.name {
                both.name.clone_from(&now.name);
            }
            take_changes(&mut both.properties, &files.properties, &now.properties);
            take_changes(&mut both.attributes, &files.attributes, &now.attributes);
        }
        places.insert(id, parent);
        goes.push(both);
    }
    let mut store = after.document.clone();
    let rows = here.iter().chain(places.keys().copied());
    let rows = rows.filter_map(|id| after.at.get(id).copied());
    remove_instances_at_indices(&mut store, &rows.collect::<Vec<_>>(), true)?;
    let mut store = Rows::of(store);
    let went = places.keys().map(|id| (*id).clone()).collect();
    for both in goes {
        let parent = places[&both.settings_id];
        store.add(both, parent);
    }
    Ok((store.document, went))
}

/// Gives `values` what differs between `before` and `after`.
fn take_changes(
    values: &mut Map<String, Value>,
    before: &Map<String, Value>,
    after: &Map<String, Value>,
) {
    for name in before.keys().chain(after.keys()) {
        if before.get(name) == after.get(name) {
            continue;
        }
        match after.get(name) {
            Some(value) => _ = values.insert(name.clone(), value.clone()),
            None => _ = values.remove(name),
        }
    }
}

/// The store at `path` as both sides hold it, or the inner `None` for no
/// store. `None` where its versions do not go together.
fn settled_store(
    path: &Path,
    store: Versions,
    push: Option<&PushEditorChangesArgs>,
) -> Result<Option<Option<Vec<u8>>>> {
    let Versions {
        base: Some(base),
        before: Some(before),
        after: Some(after),
        ..
    } = store
    else {
        return Ok(Some(store.after));
    };
    let ids = |store: &SettingsBytecode| {
        let ids = store.instances.iter().map(|row| row.settings_id.clone());
        ids.collect::<HashSet<_>>()
    };
    let base_rows = SettingsBytecode::decode_structure(&base)?;
    let known = ids(&base_rows);
    let [before, after] = removed_as_below(&base_rows, before, after)?;
    let after_rows = SettingsBytecode::decode_structure(&after)?;
    let mut unsent = ids(&after_rows);
    unsent.retain(|id| !known.contains(id));
    let both = if let Some(push) = push {
        let service = bytecode_service_name(&after_rows, path, "");
        let sent = SentRows::of(push, (&service, &after, &after_rows), &known)?;
        unsent.retain(|id| !sent.0.contains_key(id));
        let base = sent.taken_from(&base, &known)?;
        let before = sent.taken_from(&before, &known)?;
        with_change(&base, &before, &after, &unsent)?
    } else {
        with_change(&base, &before, &after, &unsent)?
    };
    Ok(both.map(Some))
}

/// The stores `before` and `after` with the removals of the command as they
/// fell in Studio, which had `base`: what stood below an instance there went
/// with it, and nothing else did, wherever the files alone had moved it to.
fn removed_as_below(
    base: &SettingsBytecode,
    before: Vec<u8>,
    after: Vec<u8>,
) -> Result<[Vec<u8>; 2]> {
    let rows = [&before, &after].map(|store| SettingsBytecode::decode_structure(store));
    let [then, now] = rows;
    let (then, now) = (then?, now?);
    let parent = |store: &SettingsBytecode, row: &SettingsBytecodeInstance| {
        let parent = row.parent_index?;
        Some(store.instances[parent].settings_id.clone())
    };
    let [then, now] = [&then, &now].map(|store| {
        let rows = store.instances.iter();
        rows.map(|row| (row.settings_id.clone(), parent(store, row)))
            .collect::<HashMap<_, _>>()
    });
    let removed = |id: &String| then.contains_key(id) && !now.contains_key(id);
    let mut lost = HashSet::new();
    let mut stays = HashSet::new();
    for row in parents_first(base) {
        let id = &row.settings_id;
        let itself = removed(id) && !then[id].as_ref().is_some_and(&removed);
        let below = parent(base, row).is_some_and(|parent| lost.contains(&parent));
        if itself || below && (removed(id) || then.get(id) == now.get(id)) {
            lost.insert(id.clone());
        } else if removed(id) {
            stays.insert(id.clone());
        }
    }
    Ok([without(before, &stays)?, without(after, &lost)?])
}

fn without(store: Vec<u8>, ids: &HashSet<String>) -> Result<Vec<u8>> {
    if ids.is_empty() {
        return Ok(store);
    }
    let structure = SettingsBytecode::decode_structure(&store)?;
    let rows = structure.instances.iter().enumerate();
    let rows = rows.filter(|(_, row)| ids.contains(&row.settings_id));
    let rows = rows.map(|(row, _)| row).collect::<Vec<_>>();
    if rows.is_empty() {
        return Ok(store);
    }
    rows_changed(&store, &[], |document| {
        remove_instances_at_indices(document, &rows, true).map(drop)
    })
}

/// The store `base` with what differs between `before` and `after` as `after`
/// has it, without the instances `unsent` where it lacks them. `None` where
/// the three do not go together.
fn with_change(
    base: &[u8],
    before: &[u8],
    after: &[u8],
    unsent: &HashSet<String>,
) -> Result<Option<Vec<u8>>> {
    let mut sent = Sent { unsent };
    let by_rows = merge_stores_by_rows(before, after, base, &mut sent);
    if let Some((store, _, conflicts)) = by_rows.ok().flatten() {
        return Ok(conflicts.is_empty().then_some(store));
    }
    let [before, after, base] = [before, after, base].map(decode_settings_bytecode);
    let (store, conflicts) =
        merge_settings_documents_resolving(&before?, &after?, &base?, &mut sent);
    match conflicts.is_empty() {
        true => encode_settings_bytecode(&store).map(Some),
        false => Ok(None),
    }
}

/// A service as a pull leaves it where the files and Studio both changed it.
pub(crate) struct PulledService {
    /// The files: Studio's changes with the files' own over them.
    pub(crate) files: ProjectSnapshot,
    /// What both sides hold, where that is not what Studio holds.
    pub(crate) settled: SettledFiles,
    /// The files that hold work Studio does not have.
    pub(crate) own: Vec<PathBuf>,
    /// The files both sides changed in one place, which kept their own there.
    pub(crate) conflicts: Vec<PathBuf>,
}

/// Merges the `project` files and what Studio holds of a service, its `store`
/// and all else under `scope`, from the last sync. `None` where no side can be kept without the other.
pub(crate) fn pulled_service(
    last_sync: &SyncedFiles,
    (store, scope): (&Path, &ScopeSet),
    (project, studio): (&ProjectSnapshot, &ProjectSnapshot),
) -> Result<Option<PulledService>> {
    let Some(baseline) = last_sync_of(last_sync, scope, [project, studio]) else {
        return Ok(None);
    };
    let merge = |preference: ConflictPreference| {
        merge_snapshots_with_changes(Some(&baseline), project, studio, preference, None)
    };
    let (mut files, conflicts, mut changes) = merge(ConflictPreference::None)?;
    if !conflicts.is_empty() {
        let open;
        (files, open, changes) = merge(ConflictPreference::Editor)?;
        if !open.is_empty() {
            return Ok(None);
        }
    }
    let kept = (project.entries.iter()).filter(|(path, _)| !changes.editor.contains(*path));
    let kept = kept.map(|(path, entry)| (path.clone(), entry.clone()));
    files.entries.extend(kept);
    let conflicts = (conflicts.into_iter())
        .map(|conflict| PathBuf::from(conflict.path))
        .collect::<BTreeSet<_>>();
    let mut settled = SettledFiles::new();
    for path in &conflicts {
        let both = if path != store {
            last_sync.hashes.get(path).cloned()
        } else if let [
            Some(SnapshotEntry::File(base)),
            Some(SnapshotEntry::File(studio)),
            Some(SnapshotEntry::File(files)),
        ] = [&baseline, studio, &files].map(|side| side.entries.get(path))
            && let Some(unlike) = with_change(base, studio, files, &HashSet::new())?
            && let Some(both) = with_change(base, &unlike, files, &HashSet::new())?
        {
            Some(last_sync.keep_store(&both, None)?)
        } else {
            return Ok(None);
        };
        settled.insert(path.clone(), both);
    }
    let own = (changes.studio.into_iter())
        .filter(|path| !matches!(files.entries.get(path), Some(SnapshotEntry::Directory)))
        .collect();
    Ok(Some(PulledService {
        files,
        settled,
        own,
        conflicts: conflicts.into_iter().collect(),
    }))
}

/// What the last sync left under `scope`, which `sides` have changed. `None`
/// where a store it left is lost.
pub(super) fn last_sync_of(
    last_sync: &SyncedFiles,
    scope: &ScopeSet,
    sides: [&ProjectSnapshot; 2],
) -> Option<ProjectSnapshot> {
    let mut left = ProjectSnapshot::default();
    let mut lost = Vec::new();
    let synced = last_sync.hashes.keys().filter(|path| scope.contains(path));
    let paths = sides.iter().flat_map(|side| side.entries.keys());
    for path in paths.chain(synced).collect::<BTreeSet<_>>() {
        let held = sides
            .iter()
            .map(|side| side.entries.get(path))
            .find(|entry| entry.is_some() && held_at_last_sync(last_sync, path, *entry));
        let entry = match (held, last_sync.hashes.get(path)) {
            (Some(entry), _) => entry.cloned(),
            (None, None) => None,
            (None, Some(_)) if is_store_path(path) => {
                Some(SnapshotEntry::File(last_sync.store(path)?))
            }
            (None, Some(digest)) => {
                lost.push((path, digest));
                None
            }
        };
        left.entries
            .extend(entry.map(|entry| (path.clone(), entry)));
    }
    if lost.is_empty() {
        return Some(left);
    }
    // A script either side moved has its text there.
    let texts = sides.iter().flat_map(|side| &side.entries);
    let texts = texts
        .filter(|(path, _)| is_source_path(path))
        .filter_map(|(_, entry)| match entry {
            SnapshotEntry::File(text) => Some((sha256_hex(text), entry)),
            _ => None,
        })
        .collect::<HashMap<_, _>>();
    left.entries.extend(lost.into_iter().map(|(path, digest)| {
        let text = texts.get(digest).map(|entry| (*entry).clone());
        (path.clone(), text.unwrap_or_else(|| lost_text(digest)))
    }));
    Some(left)
}

/// The text of a script the last sync left, where no copy of it is kept:
/// neither side's, and none a line can be merged against.
fn lost_text(digest: &str) -> SnapshotEntry {
    SnapshotEntry::File([&[0xff], digest.as_bytes()].concat())
}
