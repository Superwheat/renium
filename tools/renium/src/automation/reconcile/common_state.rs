//! What the files and Studio both hold after a sync of a part: a command's
//! edit that Studio took, or a pull into files with work of their own.

use super::file_edits::{is_lost_text, last_sync_of};
use super::history::{
    Held, KeptPieces, OwnOfStore, Sides, SyncHistory, before_taken_out, committed_entries,
    entry_id, held,
};
use super::lost_files::LostFiles;
use super::lost_stores::stands_for_script;
use super::open_place::OPENED_ID;
use super::replacement::rows_as_whole;
use super::unlike_rows::{instances_apart, instances_at, store_changed, with_ids, with_values_at};
use super::*;
use crate::app::context;
use crate::bytecode::edit::{
    bytecode_service_name, collect_settings_subtree_preorder, instance_path_parts_key,
};
use crate::bytecode::references::{
    PlacedStores, follow_edited_references, materialize_referrers, set_reference_target,
};
use crate::bytecode::store_index::StoreIndex;
use crate::editor::diff::editor_target_indices;
use crate::editor::document::restore_script;
use crate::editor::paths::selected_editor_source_paths;
use crate::editor::sync::is_native_property;
use crate::editor::types::{
    EditedValues, EditorPropertyFilter, FoundValues, ReplacedFiles, SentParts, StoreWrite,
};
use crate::project::storage::{self, store_service_name};
use crate::project::structural::{
    MovedReference, NamedById, is_to_moved, moved_references_between_documents,
    rewrite_moved_references,
};
use crate::project::version_control::rows_apart;
use crate::rbx::encode::{
    other_content_uri_name, rbx_logical_property_name, states_other_content_uri,
};
use crate::settings::bytecode::blocks::bulk_diff::changed_along;
use crate::settings::bytecode::blocks::{
    SoughtStrings, decode_rows_with_structure, rows_led_out, same_structure_frame, values_unlike,
};
use crate::settings::bytecode::property_edit::decode_for_property_edit;
use crate::settings::bytecode::{
    for_each_reference, holds_any_string_set, reference_leads_out_of, visit_reference_objects_mut,
};
use crate::settings::equivalence::{
    capture_may_omit, is_engine_managed_attribute, reconciliation_property_is_unknown_when_absent,
    reconciliation_property_values_equal, reconciliation_values_equal,
};
use crate::settings::instance::{put_behind_parents, remove_instances_at_indices, rows_by_id};
use crate::settings::tree::settings_children_by_parent;
use crate::snapshot::export::{SettledFiles, is_store_path, publish_digest};
use crate::system::files::{path_key, read_file_if_present, sanitized_name, sha256_hex};
use ahash::AHashSet;
use std::collections::VecDeque;
use std::collections::btree_map::Entry;
use std::sync::OnceLock;
use std::sync::mpsc::Receiver;
use std::thread::JoinHandle;

/// What a running command changed in the project's files, for the request that
/// has Studio take it: all of its history entry but the stores that a `later`
/// request of the command sends.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct SentEdit {
    pub(super) entry: String,
    later: Vec<PathBuf>,
    /// The instances that script files of other programs gave the stores, took
    /// from them or made another class.
    taken_in: BTreeSet<String>,
    /// Whether Studio lacked some of what the request before was to change:
    /// what it did of the rest is not known.
    #[serde(default)]
    lacking: bool,
    /// Whether what Studio changed in the same places since stays.
    #[serde(default)]
    merged: bool,
    #[serde(skip)]
    stores: EditedStores,
}

/// The stores that a command changed, by their paths, and what the last sync
/// left of them, by its digest, once something read them.
#[derive(Clone, Default)]
struct EditedStores {
    sides: Arc<Mutex<BTreeMap<PathBuf, Arc<EditedStore>>>>,
    last: Arc<Mutex<BTreeMap<String, FileBytes>>>,
}

impl std::fmt::Debug for EditedStores {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EditedStores")
    }
}

/// A store from before a command and after it, and what `edited_between` finds.
struct EditedStore {
    sides: [Arc<Store>; 2],
    edited: OnceLock<Option<AHashSet<String>>>,
}

impl EditedStore {
    /// Never from a job of the thread pool: a pool thread that helps to find
    /// them would take that job and wait for itself.
    fn edited(&self) -> Result<&AHashSet<String>> {
        let edited = || edited_between(self.sides.each_ref()).ok();
        let edited = self.edited.get_or_init(edited).as_ref();
        edited.context("What the command changed in a store cannot be read")
    }

    /// Those instances and what holds them in one of the two, where each has
    /// them.
    fn edited_rows(&self) -> Result<[Rows; 2]> {
        let edited = self.edited()?;
        let [then, now] = self.sides.each_ref().map(|store| store.document());
        let [mut then, mut now] = [then?, now?].map(|document| Rows::named(document, edited));
        then.find(now.at.keys());
        now.find(then.at.keys());
        Ok([then, now])
    }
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
            taken_in: context::taken_in(),
            lacking: false,
            merged: false,
            stores: EditedStores::default(),
        })
    }

    /// The store at `path` from before the command and after it, where `kept`
    /// has both.
    fn edited_store(
        &self,
        root: &Path,
        kept: &KeptPieces<'_>,
        (path, sides): (&PathBuf, &Sides),
    ) -> Result<Option<Arc<EditedStore>>> {
        let mut stores = self.stores.sides.lock_recover();
        if let Some(store) = stores.get(path) {
            return Ok(Some(Arc::clone(store)));
        }
        let now = read_file_if_present(&root.join(path))?;
        let whole = |held: &Option<Held>| kept.whole(held.as_ref()?, now.as_deref());
        let [Some(before), Some(after)] = sides.each_ref().map(whole) else {
            return Ok(None);
        };
        let store = Arc::new(EditedStore {
            sides: [before, after].map(Store::of),
            edited: OnceLock::new(),
        });
        stores.insert(path.clone(), Arc::clone(&store));
        Ok(Some(store))
    }

    /// The store at `path` as the last sync of `files` left it.
    fn last_store(&self, files: &SyncedFiles, path: &Path) -> Option<FileBytes> {
        let digest = files.digest(path)?;
        let mut last = self.stores.last.lock_recover();
        if let Some(store) = last.get(digest) {
            return Some(store.clone());
        }
        let store = files.kept(path)?;
        last.insert(digest.to_string(), store.clone());
        Some(store)
    }

    /// Begins to read the stores whose instances the command changed, and those
    /// of the last sync of `files`: the request asks about them once it knows
    /// what Studio changed.
    pub(crate) fn read_ahead(&self, root: &Path, files: SyncedFiles) {
        let (edit, root) = (self.clone(), root.to_path_buf());
        std::thread::spawn(move || {
            let entry = [SyncHistory::of_id(&root, &edit.entry)?];
            let kept = KeptPieces::of(&entry);
            for (path, sides) in entry[0].changed().filter(|(path, _)| is_store_path(path)) {
                if let Some(store) = edit.edited_store(&root, &kept, (path, sides))?
                    && !same_structure_frame(&store.sides[0].bytes, &store.sides[1].bytes)
                {
                    std::thread::scope(|threads| {
                        let last = || edit.last_store(&files, path);
                        threads.spawn(move || {
                            last().map(|last| SettingsBytecode::held_structure(&last))
                        });
                        store.edited().map(drop)
                    })?;
                }
            }
            anyhow::Ok(())
        });
    }

    /// The files that the command changed.
    pub(crate) fn files(&self, root: &Path) -> Result<Vec<PathBuf>> {
        let entry = SyncHistory::of_id(root, &self.entry)?;
        Ok(entry.changed().map(|(path, _)| root.join(path)).collect())
    }

    /// Whether another request sends the rest of what the command changed.
    pub(crate) fn goes_in_parts(&self) -> bool {
        !self.later.is_empty()
    }

    /// Notes what the request before answered, which was to rename, move and
    /// remove instances.
    pub(crate) fn follows(&mut self, applied: &Value) {
        let missing = applied["missing"].as_array();
        self.lacking = missing.is_some_and(|missing| !missing.is_empty());
    }

    /// The store at `path` of the project at `root` from before the command,
    /// where the command changed it. An error where it did and the history has
    /// not all of what was there.
    pub(crate) fn before(&self, root: &Path, path: &Path) -> Result<Option<Vec<u8>>> {
        let entry = [SyncHistory::of_id(root, &self.entry)?];
        let mut changed = entry[0].changed();
        let sides = changed.find(|(held, _)| root.join(held) == path);
        let Some((_, [before, _])) = sides else {
            return Ok(None);
        };
        let now = read_file_if_present(path)?;
        let whole = |before| KeptPieces::of(&entry).whole(before, now.as_deref());
        let before = before.as_ref().and_then(whole);
        Ok(Some(before.context(
            "The history does not hold the store from before the command",
        )?))
    }

    /// Whether the edit names or makes one of same-named siblings where Studio
    /// may have them in another order, and only what they hold tells: in a
    /// store that no sync of `files` knows, or as children of what `reordered`
    /// gives. Or that sync sent the edit already, as Live Sync may, and what
    /// has the place of an instance by now is another one.
    pub(crate) fn names_untold(
        &self,
        root: &Path,
        files: &SyncedFiles,
        reordered: impl Fn(&Path) -> Reordered,
    ) -> Result<bool> {
        if self.merged {
            return Ok(false);
        }
        let entry = [SyncHistory::of_id(root, &self.entry)?];
        let kept = KeptPieces::of(&entry);
        for (path, sides) in entry[0].changed().filter(|(path, _)| is_store_path(path)) {
            let last = self.last_store(files, path);
            let last = last.filter(|last| sides[0].as_ref() != Some(&held(last).0));
            let known = files.hashes.contains_key(path);
            let reordered = known.then(|| reordered(path)).flatten();
            let is_in_order = reordered.as_ref().is_some_and(Vec::is_empty);
            if is_in_order && last.is_none() {
                continue;
            }
            let Some(store) = self.edited_store(root, &kept, (path, sides))? else {
                continue;
            };
            let [before, after] = &store.sides;
            let last = last.filter(|_| !same_structure_frame(&before.bytes, &after.bytes));
            if is_in_order && last.is_none() {
                continue;
            }
            let edited = store.edited()?;
            let [then, stands] = &store.edited_rows()?;
            if let Some(last) = last {
                let last = Rows::named(SettingsBytecode::held_structure(&last)?, edited);
                let is_sent = |id: &String| {
                    let place = stands.place(id);
                    then.place(id) != place && last.place(id) == place
                };
                if edited.iter().any(is_sent) {
                    return Ok(true);
                }
            }
            if is_in_order {
                continue;
            }
            let gone = |id: &String| !stands.at.contains_key(id);
            let mut named = Vec::new();
            for id in edited
                .iter()
                .filter(|id| then.place(id) != stands.place(id))
            {
                if !gone(id) || !then.parent(id).is_some_and(gone) {
                    named.extend([Some(id), stands.parent(id)].into_iter().flatten().cloned());
                }
            }
            let service = bytecode_service_name(&stands.document, path, "");
            let (was, values) = rayon::join(
                || before.values_at(&then.at_ids(edited)),
                || after.values_at(&stands.at_ids(edited)),
            );
            let (was, values) = (was?, values?);
            let mut leads_out = false;
            for (id, now) in &values {
                let given = |(name, value): &(&String, &Value)| {
                    let was = was.get(id).and_then(|was| was.properties.get(*name));
                    was != Some(*value)
                };
                for (_, value) in now.properties.iter().filter(given) {
                    for_each_reference(value, &mut |reference| {
                        let target = reference.get("settingsId").and_then(Value::as_str);
                        named.extend(target.map(str::to_owned));
                        leads_out |= reference_leads_out_of(reference, &service)
                            && reference["pathSegments"][0]
                                .as_str()
                                .is_some_and(|service| files.store_of(service).is_none());
                    });
                }
            }
            leads_out &= !known;
            let mut then = then.clone();
            then.find(&named);
            let target = storage::store_target(path).unwrap_or_default();
            let may_be_apart = |parent: &String| {
                reordered.as_ref().is_none_or(|parents| {
                    let below = then.names(parent).into_iter().skip(1);
                    let names = target.iter().map(String::as_str).chain(below);
                    let names = names.collect::<Vec<_>>();
                    parents.iter().any(|parent| *parent == names)
                })
            };
            let named = then.at_ids(&named);
            let made = edited.iter().filter(|id| {
                let parent = stands.parent(id).filter(|_| !then.at.contains_key(*id));
                parent.is_some_and(|parent| then.at.contains_key(parent))
            });
            if leads_out
                || among_namesakes(&then.document, &named, may_be_apart)
                || among_namesakes(&stands.document, &stands.at_ids(made), may_be_apart)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// What to send by its id where the edit is one of instances that the files
    /// moved from another service since the last sync of `files`: Studio would
    /// make those anew for it and keep the ones it has.
    pub(crate) fn moved_from_elsewhere(
        &self,
        root: &Path,
        files: &SyncedFiles,
    ) -> Result<Option<NamesakesNotPlaced>> {
        let entry = [SyncHistory::of_id(root, &self.entry)?];
        let kept = KeptPieces::of(&entry);
        let (mut chosen, mut left_any) = (NamesakesNotPlaced::default(), false);
        for (path, sides) in entry[0].changed().filter(|(path, _)| is_store_path(path)) {
            let last = self.last_store(files, path);
            if last.as_ref().map(|last| held(last).0) == sides[0] {
                continue;
            }
            let Some(read) = self.edited_store(root, &kept, (path, sides))? else {
                continue;
            };
            let store = root.join(path);
            let before = &read.sides[0];
            if (last.as_ref()).is_some_and(|last| same_structure_frame(last, &before.bytes)) {
                continue;
            }
            let edited = read.edited()?;
            let [then, stands] = &read.edited_rows()?;
            let known = then.at.keys().chain(stands.at.keys());
            let known = known.cloned().collect::<AHashSet<_>>();
            let last = last.map(|last| SettingsBytecode::held_structure(&last));
            let last = last.transpose()?.map(|last| Rows::named(last, &known));
            let is_new =
                |id: &&String| (last.as_ref()).is_none_or(|last| !last.at.contains_key(*id));
            let topmost = |id: &String| {
                let side = if then.at.contains_key(id) {
                    then
                } else {
                    stands
                };
                let above = std::iter::successors(Some(id), |id| side.parent(id));
                let moved = above
                    .take_while(is_new)
                    .filter(|id| then.parent(id).is_some());
                moved.last().cloned()
            };
            let came = edited.iter().filter_map(topmost).collect::<BTreeSet<_>>();
            let rows = then.at_ids(&came);
            let rows = decode_rows_with_structure(&before.bytes, &then.document.instances, &rows)?;
            let left = super::push_flow::left_behind(root, &rows, files)?;
            left_any |= !left.ids.is_empty();
            let ids = edited.iter().cloned().chain(came).collect::<Vec<_>>();
            chosen.files.push(store.clone());
            (chosen.files).extend(crate::bytecode::edit::pushed_script_files(
                &store,
                &ids,
                &[],
            )?);
            let service = bytecode_service_name(&stands.document, path, "");
            let ids = ids.iter().map(|id| format!("{service}/{id}"));
            chosen.ids.extend(ids.chain(left.ids));
            chosen.files.extend(left.files);
        }
        Ok(left_any.then_some(chosen))
    }

    /// The edit as one that Studio takes by a merge.
    pub(crate) fn merging(self) -> Self {
        Self {
            merged: true,
            ..self
        }
    }

    /// What the files that the command changed held before it, where Studio
    /// takes the edit by a merge.
    pub(crate) fn merged_from(&self, root: &Path) -> Result<Option<ReplacedFiles>> {
        if !self.merged {
            return Ok(None);
        }
        let entry = [SyncHistory::of_id(root, &self.entry)?];
        let [own, _] = SyncHistory::own_values(root, &self.entry);
        let files = entry[0].changed().map(|(file, [before, _])| {
            let path = root.join(file);
            let Some(before) = before else {
                return Ok((file.clone(), None));
            };
            let now = read_file_if_present(&path)?;
            let before = KeptPieces::of(&entry).whole(before, now.as_deref());
            let before = before.with_context(|| {
                format!("The history does not hold {} from before", path.display())
            })?;
            let own = own.get(file).map(|own| with_values(&before, &own.values));
            Ok((file.clone(), Some(own.transpose()?.unwrap_or(before))))
        });
        files.collect::<Result<_>>().map(Some)
    }

    /// The `files` with what Studio is to hold beside them after the edit, and
    /// the stores of that. None where it is to hold the files.
    pub(super) fn with_own_values(
        &self,
        root: &Path,
        files: &ProjectSnapshot,
    ) -> Result<Option<(ProjectSnapshot, Vec<PathBuf>)>> {
        let [_, own] = SyncHistory::own_values(root, &self.entry);
        let (mut beside, mut stores) = (files.clone(), Vec::new());
        for (path, own) in own {
            if let Some(SnapshotEntry::File(store)) = beside.entries.get_mut(&path)
                && !own.values.is_empty()
            {
                *store = with_values(store, &own.values)?.into();
                stores.push(path);
            }
        }
        Ok((!stores.is_empty()).then_some((beside, stores)))
    }

    /// The store at `path` as Studio held it before the edit where the files
    /// have work in it that nobody sent.
    pub(super) fn held_before(
        &self,
        root: &Path,
        files: &SyncedFiles,
        path: &Path,
    ) -> Result<Option<Vec<u8>>> {
        let [own, _] = SyncHistory::own_values(root, &self.entry);
        let last = files.kept(path);
        let own = last.as_ref().zip(own.get(path));
        let own = own.map(|(last, own)| with_values(last, &own.values));
        Ok(own.transpose()?.or(last.map(Vec::from)))
    }

    /// The names of values that Studio may have held otherwise than the files
    /// before what the edit takes back.
    pub(crate) fn lost_own_values(&self, root: &Path) -> BTreeSet<String> {
        let [_, own] = SyncHistory::own_values(root, &self.entry);
        own.into_values().flat_map(|own| own.unknown).collect()
    }

    /// The stores of `project` as both sides hold them once Studio took the
    /// edit, where the files have work in them that nobody sent.
    pub(super) fn settled_beside_work(
        &self,
        root: &Path,
        files: &SyncedFiles,
        project: &ProjectSnapshot,
    ) -> Result<BTreeMap<PathBuf, FileBytes>> {
        let [lacked, own] = SyncHistory::own_values(root, &self.entry);
        let mut settled = BTreeMap::new();
        let entry = SyncHistory::of_id(root, &self.entry)?;
        for (path, _) in entry.changed().filter(|(path, _)| is_store_path(path)) {
            let (Some(SnapshotEntry::File(now)), Some(last), Some(before)) = (
                project.entries.get(path),
                files.kept(path),
                self.before(root, &root.join(path))?,
            ) else {
                continue;
            };
            let synced = own.get(path).map(|own| &own.synced);
            let synced = synced.filter(|synced| !synced.is_empty());
            if *last == *before && synced.is_none() {
                continue;
            }
            let mut unsent = AHashSet::new();
            let last = Store::of(last);
            let mut as_in_studio = |own: &BTreeMap<PathBuf, OwnOfStore>, held: &[u8]| {
                let held = Store::beside(held.to_vec(), std::slice::from_ref(&last));
                let lacked = own.get(path).map(|own| &own.lacked);
                let Some(lacked) = lacked.filter(|lacked| !lacked.is_empty()) else {
                    return Ok(held);
                };
                let left = Arc::clone(&held).without(&lacked.iter().cloned().collect())?;
                let mut below = gone_between(held.rows()?, left.rows()?);
                below.retain(|id| !lacked.contains(id));
                let synced = &last.rows()?.at;
                if below.iter().any(|id| synced.contains_key(id)) {
                    return Ok(held);
                }
                unsent.extend(below);
                anyhow::Ok(left)
            };
            let sides = [as_in_studio(&lacked, &before)?, as_in_studio(&own, now)?];
            let mut both = store_after(&last, sides.each_ref(), &unsent, None)?;
            let remade = remade_since(&last, sides.each_ref())?;
            if !remade.is_empty() {
                both = with_rows_of(both, &sides[1], &remade)?;
            }
            if let Some(synced) = synced {
                both = with_values(&both, synced)?;
            }
            settled.insert(path.clone(), both.into());
        }
        Ok(settled)
    }

    /// The names, from the service down, on the way to each instance that the
    /// command removed with what stood below it.
    pub(super) fn removed(&self, root: &Path) -> Result<Vec<Vec<String>>> {
        let entry = [SyncHistory::of_id(root, &self.entry)?];
        let kept = KeptPieces::of(&entry);
        let (mut before, mut after) = (Vec::new(), Vec::new());
        for (store, sides) in entry[0].changed().filter(|(path, _)| is_store_path(path)) {
            let path = root.join(store);
            let now = read_file_if_present(&path)?;
            let rows = |held: &Held| {
                let bytes = kept.whole(held, now.as_deref());
                let bytes = bytes.context("The history does not hold what the command changed")?;
                SettingsBytecode::held_structure(&bytes)
            };
            let [held, left] = sides.each_ref().map(Option::as_ref);
            before.extend(held.map(rows).transpose()?.map(|rows| (path, rows)));
            after.extend(left.map(rows).transpose()?);
        }
        let after = (after.iter().flat_map(|store| &store.instances))
            .map(|row| row.settings_id.as_str())
            .collect::<AHashSet<_>>();
        let removed = before.iter().flat_map(|(path, document)| {
            let rows = &document.instances;
            let is_gone = |row: &usize| !after.contains(rows[*row].settings_id.as_str());
            let topmost = (0..rows.len())
                .filter(|row| {
                    is_gone(row) && !rows[*row].parent_index.is_some_and(|at| is_gone(&at))
                })
                .collect::<Vec<_>>();
            crate::bytecode::edit::studio_paths(document, path, &topmost).into_values()
        });
        Ok(removed.map(|path| path.path_segments).collect())
    }

    /// The class that each of the instances `ids` of `store` had before the
    /// command.
    pub(crate) fn classes(&self, store: &Path, ids: &[String]) -> Result<HashMap<String, String>> {
        let place = storage::project_of(store).filter(|_| !ids.is_empty());
        let before = place.map(|(root, _, store)| self.before(&root, &root.join(store)));
        let Some(before) = before.transpose()?.flatten() else {
            return Ok(HashMap::new());
        };
        let rows = SettingsBytecode::decode_structure(&before)?.instances;
        let rows = rows
            .into_iter()
            .filter(|row| ids.contains(&row.settings_id));
        Ok(rows.map(|row| (row.settings_id, row.class_name)).collect())
    }
}

/// The instances whose children Studio may have in another order than the last
/// sync, each by the names from its service down. `None` where any may be one.
pub(crate) type Reordered = Option<Vec<Vec<String>>>;

/// Whether one of the instances at `rows`, or one that holds it, has same-named
/// siblings in a parent whose children `may_be_apart`.
pub(super) fn among_namesakes(
    store: &SettingsBytecode,
    rows: &[usize],
    may_be_apart: impl Fn(&String) -> bool + Copy,
) -> bool {
    if rows.is_empty() {
        return false;
    }
    let rows_of = &store.instances;
    let way = |row: &usize| std::iter::successors(Some(*row), |row| rows_of[*row].parent_index);
    let groups = (rows.iter().flat_map(way))
        .filter_map(|row| Some((rows_of[row].parent_index?, rows_of[row].name.as_str())))
        .collect::<AHashSet<_>>();
    let mut parents = groups.iter().map(|(at, _)| *at).collect::<AHashSet<_>>();
    parents.retain(|parent| may_be_apart(&rows_of[*parent].settings_id));
    let mut found = AHashSet::new();
    !parents.is_empty()
        && rows_of.iter().any(|row| {
            let at = row.parent_index.filter(|parent| parents.contains(parent));
            let group = at.map(|parent| (parent, row.name.as_str()));
            group.is_some_and(|group| groups.contains(&group) && !found.insert(group))
        })
}

/// The value that `row` holds under `name`, an attribute's with `@` before it.
fn value_of<'a>(row: &'a SettingsBytecodeInstance, name: &str) -> Option<&'a Value> {
    match name.strip_prefix('@') {
        Some(name) => row.attributes.get(name),
        None => row.properties.get(name),
    }
}

/// A store before a command, and at the last sync where it was another then.
pub(super) struct StoreBefore {
    pub(super) held: Arc<Store>,
    last: Option<Arc<Store>>,
    /// Whether the command changed the file, not Studio alone.
    pub(super) in_file: bool,
}

impl StoreBefore {
    /// The one at `path` before `edit`, or as it stands where that changed
    /// Studio alone.
    pub(super) fn read(
        files: &SyncedFiles,
        (root, path): (&Path, &Path),
        edit: Option<&SentEdit>,
    ) -> Result<Self> {
        let at = root.join(path);
        let before = edit.map(|edit| edit.before(root, &at)).transpose()?;
        let before = before.flatten();
        let in_file = before.is_some();
        let bytes = before.map_or_else(|| reach(&at, |at| fs::read(at)), Ok)?;
        Ok(Self::beside(files.kept(path), bytes, in_file))
    }

    /// The one of `bytes`, which the last sync held as `last`.
    pub(super) fn beside(last: Option<FileBytes>, bytes: Vec<u8>, in_file: bool) -> Self {
        let held = Store::of(bytes);
        let last = last.filter(|last| *last != held.bytes);
        let last = last.map(|last| Store::beside(last, std::slice::from_ref(&held)));
        Self {
            held,
            last,
            in_file,
        }
    }
}

/// What Studio, by what a push `found`, and the last sync held where the store
/// was given the `edited` values, if not what it held `before`.
pub(super) fn own_values(
    StoreBefore {
        held: before, last, ..
    }: &StoreBefore,
    (edited, found): (&[EditedValues], &FoundValues),
) -> Result<OwnOfStore> {
    let was = match last.is_some() || found.store.is_none() {
        true => before.values_of(edited.iter().flat_map(|edited| &edited.ids))?,
        false => HashMap::new(),
    };
    own_values_beside(last.as_ref(), (before, was), (edited, found))
}

/// `own_values` where `last` is the store of the last sync, if another than
/// `before`, which had the edited instances as they `was`.
fn own_values_beside(
    last: Option<&Arc<Store>>,
    (before, mut was): (&Arc<Store>, HashMap<String, SettingsBytecodeInstance>),
    (edited, found): (&[EditedValues], &FoundValues),
) -> Result<OwnOfStore> {
    let ids = edited.iter().flat_map(|edited| &edited.ids);
    let last = last.map(|last| last.values_of(ids)).transpose()?;
    let edited = EditedValues::names_by_id(edited);
    let names = |id: &str| {
        let names = edited.get(id).into_iter().copied().flatten();
        names.filter(|name| !matches!(name.as_str(), "Name" | "Parent" | "Source"))
    };
    let database = rbx_reflection_database::get()?;
    let mut own = OwnOfStore::default();
    for (id, last) in last.unwrap_or_default() {
        let class = &last.class_name;
        for name in names(&id) {
            let sides = [was.get(&id), Some(&last)];
            let [was, last] = sides.map(|row| row.and_then(|row| value_of(row, name)));
            if !values_equal(class, name, was, last) {
                own.synced.insert((id.clone(), name.clone()), last.cloned());
            }
        }
    }
    let mut held = None;
    if let Some(store) = &found.store {
        let [before, store] =
            [&before.bytes, store].map(|bytes| SnapshotEntry::file(bytes.clone()));
        let store = super::silence::named_as(&before, &store)?;
        let sides = instances_apart(Some(&before), &store)?.map(|rows| {
            let rows = rows
                .into_iter()
                .map(|(row, _)| (row.settings_id.clone(), row));
            rows.collect::<HashMap<_, _>>()
        });
        let [apart, studio] = sides;
        (was, held) = (apart, Some(studio));
    }
    for (id, was) in &was {
        for name in names(id) {
            let class = &was.class_name;
            let at = |name: &str| (id.clone(), name.to_string());
            let found = match &held {
                Some(held) => held.get(id).map(|row| value_of(row, name).cloned()),
                None => {
                    let sent = rbx_logical_property_name(database, class, name);
                    found.values.get(&at(sent.unwrap_or(name))).cloned()
                }
            };
            // The files may have namesakes in another order than Studio.
            let is_unsure = |value: &Value| {
                let ordinals = value["pathOrdinals"].as_array().filter(|_| held.is_none());
                ordinals.is_some_and(|ordinals| ordinals.iter().any(|ordinal| ordinal != 1))
            };
            match found {
                Some(found) if values_equal(class, name, value_of(was, name), found.as_ref()) => {}
                Some(found) if !found.as_ref().is_some_and(is_unsure) => {
                    own.values.insert(at(name), found);
                }
                _ => drop(own.unknown.insert(name.clone())),
            }
        }
    }
    Ok(own)
}

/// `own_values_beside` of all that a push of a part of the store `found`.
fn own_values_found(
    last: Option<&Arc<Store>>,
    before: &Arc<Store>,
    found: &FoundValues,
) -> Result<OwnOfStore> {
    let mut sent = BTreeMap::<_, EditedValues>::new();
    for (id, name) in found.values.keys() {
        let edited = sent.entry(id.clone()).or_default();
        edited.names.insert(name.clone());
    }
    let database = rbx_reflection_database::get()?;
    let ids = sent.keys().cloned().collect::<Vec<_>>();
    let was = before.values_of(&ids)?;
    for (id, row) in &was {
        let edited = sent.entry(id.clone()).or_default();
        for name in row.properties.keys() {
            let logical = rbx_logical_property_name(database, &row.class_name, name);
            if logical.is_some_and(|logical| logical != name && edited.names.remove(logical)) {
                edited.names.insert(name.clone());
            }
        }
        (edited.names).retain(|name| !capture_may_omit(&row.class_name, name));
    }
    for (id, edited) in &mut sent {
        edited.ids.push(id.clone());
    }
    let sent = Vec::from_iter(sent.into_values());
    own_values_beside(last, (before, was), (&sent, found))
}

/// The places in `store` of the values that `own` has otherwise than that says.
fn places_of(store: &Store, own: &OwnOfStore) -> Result<Vec<String>> {
    let rows = store.rows()?;
    let values = store.values_of(own.values.keys().map(|(id, _)| id))?;
    let database = rbx_reflection_database::get().ok();
    let is_said = |(id, name): &&(String, String)| {
        values.get(id).is_some_and(|row| {
            let class = &row.class_name;
            value_of(row, name).is_some()
                || name.starts_with('@')
                || !reconciliation_property_is_unknown_when_absent(database, class, name)
        })
    };
    let place = |(id, name): &(String, String)| {
        let mut names = rows.names(id);
        names.push(name);
        names.join(".")
    };
    Ok(own.values.keys().filter(is_said).map(place).collect())
}

fn values_equal(class: &str, name: &str, one: Option<&Value>, other: Option<&Value>) -> bool {
    if !name.starts_with('@') {
        return reconciliation_property_values_equal(class, name, one, other);
    }
    match (one, other) {
        (Some(one), Some(other)) => reconciliation_values_equal(one, other, false),
        (one, other) => one == other,
    }
}

/// `store` with `values`, by the ids and names of what has them.
pub(super) fn with_values(
    store: &[u8],
    values: &BTreeMap<(String, String), Option<Value>>,
) -> Result<Vec<u8>> {
    let store = Store::of(store.to_vec());
    let ids = values.keys().map(|(id, _)| id).collect::<BTreeSet<_>>();
    let changed = store.changed(&store.rows()?.at_ids(ids), |rows| {
        for ((id, name), value) in values {
            let Some(row) = rows.at.get(id).copied() else {
                continue;
            };
            let instance = &mut rows.document_mut().instances[row];
            let (values, name) = match name.strip_prefix('@') {
                Some(name) => (&mut instance.attributes, name),
                None => (&mut instance.properties, name.as_str()),
            };
            match value {
                Some(value) => values.insert(name.to_string(), value.clone()),
                None => values.remove(name),
            };
        }
        Ok(())
    })?;
    Ok(changed.bytes.to_vec())
}

/// What a push sends of the instances of a store, by their ids, as
/// `SentParts` has it.
type SentRows<'a> = HashMap<&'a String, Option<&'a HashSet<String>>>;

/// What the push of `parts` sends of the store `after` at `path`.
fn sent_rows<'a>(parts: &'a SentParts, path: &Path, after: &Store) -> Result<SentRows<'a>> {
    let service = bytecode_service_name(&after.rows()?.document, path, "");
    let rows = parts.instances.iter();
    let rows = rows.filter(|((held, _), _)| *held == service);
    Ok(rows.map(|((_, id), named)| (id, named.as_ref())).collect())
}

/// The instances that a command changed from the first of `sides` to the second
/// and that have another class there than in `last`. Studio makes them anew for
/// the edit: its own of the old class may lack the value.
fn remade_since(last: &Arc<Store>, sides: [&Arc<Store>; 2]) -> Result<AHashSet<String>> {
    let [last, now] = [last.rows()?, sides[1].rows()?];
    let mut remade = edited_between(sides)?;
    remade.retain(|id| {
        let classes = [last, now].map(|side| side.get(id).map(|row| &row.class_name));
        matches!(classes, [Some(was), Some(is)] if was != is)
    });
    Ok(remade)
}

/// The store `held` with the class and all values that `now` has for the
/// instances `ids`.
fn with_rows_of(held: Vec<u8>, now: &Arc<Store>, ids: &AHashSet<String>) -> Result<Vec<u8>> {
    let mut values = now.values_of(ids)?;
    let held = Store::beside(held, std::slice::from_ref(now));
    let changed = held.changed(&held.rows()?.at_ids(ids), |rows| {
        for id in ids {
            let row = rows.at.get(id).copied();
            if let Some((row, now)) = row.zip(values.remove(id)) {
                let instance = &mut rows.document_mut().instances[row];
                instance.class_name = now.class_name;
                instance.properties = now.properties;
                instance.attributes = now.attributes;
            }
        }
        Ok(())
    })?;
    Ok(changed.bytes.to_vec())
}

/// Gives `instance` what a push sent of `now`: the values it `named`, or all.
fn give(
    named: Option<&HashSet<String>>,
    now: &SettingsBytecodeInstance,
    instance: &mut SettingsBytecodeInstance,
) -> Result<()> {
    let database = rbx_reflection_database::get()?;
    let Some(named) = named else {
        let (class, given) = (&now.class_name, &now.properties);
        (instance.properties).retain(|name, _| {
            !takes_default(database, class, name, given)
                && !states_other_content_uri(class, name, given)
        });
        instance.properties.extend(now.properties.clone());
        instance.attributes.clone_from(&now.attributes);
        return Ok(());
    };
    for name in named.iter().filter_map(|name| name.strip_prefix('@')) {
        take(&mut instance.attributes, &now.attributes, name);
    }
    let is_named = |name: &&String| {
        let logical = rbx_logical_property_name(database, &now.class_name, name);
        named.contains(*name) || named.contains(logical.unwrap_or(name))
    };
    let stored = now.properties.keys().chain(instance.properties.keys());
    for name in stored.filter(is_named).cloned().collect::<Vec<_>>() {
        take(&mut instance.properties, &now.properties, &name);
    }
    Ok(())
}

/// What both sides hold of the files that a request touched.
pub(crate) struct Settled {
    pub(crate) files: SettledFiles,
    /// The stores of which it changed the instances.
    pub(super) order: studio_order::Changed,
    /// Whether Studio took something of a store that cannot be told.
    pub(crate) untold: bool,
    /// What a push sent.
    pub(super) parts: SentParts,
    /// The stores that it sent parts of and no edit changed.
    pub(super) before: BTreeMap<PathBuf, BeforeParts>,
    /// The others, as they were before the command.
    pub(super) edited: BTreeMap<PathBuf, StoreBefore>,
}

/// What a request did to a store: nothing to one that both held as it is, or
/// something that cannot be told, as of one that no sync has.
enum Taken {
    Nothing(Arc<Store>),
    Untold(Option<Arc<Store>>),
    Changed(Versions),
}

/// The versions of a store that say what both sides hold of it once Studio
/// took a command: `None` where there is no store.
struct Versions {
    /// What both held.
    base: Option<Arc<Store>>,
    /// The files before the command where they held more than that.
    before: Option<Arc<Store>>,
    after: Option<Arc<Store>>,
    /// Whether a script may have its file at another path since.
    moves_scripts: bool,
}

/// What a push of a part of the project sends.
pub(crate) struct SentPush<'a> {
    /// The paths it names, and the files there as they are sent.
    paths: &'a [PathBuf],
    files: &'a PathMap<PublishEntryState>,
    /// The stores among them that it sends a part of.
    stores: &'a [PathBuf],
    /// Is told what it sends of all that.
    told: Receiver<SentParts>,
    parts: OnceLock<SentParts>,
}

impl<'a> SentPush<'a> {
    pub(crate) fn of(
        (paths, files): (&'a [PathBuf], &'a PathMap<PublishEntryState>),
        stores: &'a [PathBuf],
        told: Receiver<SentParts>,
    ) -> Self {
        Self {
            paths,
            files,
            stores,
            told,
            parts: OnceLock::new(),
        }
    }

    /// Waits for the push to tell what it sends.
    fn parts(&self) -> Result<&SentParts> {
        if self.parts.get().is_none() {
            let parts = self.told.recv().context("The push sent nothing")?;
            _ = self.parts.set(parts);
        }
        self.parts.get().context("The push told what it sends")
    }

    /// The files it names, but for the scripts it leaves out, and those: also
    /// scripts that are gone and that it did not remove.
    fn scripts_left(&self, files: &SyncedFiles) -> Result<Vec<PathBuf>> {
        let named = ScopeSet::new(self.paths);
        let held = files.hashes.keys().filter(|path| named.contains(path));
        let mut scripts = (self.files.keys().chain(held))
            .filter(|path| is_source_path(path))
            .peekable();
        if scripts.peek().is_none() {
            return Ok(Vec::new());
        }
        let sent = &self.parts()?.scripts;
        let left = scripts.filter(|path| !sent.contains(&path_key(path)));
        Ok(left.cloned().collect())
    }
}

/// Runs `send`, which has Studio take `edit` or a `push`, and gives with its
/// result what both sides hold once it did. That is worked out meanwhile, so
/// that nobody waits for it. `None` where that cannot be told: both sides then
/// hold more than is known, which is no harm.
pub(crate) fn settled_while<T>(
    context: &BoundContext,
    files: &SyncedFiles,
    (edit, push): (Option<&SentEdit>, Option<SentPush<'_>>),
    send: impl FnOnce() -> Result<T>,
) -> Result<(T, Option<Settled>)> {
    std::thread::scope(|scope| {
        let settled = scope.spawn(move || {
            let _selection = bound_context::select_for_thread(context);
            // Until the push told what it sends it needs every core itself.
            _ = push.as_ref().map(SentPush::parts);
            let _span = crate::app::profile::span("what both sides hold");
            settled_by_edit(
                files,
                Path::new(&context.root),
                (edit, push),
                BTreeMap::new(),
            )
        });
        let sent = send()?;
        let settled = settled.join().unwrap_or_else(|_| bail!("it panicked"));
        let unknown =
            |error| log_global(3, format_args!("[renium] what both sides hold: {error:#}"));
        Ok((sent, settled.map_err(unknown).ok()))
    })
}

/// The threads of `settle_beside`, by the last sync each is at.
static SETTLING: Mutex<BTreeMap<PathBuf, Settling>> = Mutex::new(BTreeMap::new());

type Settling = Arc<Mutex<Option<JoinHandle<()>>>>;

/// Has `files`, the last sync, know that Studio took `edit`, and gives it as
/// `settle_beside` does.
pub(crate) fn settle_edit_beside(
    context: &BoundContext,
    files: SyncedFiles,
    (edit, took): (SentEdit, studio_order::Took),
) -> Receiver<SyncedFiles> {
    let context = context.clone();
    // Read before the answer goes out: somebody may write them after it.
    let left = stores_left_by(Path::new(&context.root), &edit);
    settle_beside(files, move |files| {
        let _selection = bound_context::select_for_thread(&context);
        let Settled {
            files: settled,
            order,
            untold,
            ..
        } = settled_by_edit(&files, Path::new(&context.root), (Some(&edit), None), left)?;
        studio_order::keep_order_after(&files.path, &order, &took)?;
        let after = files.advance(&[], &[], std::iter::empty(), settled)?;
        Ok((!untold).then_some(after))
    })
}

/// The stores the command of `edit` changed, as they are.
fn stores_left_by(root: &Path, edit: &SentEdit) -> BTreeMap<PathBuf, Vec<u8>> {
    let entry = SyncHistory::of_id(root, &edit.entry);
    let changed = entry.iter().flat_map(SyncHistory::changed);
    changed
        .filter(|(path, _)| is_store_path(path))
        .filter_map(|(path, _)| Some((path.clone(), fs::read(root.join(path)).ok()?)))
        .collect()
}

/// Has `settle` keep what `files`, the last sync, does not know yet. The
/// answer of the command goes out meanwhile, and what reads that sync next
/// waits (`wait_until_settled`). Gives the sync after it where that says all
/// that Studio took.
pub(super) fn settle_beside(
    files: SyncedFiles,
    settle: impl FnOnce(SyncedFiles) -> Result<Option<SyncedFiles>> + Send + 'static,
) -> Receiver<SyncedFiles> {
    let at = files.path.clone();
    let (tell, told) = std::sync::mpsc::channel();
    let settling = std::thread::spawn(move || match settle(files) {
        Ok(after) => _ = after.map(|after| tell.send(after)),
        Err(error) => log_global(3, format_args!("[renium] what both sides hold: {error:#}")),
    });
    let settling = Arc::new(Mutex::new(Some(settling)));
    SETTLING.lock_recover().insert(at, settling);
    told
}

pub(super) fn wait_until_settled(files: &Path) {
    let settling = SETTLING.lock_recover().get(files).cloned();
    let Some(settling) = settling else {
        return;
    };
    // Held over the join, so that everyone who waits for these files does.
    if let Some(thread) = settling.lock_recover().take() {
        _ = thread.join();
    }
    let mut all = SETTLING.lock_recover();
    if all
        .get(files)
        .is_some_and(|now| Arc::ptr_eq(now, &settling))
    {
        all.remove(files);
    }
}

/// Tells whether somebody writes the files at `paths` meanwhile.
pub(super) fn stamps<P: AsRef<Path>>(
    root: &Path,
    paths: &[P],
) -> Result<Vec<Option<LocalFileStamp>>> {
    let paths = paths.iter().map(|path| root.join(path));
    paths
        .map(|path| local_file_stamp(path.to_str()))
        .collect::<Result<Vec<_>>>()
}

/// What both sides hold once Studio took `edit`, or of it what a `push` sent.
/// Work in the same files that no command sent stays the files' own. The
/// stores are as `left` has them, or as they are.
pub(crate) fn settled_by_edit(
    files: &SyncedFiles,
    root: &Path,
    (edit, sent_push): (Option<&SentEdit>, Option<SentPush<'_>>),
    mut left: BTreeMap<PathBuf, Vec<u8>>,
) -> Result<Settled> {
    let push = sent_push.as_ref();
    let entry = edit
        .filter(|edit| push.is_none() || !edit.lacking)
        .map(|edit| SyncHistory::of_id(root, &edit.entry))
        .transpose()?;
    let changed = || entry.iter().flat_map(SyncHistory::changed);
    let mut stores = changed()
        .filter(|(path, _)| is_store_path(path))
        .map(|(path, sides)| (path, Some(sides)))
        .collect::<BTreeMap<_, _>>();
    if let Some(push) = push {
        stores.retain(|path, _| push.stores.contains(path));
        for path in push.stores {
            stores.entry(path).or_insert(None);
        }
    }
    let (mut versions, mut untold) = (Vec::new(), false);
    let (mut before, mut edited) = (BTreeMap::new(), BTreeMap::new());
    let mut before_parts = |path: &PathBuf, held: &Arc<Store>, synced: Option<[&Arc<Store>; 2]>| {
        if let Some(push) = push.filter(|_| edit.is_none()) {
            let parts = BeforeParts::of(path, (held, synced), push.parts()?)?;
            before.insert(path.clone(), parts);
        }
        anyhow::Ok(())
    };
    let reading = crate::app::profile::span("store versions read");
    for (path, sides) in stores {
        let now = match left.remove(path) {
            None => read_file_if_present(&root.join(path))?,
            now => now,
        };
        match versions_of(files, root, path, (sides, now))? {
            Taken::Changed(store) => {
                if let (Some(base), true) = (&store.base, store.after.is_some())
                    && (sides.is_some() || edit.is_none())
                {
                    let before = StoreBefore {
                        held: Arc::clone(store.before.as_ref().unwrap_or(base)),
                        last: store.before.is_some().then(|| Arc::clone(base)),
                        in_file: sides.is_some(),
                    };
                    edited.insert(path.clone(), before);
                }
                versions.push((path, store));
            }
            Taken::Nothing(held) => before_parts(path, &held, Some([&held, &held]))?,
            Taken::Untold(held) => {
                untold = true;
                held.map_or(Ok(()), |held| before_parts(path, &held, None))?;
            }
        }
    }
    drop(reading);
    let left_by_command = (versions.iter())
        .map(|(path, store)| (*path, store.after.clone()))
        .collect::<BTreeMap<_, _>>();
    let moving = crate::app::profile::span("store versions compared");
    if let Some(push) = push {
        for (_, store) in &mut versions {
            if store.before.is_none() && push.parts()?.filtered {
                store.before.clone_from(&store.base);
            }
            if holds_what_came(store)? {
                store.before.clone_from(&store.after);
            }
        }
    } else if let Some(edit) = edit {
        as_moved_alone(&mut versions, &edit.later)?;
    }
    let mut taken_in = edit.map_or(BTreeSet::new(), |edit| edit.taken_in.clone());
    as_studio_moved(&mut versions, &mut taken_in)?;
    drop(moving);
    let _span = crate::app::profile::span("store versions settled");
    let moves_scripts =
        changed().any(|(path, sides)| !is_store_path(path) && sides.contains(&None));
    let left = push.map(|push| push.scripts_left(files)).transpose()?;
    let left = left.unwrap_or_default();
    // A folder brings values of its stores along that no record has to say.
    let is_folder = |path: &&PathBuf| !is_source_path(path) && root.join(path).is_dir();
    let named = push.map_or(&[][..], |push| push.paths);
    let folders = named.iter().filter(is_folder).collect::<Vec<_>>();
    if !folders.is_empty() {
        let brought = stores_of_folders(root, files.hashes.keys(), &folders);
        let named = ScopeSet::new(named);
        untold |= brought.into_iter().any(|path| {
            let now = || contents::sha256(&root.join(path));
            !named.contains(path) && !now().is_ok_and(|(now, _)| now == files.hashes[path])
        });
    }
    let mut settled = (left.iter())
        .map(|path| (path.clone(), files.hashes.get(path).cloned()))
        .collect::<SettledFiles>();
    let (mut moving, mut order) = (MovedScripts::new(), Vec::new());
    let mut moved = BTreeMap::new();
    for (path, mut store) in versions {
        let taken_in = taken_in_alone(files, (root, path), &mut store, &taken_in)?;
        let may_move_scripts = moves_scripts || store.moves_scripts || !taken_in.is_empty();
        let base = store.base.clone();
        let both = settled_store(path, store, (push, &taken_in))?;
        if let (Some(held), Some(base), Some(both)) = (&left_by_command[path], &base, &both) {
            before_parts(path, held, Some([both, base]))?;
        }
        if let (Some(base), Some(both)) = (&base, &both)
            && !same_structure_frame(&base.bytes, &both.bytes)
        {
            let sides = [&base.rows()?.document, &both.rows()?.document];
            order.push((path.clone(), sides.map(Arc::clone)));
            moved.insert(root.join(path), sides.map(Arc::clone));
        }
        let base = base.filter(|_| may_move_scripts);
        let digest = both.as_deref();
        let digest = digest.map(|both| files.keep(path, &both.bytes));
        settled.insert(path.clone(), digest.transpose()?);
        if moves_scripts || may_move_scripts && !hold_scripts_alike([&base, &both])? {
            moving.insert(path, [base, both, left_by_command[path].clone()]);
        }
    }
    let sent = push.iter().flat_map(|push| push.files);
    let sent = sent.filter(|(path, _)| !left.contains(path));
    let sent = sent.collect::<BTreeMap<_, _>>();
    let mut folders = None;
    for script in sent.keys().filter(|path| is_source_path(path)) {
        if files.hashes.contains_key(*script) {
            continue;
        }
        let folders = folders.get_or_insert_with(|| script_folders(root, files.hashes.keys()));
        let store = folders
            .iter()
            .find(|(_, folder)| script.starts_with(folder));
        if let Some((store, _)) = store
            && let Entry::Vacant(moving) = moving.entry(store)
        {
            let held = files.kept(store).map(Store::of);
            let now = read_file_if_present(&root.join(store))?;
            let now = now.map(|now| Store::beside(now, held.as_slice()));
            moving.insert([held.clone(), held, now]);
        }
    }
    settle_scripts(files, root, (moving, &sent), &mut settled)?;
    let parts = sent_push.and_then(|push| push.parts.into_inner());
    // The command's next push finds what those held before the command.
    let later = edit.map_or(&[][..], |edit| &edit.later);
    let left = |path: &Path| !later.iter().any(|later| later == path);
    refer_to_moved((files, root), moved, left, &mut settled)?;
    Ok(Settled {
        files: settled,
        order,
        untold,
        parts: parts.unwrap_or_default(),
        before,
        edited,
    })
}

/// Adds to `settled` what a push did to the stores it was given no part of:
/// those it `written` itself, and those of the scripts it `sent` that `files`,
/// the last sync, lacks. Gives those of them that held work of the files
/// besides, as they were before and are now, for `settle_beside_work`; or
/// `None` where that is lost.
pub(super) fn settle_written(
    (files, root): (&SyncedFiles, &Path),
    sent: &PathMap<PublishEntryState>,
    (written, replaced): (&[StoreWrite], &ReplacedFiles),
    settled: &mut SettledFiles,
) -> Result<Option<StoreSides>> {
    let mut stores = files.wrote(root, written, settled);
    let is_new = |path: &&PathBuf| is_source_path(path) && !files.hashes.contains_key(*path);
    let mut new = sent.keys().filter(is_new).peekable();
    if new.peek().is_some() {
        let folders = script_folders(root, files.hashes.keys());
        let store = |script: &PathBuf| folders.iter().find(|(_, at)| script.starts_with(at));
        let stores_of_new = new.filter_map(store).map(|(store, _)| (*store).clone());
        stores.extend(stores_of_new.filter(|store| {
            let at = root.join(store);
            !written.iter().any(|write| write.path == at)
        }));
    }
    let mut sides = StoreSides::new();
    for path in stores {
        let at = root.join(&path);
        let Some(now) = read_file_if_present(&at)? else {
            return Ok(None);
        };
        let digest = Some(sha256_hex(&now));
        let mut writes = written.iter().filter(|write| write.path == at);
        let was = match writes.next() {
            None if files.hashes.get(&path) == digest.as_ref() => continue,
            None => now.clone(),
            Some(first) => {
                let [before, after] = [first, writes.next_back().unwrap_or(first)];
                let was = replaced.get(&at).cloned().flatten().unwrap_or_default();
                if before.digests()[0] != Some(sha256_hex(&was)) || after.digests()[1] != digest {
                    return Ok(None);
                }
                was
            }
        };
        sides.insert(path, store_sides([&was[..], &now]));
    }
    Ok(Some(sides))
}

/// Adds to `settled` the stores of `sides` without the work of the files that
/// the push of `parts` did not send.
pub(super) fn settle_beside_work(
    files: &SyncedFiles,
    sides: StoreSides,
    parts: &SentParts,
    settled: &mut SettledFiles,
) -> Result<()> {
    for (path, [was, now]) in sides {
        let held = settled.get(&path).cloned().flatten();
        let base = match held {
            Some(digest) => files.kept_as(&path, &digest),
            None => files.kept(&path),
        };
        let Some(base) = base.map(Store::of) else {
            continue;
        };
        let base = with_change(&base, [&was, &now], (None, &AHashSet::new()))?;
        let sent = sent_rows(parts, &path, &now)?;
        let both = with_change(&base, [&now, &now], (Some(&sent), &AHashSet::new()))?;
        settled.insert(path.clone(), Some(files.keep(&path, &both.bytes)?));
    }
    Ok(())
}

/// Has the stores of the last sync that a push `left`, and that are not
/// `settled`, name each instance of the stores that `moved` some by its place
/// in the second version, as Studio does by itself. Where the files are as that
/// sync has them they do not name it so either.
pub(super) fn refer_to_moved(
    (files, root): (&SyncedFiles, &Path),
    moved: BTreeMap<PathBuf, [Arc<SettingsBytecode>; 2]>,
    left: impl Fn(&Path) -> bool,
    settled: &mut SettledFiles,
) -> Result<()> {
    let Some((beside, _)) = moved.first_key_value() else {
        return Ok(());
    };
    let placed = PlacedStores::beside(beside);
    let services = (moved.keys())
        .filter_map(|file| storage::store_service_name(file))
        .collect::<HashSet<_>>();
    let any = (services.iter()).map(|service| vec![service.clone()]);
    let any = any.collect::<Vec<_>>();
    let key = |file: &Path| storage::store_key(file).context("A store has no service name");
    let (mut documents, mut stores) = (BTreeMap::new(), BTreeMap::new());
    for (path, digest) in files.hashes.iter() {
        if !is_store_path(path) || settled.contains_key(path) || !left(path) {
            continue;
        }
        let file = root.join(path);
        if reach(&file, |at| unless_gone(contents::sha256(at)))?
            .is_some_and(|(now, _)| now == *digest)
        {
            continue;
        }
        let held = files.kept(path);
        let Some(store) = held.filter(|store| holds_any_string_set(store, &any)) else {
            continue;
        };
        let (mut document, mut stored) = decode_for_property_edit(&store)?;
        materialize_referrers(&mut document, &mut stored, &services)?;
        documents.insert(key(&file)?, document);
        stores.insert(key(&file)?, (path, stored));
    }
    if stores.is_empty() {
        return Ok(());
    }
    let mut edited = BTreeMap::new();
    for (file, [was, now]) in moved {
        edited.insert(key(&file)?, was);
        documents.insert(key(&file)?, Arc::unwrap_or_clone(now));
    }
    let edited = edited.iter().map(|(key, store)| (key.clone(), &**store));
    for key in follow_edited_references(&edited.collect(), &mut documents, &placed) {
        if let Some((path, stored)) = stores.get(&key) {
            let store = stored.encode(&documents[&key])?;
            settled.insert((*path).clone(), Some(files.keep(path, &store)?));
        }
    }
    Ok(())
}

/// Stores as Studio has them and as the files do, which has instances of them
/// elsewhere.
pub(crate) type StoresApart = Vec<(PathBuf, [SettingsBytecode; 2])>;

/// The places in the files of the instances that they have elsewhere than
/// Studio, or once both took a merge, of those that one of them moved, of those
/// of a lost store that Studio gives back and of those that a store which came
/// back to the files names.
#[derive(Default)]
pub(crate) struct PlacesTaken {
    moved: HashMap<String, MovedReference>,
    services: HashSet<String>,
    taken: BTreeMap<String, SettingsBytecode>,
    placed: PlacedStores,
}

impl PlacesTaken {
    /// The stores that `files` lost are those of the last sync at `state`. One
    /// that is `apart` from Studio's without a change of either side came back
    /// from another time, and can name an instance by the place it had then.
    pub(super) fn of(
        (root, state): (&Path, &Path),
        [files, studio, merged]: [&ProjectSnapshot; 3],
        (changes, apart): (&MergeChanges, &HashSet<PathBuf>),
    ) -> Result<Self> {
        let last = OnceLock::new();
        let kept = |path: &Path| {
            let last: &Option<SyncedFiles> = last.get_or_init(|| last_synced_files(state));
            last.as_ref()?.kept(path)
        };
        let refers_to = |service: &String, path: &Path, sent: bool| {
            let service = [vec![service.clone()]];
            merged.entries.keys().any(|holder| {
                holder != path
                    && (!sent || changes.studio.contains(holder))
                    && store_in(merged, holder)
                        .is_some_and(|store| holds_any_string_set(store, &service))
            })
        };
        let (mut placed, mut services) = (None, HashSet::new());
        let (mut before, mut taken) = (BTreeMap::new(), BTreeMap::new());
        let (mut files_before, mut in_studio) = (BTreeMap::new(), HashSet::new());
        let mut gives_back = false;
        for path in changes.studio.union(&changes.editor) {
            let file = root.join(path);
            let (Some(is), Some(service)) =
                (store_in(merged, path), storage::store_service_name(&file))
            else {
                continue;
            };
            let (held, there) = (store_in(files, path), store_in(studio, path));
            let moved = |was: &[u8]| !same_structure_frame(was, is);
            let sent = there.filter(|was| changes.studio.contains(path) && moved(was));
            let sent = sent.filter(|_| refers_to(&service, path, false));
            let lost = held.is_none() && refers_to(&service, path, false);
            // What Studio gets names its place in the files.
            let held = held.filter(|held| changes.editor.contains(path) && moved(held));
            let held = held.filter(|_| refers_to(&service, path, true));
            let gone = lost.then(|| kept(path)).flatten();
            let held = held.or(gone.as_ref().map(|store| store.as_slice()));
            if !lost && sent.is_none() && held.is_none() {
                continue;
            }
            let key = storage::store_key(&file).context("A store has no service name")?;
            let is = SettingsBytecode::decode_structure(is)?;
            let placed = placed.get_or_insert_with(|| PlacedStores::beside(&file));
            let places = |store: &SettingsBytecode| {
                let rows = (0..store.instances.len()).collect::<Vec<_>>();
                placed.paths(store, &key, &rows)
            };
            gives_back |= lost;
            if let Some(sent) = sent {
                let was = match changes.aligned_studio.get(path) {
                    Some(aligned) => aligned.bare(),
                    None => SettingsBytecode::decode_structure(sent)?,
                };
                before.insert(key.clone(), was);
            }
            if let Some(held) = held {
                files_before.insert(key.clone(), SettingsBytecode::decode_structure(held)?);
                let there = there.map(SettingsBytecode::decode_structure).transpose()?;
                let there = there.map(|there| places(&there)).unwrap_or_default();
                in_studio.extend((there.values()).map(|place| {
                    instance_path_parts_key(&place.path_segments, &place.path_ordinals)
                }));
            }
            taken.insert(key, is);
            services.insert(service);
        }
        // What left one of these can stand in another that changed.
        let has_left = |(key, was): (&String, &SettingsBytecode)| {
            let rows = rows_by_id(&was.instances, &taken[key].instances);
            rows.iter().any(Option::is_none)
        };
        if before.iter().chain(&files_before).any(has_left) {
            for path in changes.studio.union(&changes.editor) {
                let key = storage::store_key(&root.join(path));
                if let Some(key) = key.filter(|key| !taken.contains_key(key))
                    && let Some(store) = store_in(merged, path)
                {
                    taken.insert(key, SettingsBytecode::decode_structure(store)?);
                }
            }
        }
        let changed = |path: &Path| changes.studio.contains(path) || changes.editor.contains(path);
        let back = (apart.iter().filter(|path| !changed(path)))
            .filter_map(|path| Some((path, store_in(merged, path)?)))
            .collect::<Vec<_>>();
        for path in merged.entries.keys().filter(|_| !back.is_empty()) {
            let file = root.join(path);
            let (Some(store), Some(service)) =
                (store_in(merged, path), storage::store_service_name(&file))
            else {
                continue;
            };
            let key = storage::store_key(&file).context("A store has no service name")?;
            let named = [vec![service.clone()]];
            let names = |(holder, store): &(&PathBuf, &[u8])| {
                *holder != path && holds_any_string_set(store, &named)
            };
            if !taken.contains_key(&key) && back.iter().any(names) {
                placed.get_or_insert_with(|| PlacedStores::beside(&file));
                taken.insert(key, SettingsBytecode::decode_structure(store)?);
                services.insert(service);
            }
        }
        let placed = placed.unwrap_or_default();
        let mut moved = moved_references_between_documents(&before, &taken, &placed);
        // A path leads to what Studio has there, where that has something.
        let by_files = moved_references_between_documents(&files_before, &taken, &placed);
        let by_files = by_files.into_iter();
        for (path, target) in by_files.filter(|(path, _)| !in_studio.contains(path)) {
            moved.entry(path).or_insert(target);
        }
        if moved.is_empty() && !gives_back && back.is_empty() {
            return Ok(Self::default());
        }
        Ok(Self {
            moved,
            services,
            taken,
            placed,
        })
    }

    pub(crate) fn between(apart: StoresApart) -> Result<Self> {
        let Some((beside, _)) = apart.first() else {
            return Ok(Self::default());
        };
        let placed = PlacedStores::beside(beside);
        let mut services = HashSet::new();
        let (mut studio, mut taken) = (BTreeMap::new(), BTreeMap::new());
        for (file, [was, is]) in apart {
            let key = storage::store_key(&file).context("A store has no service name")?;
            services.extend(storage::store_service_name(&file));
            studio.insert(key.clone(), was);
            taken.insert(key, is);
        }
        let moved = moved_references_between_documents(&studio, &taken, &placed);
        if moved.is_empty() {
            return Ok(Self::default());
        }
        Ok(Self {
            moved,
            services,
            taken,
            placed,
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.taken.is_empty()
    }

    /// Has the stores of `project` name those instances so, and answers which
    /// that changes.
    pub(super) fn name_in(&self, project: &mut ProjectSnapshot) -> Result<HashSet<PathBuf>> {
        let mut named = HashSet::new();
        if self.is_empty() {
            return Ok(named);
        }
        for (path, entry) in &mut project.entries {
            if let SnapshotEntry::File(store) = entry
                && is_store_path(path)
                && let Some(renamed) = self.named_in_store(store)?
            {
                *store = renamed.into();
                named.insert(path.clone());
            }
        }
        Ok(named)
    }

    /// Has `values` name those that moved so, and answers whether they did not.
    pub(super) fn name_in_values(&self, values: &mut Map<String, Value>) -> bool {
        rewrite_moved_references(values, &self.moved, is_to_moved(&self.taken))
    }

    /// `store` naming those instances so, where it did not.
    pub(crate) fn named_in_store(&self, store: &[u8]) -> Result<Option<Vec<u8>>> {
        let any = self.services.iter().map(|service| vec![service.clone()]);
        if !holds_any_string_set(store, &any.collect::<Vec<_>>()) {
            return Ok(None);
        }
        let (mut document, mut stored) = decode_for_property_edit(store)?;
        materialize_referrers(&mut document, &mut stored, &self.services)?;
        // The files can name one where they moved it after the last sync.
        let by_id = NamedById::of(&document.instances, &self.taken, &self.placed);
        let is_it = is_to_moved(&self.taken);
        let mut renamed = false;
        for row in &mut document.instances {
            for values in [&mut row.properties, &mut row.attributes] {
                renamed |= by_id.refer(values);
                renamed |= rewrite_moved_references(values, &self.moved, &is_it);
            }
        }
        renamed.then(|| stored.encode(&document)).transpose()
    }
}

fn store_in<'a>(side: &'a ProjectSnapshot, path: &Path) -> Option<&'a [u8]> {
    match side.entries.get(path).filter(|_| is_store_path(path))? {
        SnapshotEntry::File(store) => Some(store),
        _ => None,
    }
}

/// A store that a push sent parts of, as the files have it without those.
pub(super) struct BeforeParts {
    held: Arc<Store>,
    store: Arc<Store>,
    /// As the last sync has it.
    last: Option<Arc<Store>>,
    /// The new instances that stay as they hold one that nobody sent.
    lacked: BTreeSet<String>,
}

impl BeforeParts {
    /// Of the store `held` at `path`, which both sides hold as the first of
    /// `synced` with the `parts` and held as the second before. Studio had none
    /// of those where no sync has the store.
    fn of(
        path: &Path,
        (held, synced): (&Arc<Store>, Option<[&Arc<Store>; 2]>),
        parts: &SentParts,
    ) -> Result<Self> {
        let [is, was] = match synced {
            Some(synced) => synced.map(Arc::clone),
            None => {
                let sent = sent_rows(parts, path, held)?;
                let sent = sent.keys().map(|id| (*id).clone()).collect();
                [Arc::clone(held), Arc::clone(held).without(&sent)?]
            }
        };
        let [rows, was_rows, is_rows] = [held.rows()?, was.rows()?, is.rows()?];
        let new = gone_between(is_rows, was_rows);
        let (mut unsent, mut lacked) = (AHashSet::new(), BTreeSet::new());
        let own = rows.at.keys().filter(|id| !is_rows.at.contains_key(*id));
        for id in own.filter(|_| !new.is_empty()) {
            unsent.insert(id.clone());
            for above in std::iter::successors(rows.parent(id), |above| rows.parent(above)) {
                if new.contains(above) && unsent.insert(above.clone()) {
                    lacked.insert(above.clone());
                }
            }
        }
        Ok(Self {
            held: Arc::clone(held),
            store: with_change(held, [&is, &was], (None, &unsent))?,
            last: synced.map(|_| was),
            lacked,
        })
    }

    pub(super) fn is_synced(&self) -> bool {
        self.last.is_some()
    }

    /// The store, what of it Studio had otherwise by what the push `found`, and
    /// where. The store itself says that where the push changed Studio alone.
    pub(super) fn with_own(
        self,
        found: &FoundValues,
    ) -> Result<(Vec<u8>, OwnOfStore, Vec<String>)> {
        let last = self.last.as_ref();
        let last = last.filter(|last| last.bytes != self.store.bytes);
        let mut own = own_values_found(last, &self.store, found)?;
        let places = places_of(&self.store, &own)?;
        if self.held.bytes == self.store.bytes && !own.values.is_empty() {
            let store = with_values(&self.store.bytes, &own.values)?;
            return Ok((store, OwnOfStore::default(), places));
        }
        own.lacked = self.lacked;
        Ok((self.store.bytes.to_vec(), own, places))
    }
}

/// The stores among `paths` with the folder of the scripts of each, the
/// innermost first.
pub(crate) fn script_folders<'a>(
    root: &Path,
    paths: impl IntoIterator<Item = &'a PathBuf>,
) -> Vec<(&'a PathBuf, PathBuf)> {
    let stores = paths.into_iter().filter(|path| is_store_path(path));
    let mut folders = (stores.collect::<BTreeSet<_>>().into_iter())
        .filter_map(|store| {
            let folder = storage::source_directory(&root.join(store));
            Some((store, folder.strip_prefix(root).ok()?.to_path_buf()))
        })
        .collect::<Vec<_>>();
    folders.sort_by_key(|(_, folder)| std::cmp::Reverse(folder.components().count()));
    folders
}

/// The stores among `paths` whose scripts stand in the `folders` or above them:
/// all where one of the folders is of none.
fn stores_of_folders<'a>(
    root: &Path,
    paths: impl IntoIterator<Item = &'a PathBuf>,
    folders: &[&PathBuf],
) -> Vec<&'a PathBuf> {
    let mut stores = script_folders(root, paths);
    let holds = |at: &Path, folder: &Path| at.starts_with(folder) || folder.starts_with(at);
    let is_known = |folder: &&PathBuf| stores.iter().any(|(_, at)| holds(at, folder));
    if folders.iter().all(is_known) {
        stores.retain(|(_, at)| folders.iter().any(|folder| holds(at, folder)));
    }
    stores.into_iter().map(|(store, _)| store).collect()
}

/// The stores whose scripts may have moved: as both sides held them, as they
/// do now, and as the files do.
type MovedScripts<'a> = BTreeMap<&'a PathBuf, [Option<Arc<Store>>; 3]>;

/// The scripts of a store by their ids: the file each goes by, and the one
/// that holds it, which another tool may have written in the other form.
type ScriptFiles = HashMap<String, [PathBuf; 2]>;

fn script_files(names: HashMap<String, PathBuf>, holds: impl Fn(&Path) -> bool) -> ScriptFiles {
    let mut files = paths_as_held(names.clone(), holds);
    (names.into_iter())
        .filter_map(|(id, name)| Some((files.remove(&id)?, id, name)))
        .map(|(file, id, name)| (id, [name, file]))
        .collect()
}

/// The file of a script that goes by `name`, as the first of `sides` that has
/// it there holds it.
fn file_in_place<const N: usize>(name: &Path, sides: [Option<&[PathBuf; 2]>; N]) -> PathBuf {
    let held = sides.into_iter().flatten().find(|[known, _]| known == name);
    held.map_or(name, |[_, file]| file).to_path_buf()
}

/// Puts each script of the stores `moving` where its store has it now, with
/// the text it was `sent` with or the one it had.
fn settle_scripts(
    files: &SyncedFiles,
    root: &Path,
    (moving, sent): (MovedScripts<'_>, &BTreeMap<&PathBuf, &PublishEntryState>),
    settled: &mut SettledFiles,
) -> Result<()> {
    let scripts = |path: &PathBuf, store: Option<Arc<Store>>, holds: &dyn Fn(&Path) -> bool| {
        let names = store.map(|store| store.scripts(root, path)).transpose()?;
        anyhow::Ok(script_files(names.unwrap_or_default(), holds))
    };
    let _span = crate::app::profile::span("moved scripts settled");
    let mut was = ScriptFiles::new();
    let mut is = Vec::new();
    for (path, [before, both, now]) in moving {
        let synced = |path: &Path| files.hashes.contains_key(path);
        was.extend(scripts(path, before, &synced)?);
        let now = scripts(path, now, &|path| root.join(path).is_file())?;
        let sent = now.values().filter(|[_, script]| sent.contains_key(script));
        settled.extend(sent.map(|[_, script]| (script.clone(), None)));
        is.push((scripts(path, both, &|_| true)?, now));
    }
    settled.extend(was.values().map(|[_, script]| (script.clone(), None)));
    for (is, now) in is {
        for (id, [name, _]) in is {
            let held = was.get(&id);
            let text = held.and_then(|[_, script]| files.hashes.get(script));
            let file = now.get(&id).map(|[_, file]| file);
            let sent = file.and_then(|file| publish_digest(sent.get(file).copied()));
            let script = file_in_place(&name, [held, now.get(&id)]);
            // Studio makes a new script without a text.
            let empty = held.is_none().then(|| sha256_hex(b""));
            let sent = sent.map(str::to_owned).or(text.cloned());
            settled.insert(script, sent.or(empty));
        }
    }
    Ok(())
}

/// The versions of the store at `path`, which holds `now` and which the
/// command changed from the first of `sides` to the second, or sent as it
/// stands.
fn versions_of(
    files: &SyncedFiles,
    root: &Path,
    path: &Path,
    (sides, now): (Option<&Sides>, Option<Vec<u8>>),
) -> Result<Taken> {
    let base = files.kept(path);
    let Some(now) = now else {
        return Ok(Taken::Changed(Versions {
            base: base.map(Store::of),
            before: None,
            after: None,
            moves_scripts: true,
        }));
    };
    let now_held = held(&now).0;
    let (before, after) = match sides {
        Some([before, Some(after)]) => (before.as_ref(), after),
        _ => (Some(&now_held), &now_held),
    };
    let Some(base) = base else {
        if before.is_some() || files.hashes.contains_key(path) {
            return Ok(Taken::Untold(Some(Store::of(now))));
        }
        return Ok(Taken::Changed(Versions {
            base: None,
            before: None,
            after: Some(Store::of(now)),
            moves_scripts: true,
        }));
    };
    let base_held = held(&base).0;
    if base_held == *after {
        return Ok(Taken::Nothing(Store::of(base)));
    }
    let worked_on = before != Some(&base_held);
    let entries = if *after == now_held && (!worked_on || before == Some(&now_held)) {
        Vec::new()
    } else {
        committed_entries(root)?
    };
    let pieces = KeptPieces::of(&entries);
    let whole = |held: &_| match held {
        held if *held == now_held => Some(now.clone()),
        held => pieces.whole(held, Some(now.as_slice())),
    };
    let (after, before) = (whole(after), before.filter(|_| worked_on).map(whole));
    let base = Store::of(base);
    let beside = |store| Store::beside(store, std::slice::from_ref(&base));
    Ok(after
        .filter(|_| before != Some(None) && (before.is_some() || !worked_on))
        .map_or(Taken::Untold(None), |after| {
            Taken::Changed(Versions {
                before: before.flatten().map(beside),
                after: Some(beside(after)),
                base: Some(base.clone()),
                moves_scripts: worked_on,
            })
        }))
}

/// The files below `paths` that `after`, the last sync, says otherwise than the
/// one `before`, but for those that somebody wrote since and `texts` has not
/// as they were.
pub(super) fn files_after(
    (root, paths): (&Path, &[PathBuf]),
    [before, after]: [&SyncedFiles; 2],
    mut texts: HashMap<PathBuf, Vec<u8>>,
) -> Result<HashMap<PathBuf, Vec<u8>>> {
    let within = ScopeSet::new(paths);
    let mut files = HashMap::new();
    for (path, digest) in after.hashes.iter() {
        if before.hashes.get(path) == Some(digest) || !within.contains(path) {
            continue;
        }
        let bytes = if is_store_path(path) {
            after.kept(path).map(Vec::from)
        } else {
            let text = match texts.remove(path) {
                Some(text) => Some(text),
                None => read_file_if_present(&root.join(path))?,
            };
            (text.into_iter().chain([Vec::new()])).find(|bytes| sha256_hex(bytes) == *digest)
        };
        files.extend(bytes.map(|bytes| (path.clone(), bytes)));
    }
    Ok(files)
}

/// The files `project` below `paths`, which Studio held when `before` was the
/// last sync, as it holds them once `after` is: that sync knows what Studio
/// took since, and `files` what `files_after` found. Fails where Studio does
/// not hold what the files say: a push verified neither that store nor that
/// script where `is_verified` says so, and leaves some values alone. Gives the
/// stores that changed too.
pub(super) fn baseline_after(
    mut project: ProjectSnapshot,
    (root, paths): (&Path, &[PathBuf]),
    [before, after]: [&SyncedFiles; 2],
    mut files: HashMap<PathBuf, Vec<u8>>,
    is_verified: impl Fn(&Path) -> bool,
) -> Result<(ProjectSnapshot, StoreSides)> {
    let within = ScopeSet::new(paths);
    let mut sides = StoreSides::new();
    let [then, now] = [before, after].map(|files| &files.hashes);
    let changed = then.keys().chain(now.keys());
    let changed = changed.filter(|path| then.get(*path) != now.get(*path) && within.contains(path));
    let mut held = BTreeMap::new();
    for path in changed.collect::<BTreeSet<_>>() {
        let digest = match project.entries.get(path) {
            Some(SnapshotEntry::File(bytes)) => Some(bytes.sha256().to_owned()),
            Some(SnapshotEntry::Symlink { .. }) => Some("link".into()),
            Some(SnapshotEntry::Directory) | None => None,
        };
        if digest.as_ref() == now.get(path) {
            continue;
        }
        if digest.as_ref() != then.get(path) {
            bail!("{}: Studio had a change of its own there", path.display());
        }
        held.insert(path, project.entries.remove(path));
    }
    let texts = held.values().flatten().filter_map(|entry| match entry {
        SnapshotEntry::File(bytes) => Some((bytes.sha256().to_owned(), bytes)),
        _ => None,
    });
    let texts = texts.collect::<HashMap<_, _>>();
    for (path, was) in &held {
        let is_store = is_store_path(path);
        let Some(digest) = now.get(*path) else {
            if is_store {
                bail!("{}: the store is gone", path.display());
            }
            continue;
        };
        let moved = texts.get(digest).filter(|_| !is_store);
        if moved.is_none() && !is_verified(path) {
            bail!("{}: the push did not verify it", path.display());
        }
        let bytes = moved.map(|bytes| bytes.to_vec());
        let bytes = bytes.or_else(|| files.remove(*path));
        let bytes = bytes.with_context(|| format!("{}: its text is lost", path.display()))?;
        if is_store {
            let Some(SnapshotEntry::File(was)) = was else {
                bail!("{}: the store is new", path.display());
            };
            let stores = store_sides([was, &bytes]);
            if let Some(row) = left_alone_between(&stores)? {
                bail!("{}: a push leaves values of {row} alone", path.display());
            }
            sides.insert((*path).clone(), stores);
        }
        (project.entries).insert((*path).clone(), SnapshotEntry::file(bytes));
    }
    for path in held.keys() {
        let folders = path.ancestors().skip(1);
        for folder in folders.take_while(|folder| within.contains(folder)) {
            if project.entries.below(folder).next().is_some() {
                let folder = folder.to_path_buf();
                project.entries.or_insert(folder, SnapshotEntry::Directory);
            } else if !root.join(folder).is_dir() {
                project.entries.remove(folder);
            }
        }
    }
    for folder in folders_gone_with_instances(root, &project, &sides)? {
        project.entries.remove(&folder);
    }
    Ok((project, sides))
}

/// The folders without a file in `project` that are gone from the disk along
/// with their instances or those above, which a change of the stores removed or
/// moved. Of another that is gone no push told yet.
fn folders_gone_with_instances(
    root: &Path,
    project: &ProjectSnapshot,
    sides: &StoreSides,
) -> Result<Vec<PathBuf>> {
    let is_folder = |entry: &SnapshotEntry| *entry == SnapshotEntry::Directory;
    let mut gone = Vec::new();
    for (store, folder) in script_folders(root, sides.keys()) {
        let empty = project.entries.below(&folder).filter(|(path, entry)| {
            is_folder(entry)
                && project
                    .entries
                    .below(path)
                    .all(|(_, entry)| is_folder(entry))
                && !root.join(path).exists()
        });
        let empty = empty.map(|(path, _)| path).collect::<Vec<_>>();
        if empty.is_empty() {
            continue;
        }
        let names = empty.iter().flat_map(|path| path.iter());
        let names = names
            .filter_map(|name| name.to_str())
            .collect::<HashSet<_>>();
        let places = |store: &Store| {
            let rows = store.rows()?;
            let named = (rows.document.instances.iter())
                .filter(|row| names.contains(&*sanitized_name(&row.name)));
            let places = named.map(|row| {
                let names = rows.names(&row.settings_id);
                let names = names.into_iter().skip(1).map(sanitized_name);
                names.fold(folder.clone(), |path, name| path.join(&*name))
            });
            anyhow::Ok(places.collect::<HashSet<_>>())
        };
        let [then, now] = &sides[store];
        let (then, now) = (places(then)?, places(now)?);
        let went = |path: &Path| then.contains(path) && !now.contains(path);
        let empty = empty.into_iter().filter(|path| path.ancestors().any(went));
        gone.extend(empty.cloned());
    }
    Ok(gone)
}

/// Stores of the files that changed, each as it was and as it is.
pub(super) type StoreSides = HashMap<PathBuf, [Arc<Store>; 2]>;

pub(super) fn store_sides([was, now]: [&[u8]; 2]) -> [Arc<Store>; 2] {
    let was = Store::of(was.to_vec());
    let now = Store::beside(now.to_vec(), std::slice::from_ref(&was));
    [was, now]
}

/// The store `held`, which Studio had for the files' `was`, with what made
/// `now` of that, in the order Studio has once it `took` it.
pub(super) fn studio_store_after(
    held: &[u8],
    sides: [&[u8]; 2],
    took: (&Path, &studio_order::Took),
) -> Result<Vec<u8>> {
    let [was, now] = &store_sides(sides);
    let held = Store::beside(held.to_vec(), std::slice::from_ref(was));
    store_after(&held, [was, now], &AHashSet::new(), Some(took))
}

/// What both sides hold of a store once Studio took of its change from `last` to
/// `now` what `args` ask for: the values they name, or all but the instances
/// that went. `None` where that is all of it.
pub(super) fn part_of_change(
    [last, now]: [&SnapshotEntry; 2],
    args: &PushEditorChangesArgs,
) -> Result<Option<FileBytes>> {
    let (SnapshotEntry::File(held), SnapshotEntry::File(edited)) = (last, now) else {
        bail!("a store is a file");
    };
    let named = EditorPropertyFilter::from_args(args)?.property_names;
    if named.is_empty() {
        let sides = store_sides([held, edited]);
        let gone = gone_between(sides[0].rows()?, sides[1].rows()?);
        return (!gone.is_empty())
            .then(|| store_after(&sides[0], sides.each_ref(), &gone, None).map(FileBytes::from))
            .transpose();
    }
    let database = rbx_reflection_database::get()?;
    let [was, is] = instances_apart(Some(last), now)?;
    let was = was.iter().map(|(row, _)| (row.settings_id.as_str(), row));
    let was = was.collect::<HashMap<_, _>>();
    let mut values = BTreeMap::new();
    for (row, _) in &is {
        let Some(was) = was.get(row.settings_id.as_str()) else {
            continue;
        };
        for name in row.properties.keys().chain(was.properties.keys()) {
            let logical = rbx_logical_property_name(database, &row.class_name, name);
            let is_named = |name: &str| named.contains(&name.to_ascii_lowercase());
            if is_named(name) || logical.is_some_and(is_named) {
                let value = row.properties.get(name).cloned();
                values.insert((row.settings_id.clone(), name.clone()), value);
            }
        }
    }
    let part = FileBytes::from(with_values(held, &values)?);
    let rest = instances_apart(Some(&SnapshotEntry::File(part.clone())), now)?;
    Ok(rest.iter().any(|rows| !rows.is_empty()).then_some(part))
}

/// The store `last` with what makes `now` of it, but for the instances `ids`.
/// What stands below one of them that is new goes with it, and what holds one
/// of them stays. `None` where these are as they were.
pub(super) fn without_changes_of(
    [last, now]: [&FileBytes; 2],
    ids: &HashSet<String>,
) -> Result<Option<FileBytes>> {
    if ids.is_empty() || last == now {
        return Ok(None);
    }
    let sides = store_sides([last, now]);
    let mut unsent = edited_between(sides.each_ref())?;
    unsent.retain(|id| ids.contains(id));
    if unsent.is_empty() {
        return Ok(None);
    }
    let [then, now] = [sides[0].rows()?, sides[1].rows()?];
    let is_new = |id: &String| unsent.contains(id) && then.get(id).is_none();
    let below = (now.at.keys())
        .filter(|id| std::iter::successors(now.parent(id), |id| now.parent(id)).any(is_new));
    let above = (unsent.iter())
        .flat_map(|id| std::iter::successors(then.parent(id), |id| then.parent(id)))
        .filter(|id| now.get(id).is_none());
    let beside = below.chain(above).cloned().collect::<Vec<_>>();
    unsent.extend(beside);
    store_after(&sides[0], sides.each_ref(), &unsent, None).map(|both| Some(both.into()))
}

/// The rows of the store `document` that the push `args` chose by their ids, with
/// what they hold where all of it goes, and those of them and of what holds them.
pub(super) fn chosen_rows(
    document: &SettingsBytecode,
    args: &PushEditorChangesArgs,
) -> Result<[HashSet<usize>; 2]> {
    let filter = EditorPropertyFilter::from_args(args)?;
    let service = bytecode_service_name(document, Path::new(""), "");
    let (mut chosen, above) = editor_target_indices(document, &service, &filter, &[]);
    if filter.property_names.is_empty() && !args.exact_target_ids {
        let children = settings_children_by_parent(document);
        let mut below = Vec::new();
        for row in &chosen {
            collect_settings_subtree_preorder(&children, *row, &mut below);
        }
        chosen.extend(below);
    }
    Ok([chosen, above])
}

/// What a push of instances chosen by their ids goes by in a store.
pub(super) struct ChosenPart {
    /// What both sides hold after it, where that is not all the files changed.
    pub(super) both: Option<FileBytes>,
    /// The last sync with these instances as Studio has them, over which the
    /// files' go.
    pub(super) last: Vec<u8>,
    /// What of them Studio had changed itself.
    pub(super) places: Vec<String>,
}

impl ChosenPart {
    /// Of a store that the files changed from `last` to `now` and Studio to
    /// `studio`.
    pub(super) fn of(
        [last, now, studio]: [&[u8]; 3],
        args: &PushEditorChangesArgs,
    ) -> Result<Self> {
        let [last, now] = store_sides([last, now]);
        let studio = Store::beside(studio.to_vec(), std::slice::from_ref(&last));
        let [then, is, has] = [last.rows()?, now.rows()?, studio.rows()?];
        let id = |row: usize| &is.document.instances[row].settings_id;
        let filter = EditorPropertyFilter::from_args(args)?;
        let service = bytecode_service_name(&is.document, Path::new(""), "");
        let [chosen, above] = chosen_rows(&is.document, args)?;
        // One goes with what holds it where a side lacks that.
        let lacks = |row: &usize| [then, has].iter().any(|side| side.get(id(*row)).is_none());
        let chosen = chosen.into_iter().chain(above.into_iter().filter(lacks));
        // What the files moved to another service is no longer in their store.
        let left = (then.at.keys())
            .filter(|id| is.get(id).is_none() && filter.includes_instance_in(&service, id));
        let chosen = chosen.map(|row| id(row).clone()).chain(left.cloned());
        let chosen = chosen.collect::<AHashSet<_>>();
        let named = filter.property_names;
        let of_side = |side: &Arc<Store>| {
            let (mine, others) = edited_between([&last, side])?
                .into_iter()
                .partition::<AHashSet<_>, _>(|id| chosen.contains(id));
            let values = values_apart([&last, side, &now], &mine, &named)?;
            anyhow::Ok((mine, others, values))
        };
        let (_, others, values) = of_side(&now)?;
        let both = match named.is_empty() {
            true => store_after(&last, [&last, &now], &others, None)?,
            false => with_values(&last.bytes, &values)?,
        };
        let both = Store::beside(both, std::slice::from_ref(&now));
        let is_all = edited_between([&both, &now])?.is_empty();
        let (mine, others, values) = of_side(&studio)?;
        let own = OwnOfStore {
            values,
            ..OwnOfStore::default()
        };
        let mut places = places_of(&last, &own)?;
        let mut before = Arc::clone(&last);
        if named.is_empty() {
            let stays = |id: &&String| {
                let above = then.parent(id);
                above.is_none_or(|above| !mine.contains(above) || has.get(above).is_some())
            };
            let moved = mine.iter().filter(|id| then.get(id).is_some());
            let moved = moved
                .filter(|id| ![then.place(id), is.place(id)].contains(&has.place(id)))
                .filter(stays);
            places.extend(moved.map(|id| then.names(id).join(".")));
            let none = HashSet::new();
            let sent = mine.iter().map(|id| (id, Some(&none))).collect();
            before = with_change(&last, [&last, &studio], (Some(&sent), &others))?;
        }
        places.sort();
        Ok(Self {
            both: (!is_all).then(|| both.bytes.clone()),
            last: with_values(&before.bytes, &own.values)?,
            places,
        })
    }
}

/// The values that `side` has otherwise than `last` and `now` of what the
/// instances `ids` hold there: those `named`, or all.
fn values_apart(
    [last, side, now]: [&Arc<Store>; 3],
    ids: &AHashSet<String>,
    named: &HashSet<String>,
) -> Result<BTreeMap<(String, String), Option<Value>>> {
    let database = rbx_reflection_database::get()?;
    let (was, is) = (last.values_of(ids)?, now.values_of(ids)?);
    let mut values = BTreeMap::new();
    for (id, held) in side.values_of(ids)? {
        let (class, was) = (&held.class_name, was.get(&id));
        let is_named = |name: &str| named.contains(&name.to_ascii_lowercase());
        let is_meant = |name: &&String| {
            named.is_empty()
                || is_named(name)
                || rbx_logical_property_name(database, class, name).is_some_and(is_named)
        };
        let stated = was.into_iter().chain(is.get(&id));
        let stated = stated.flat_map(|row| {
            let attributes = row.attributes.keys().map(|name| format!("@{name}"));
            let properties = row.properties.keys().filter(is_meant).cloned();
            properties.chain(attributes.filter(|_| named.is_empty()))
        });
        for name in stated.collect::<BTreeSet<_>>() {
            let there = value_of(&held, &name);
            let is_known = there.is_some() || !capture_may_omit(class, &name);
            let was = was.and_then(|row| value_of(row, &name));
            let wanted = is.get(&id).and_then(|row| value_of(row, &name));
            let is_wanted = !Arc::ptr_eq(side, now) && values_equal(class, &name, wanted, there);
            if is_known && !is_wanted && !values_equal(class, &name, was, there) {
                values.insert((id.clone(), name), there.cloned());
            }
        }
    }
    Ok(values)
}

/// `studio_store_after` without the instances `unsent`.
fn store_after(
    held: &Arc<Store>,
    sides: [&Arc<Store>; 2],
    unsent: &AHashSet<String>,
    took: Option<(&Path, &studio_order::Took)>,
) -> Result<Vec<u8>> {
    let after = with_change(held, sides, (None, unsent))?;
    if same_structure_frame(&held.bytes, &after.bytes) {
        return Ok(after.bytes.to_vec());
    }
    let took = took.unwrap_or((Path::new(""), studio_order::Took::PUSH));
    let stores = [held, &after].map(|store| store.bytes.as_slice());
    let ordered = studio_order::stood_behind(stores, Some(&sides[1].rows()?.at), took)?;
    Ok(ordered.unwrap_or_else(|| after.bytes.to_vec()))
}

/// `edits_beside_own_changes` where all three hold the same instances at the
/// same places, by those the edits gave other values alone.
pub(super) fn values_beside_own_changes(
    [was, now, held]: [&[u8]; 3],
) -> Result<Option<Option<Vec<u8>>>> {
    if !same_structure_frame(was, held) {
        return Ok(None);
    }
    let Some(unlike) = values_unlike(was, now)? else {
        return Ok(None);
    };
    if was == held {
        return Ok(Some(Some(now.to_vec())));
    }
    let structure = SettingsBytecode::held_structure(was)?;
    let instances = &structure.instances;
    let rows = unlike.into_keys().collect::<Vec<_>>();
    let read = |side: &[u8]| rows_as_whole(instances, instances_at(side, instances, &rows)?, false);
    let [stood, stands, holds] = [was, now, held].map(read);
    let (stood, stands, holds) = (stood?, stands?, holds?);
    let mut after = holds.clone();
    for (at, after) in after.iter_mut().enumerate() {
        if !values_edited_alike([&stood[at], &stands[at], &holds[at]]) {
            return Ok(Some(None));
        }
        let (was, now) = (&stood[at], &stands[at]);
        take_changes(&mut after.properties, &was.properties, &now.properties);
        take_changes(&mut after.attributes, &was.attributes, &now.attributes);
    }
    let after = with_values_at(held, &structure, &rows, [&holds, &after])?;
    Ok(Some(Some(after)))
}

/// Whether Studio `held` an instance as it was wherever an edit made it what
/// it is now.
fn values_edited_alike([was, now, held]: [&SettingsBytecodeInstance; 3]) -> bool {
    let edited = |row: &SettingsBytecodeInstance| {
        let mut row = row.clone();
        (row.properties).retain(|name, _| was.properties.get(name) != now.properties.get(name));
        (row.attributes).retain(|name, _| was.attributes.get(name) != now.attributes.get(name));
        row
    };
    instance_values_equal(None, &edited(was), &edited(held))
}

/// `studio_store_after`, or `None` where an edit concerns what Studio holds
/// another way, takes a place or what is above an instance of Studio's own, or
/// has two instances hold each other.
pub(super) fn edits_beside_own_changes(sides: [&[u8]; 3]) -> Result<Option<Vec<u8>>> {
    if let Some(after) = values_beside_own_changes(sides)? {
        return Ok(after);
    }
    let [was, now, held] = sides;
    let sides = store_sides([was, now]);
    let [was, now] = &sides;
    let studio = Store::beside(held.to_vec(), std::slice::from_ref(was));
    let ids = edited_between([was, now])?;
    let [then, is, has] = [was.rows()?, now.rows()?, studio.rows()?];
    let [stood, stands, holds] = [was, now, &studio].map(|store| store.values_of(&ids));
    let (stood, stands, holds) = (stood?, stands?, holds?);
    let alike = |id: &String| {
        let (Some(was), Some(held)) = (stood.get(id), holds.get(id)) else {
            return !stood.contains_key(id) && !holds.contains_key(id);
        };
        then.place(id) == has.place(id)
            && match stands.get(id) {
                Some(now) => values_edited_alike([was, now, held]),
                None => instance_values_equal(None, was, held),
            }
    };
    let taken = (ids.iter().filter(|id| then.place(id) != is.place(id)))
        .filter_map(|id| is.place(id).map(|[name, _, parent]| (parent, name)))
        .collect::<AHashSet<_>>();
    let is_there = |id: &String| has.at.contains_key(id) || !then.at.contains_key(id);
    let gone = gone_between(then, is);
    let is_clear = |own: &&String| {
        let [name, _, parent] = has.place(own).unwrap_or_default();
        let mut above = std::iter::successors(parent, |id| has.parent(id));
        !taken.contains(&(parent, name)) && !above.any(|id| gone.contains(id))
    };
    let parent_after = |id: &String| match then.place(id) == is.place(id) {
        true => has.parent(id),
        false => is.parent(id),
    };
    // What the files moved below one that Studio moved below it has no place.
    let has_place = |id: &String| {
        let mut above = AHashSet::new();
        std::iter::successors(Some(id), |id| parent_after(id)).all(|id| above.insert(id))
    };
    let mut of_studio = (has.at.keys()).filter(|id| then.place(id) != has.place(id));
    let is_apart = ids.iter().all(alike)
        && ids.iter().all(has_place)
        && (taken.iter().filter_map(|(parent, _)| *parent)).all(is_there)
        && (taken.is_empty() && gone.is_empty() || of_studio.all(|own| is_clear(&own)));
    if !is_apart {
        return Ok(None);
    }
    let after = with_change(&studio, [was, now], (None, &AHashSet::new()))?;
    Ok(Some(after.bytes.to_vec()))
}

/// The class of an instance that a push which made the store `now` of `was`
/// does not leave in Studio as `now` has it: it sends no PackageLink and not
/// the viewport's camera, a script's file is named after its RunContext, and
/// the engine has values of its own.
pub(super) fn left_alone_between([was, now]: &[Arc<Store>; 2]) -> Result<Option<String>> {
    let [then, is] = [was.rows()?, now.rows()?];
    let mut ids = edited_between([was, now])?;
    let classes = ids.iter().filter_map(|id| is.get(id));
    let mut classes = classes.map(|instance| instance.class_name.as_str());
    if let Some(class) = classes.find(|class| matches!(*class, "PackageLink" | "Camera")) {
        return Ok(Some(class.into()));
    }
    ids.retain(|id| then.at.contains_key(id) && is.at.contains_key(id));
    let (stood, stands) = (was.values_of(&ids)?, now.values_of(&ids)?);
    let database = rbx_reflection_database::get()?;
    let is_left = |was: &SettingsBytecodeInstance, now: &SettingsBytecodeInstance| {
        let class = now.class_name.as_str();
        // Studio holds a Decal's ColorMapContent as its TextureContent.
        let (map, texture) = ("ColorMapContent", "TextureContent");
        let mirrored = crate::settings::equivalence::reconciliation_property_is_engine_mirror(
            database, class, map,
        );
        if mirrored
            && now.properties.contains_key(map)
            && now.properties.get(map) != now.properties.get(texture)
        {
            return true;
        }
        let service = now.parent_index.is_none().then(|| now.name.clone());
        let mut names = was.properties.keys().chain(now.properties.keys());
        names.any(|name| {
            let logical = rbx_logical_property_name(database, class, name).unwrap_or(name);
            was.properties.get(name) != now.properties.get(name)
                && (logical.eq_ignore_ascii_case("Source")
                    || logical
                        .eq_ignore_ascii_case(crate::editor::paths::SOURCE_PATH_CONTEXT_PROPERTY)
                    || is_externally_managed_editor_property(
                        &now.name,
                        class,
                        service.as_slice(),
                        logical,
                    )
                    || crate::editor::review::is_engine_managed_editor_property(
                        class, logical, database,
                    ))
        })
    };
    let left = stands.iter().find(|(id, now)| {
        let was = &stood[*id];
        was.class_name == now.class_name && is_left(was, now)
    });
    Ok(left.map(|(_, now)| now.class_name.clone()))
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

/// The files of the scripts that a push has to leave out with what the files
/// changed in `store` since the `last` sync: what holds them has another place
/// or name in Studio, or is not there, and so has the script itself. Where one
/// had its file elsewhere, that one too.
pub(super) fn scripts_placed_by(
    store: &Path,
    [last, files]: [&ProjectSnapshot; 2],
) -> Result<Vec<PathBuf>> {
    let held = |side: &ProjectSnapshot| match side.entries.get(store) {
        Some(SnapshotEntry::File(bytes)) => Some(Store::of(bytes.clone())),
        _ => None,
    };
    let (Some(was), Some(now)) = (held(last), held(files)) else {
        return Ok(Vec::new());
    };
    let (was, now) = (was.rows()?, now.rows()?);
    // A new script goes to Studio by its file, and what is new below it.
    let stands = |id: &String| {
        let above = std::iter::successors(Some(id), |id| now.parent(id));
        let new = |id: &&String| {
            was.get(id).is_none()
                && now
                    .get(id)
                    .is_some_and(|row| is_lua_source_class(&row.class_name))
        };
        let mut known = above.skip_while(new);
        known.next().is_none_or(|id| was.names(id) == now.names(id))
    };
    let mut before = script_paths_by_settings_id(&last.entries, store)?;
    let mut placed = Vec::new();
    for (id, file) in script_paths_by_settings_id(&files.entries, store)? {
        if !stands(&id) {
            placed.push(file);
            placed.extend(before.remove(&id));
        }
    }
    placed.sort();
    placed.dedup();
    Ok(placed)
}

/// A store as its file holds it, read once.
pub(super) struct Store {
    pub(super) bytes: FileBytes,
    rows: OnceLock<Rows>,
    like: Vec<Arc<Store>>,
}

/// The files that the scripts of a store go by, by their ids, where it is the
/// one at `path` of the project at `root`.
pub(crate) fn script_paths_in(
    store: Vec<u8>,
    root: &Path,
    path: &Path,
) -> Result<HashMap<String, PathBuf>> {
    Store::of(store).scripts(root, path)
}

impl Store {
    fn of(bytes: impl Into<FileBytes>) -> Arc<Self> {
        Self::beside(bytes, &[])
    }

    /// The store of `bytes`, which may hold the same instances as one of `like`.
    fn beside(bytes: impl Into<FileBytes>, like: &[Arc<Self>]) -> Arc<Self> {
        Arc::new(Self {
            bytes: bytes.into(),
            rows: OnceLock::new(),
            like: like.to_vec(),
        })
    }

    /// Its instances, without their values.
    fn rows(&self) -> Result<&Rows> {
        if self.rows.get().is_none() {
            let mut like = self.like.iter();
            let rows = match like.find(|like| same_structure_frame(&like.bytes, &self.bytes)) {
                Some(like) => like.rows()?.clone(),
                None => {
                    let _span = crate::app::profile::span("store instances read");
                    let (document, at) = SettingsBytecode::held_rows(&self.bytes)?;
                    Rows { document, at }
                }
            };
            _ = self.rows.set(rows);
        }
        self.rows.get().context("The rows were just read")
    }

    /// Those alone, where none is looked for by its id.
    fn document(&self) -> Result<Arc<SettingsBytecode>> {
        match self.rows.get() {
            Some(rows) => Ok(Arc::clone(&rows.document)),
            None => SettingsBytecode::held_structure(&self.bytes),
        }
    }

    /// The instances at `rows` with their values.
    fn values(&self, rows: &[usize]) -> Result<Vec<SettingsBytecodeInstance>> {
        let instances = &self.document()?.instances;
        rows_as_whole(
            instances,
            instances_at(&self.bytes, instances, rows)?,
            false,
        )
    }

    /// Its scripts by their ids, each with the file it goes by where the store
    /// is the one at `path` of the project at `root`.
    fn scripts(&self, root: &Path, path: &Path) -> Result<HashMap<String, PathBuf>> {
        let instances = &self.rows()?.document.instances;
        let is_script = |row: &usize| is_lua_source_class(&instances[*row].class_name);
        let scripts = (0..instances.len()).filter(is_script).collect::<Vec<_>>();
        if scripts.is_empty() {
            return Ok(HashMap::new());
        }
        let mut document = self.rows()?.document.bare();
        for (row, script) in scripts.iter().zip(self.values(&scripts)?) {
            document.instances[*row] = script;
        }
        let store = root.join(path);
        let service = bytecode_service_name(&document, &store, "");
        let folder = storage::source_directory(&store);
        let files = selected_editor_source_paths(&document, &service, &folder, &scripts);
        let files = scripts.iter().zip(files).filter_map(|(row, file)| {
            let file = file?.strip_prefix(root).ok()?.to_path_buf();
            Some((document.instances[*row].settings_id.clone(), file))
        });
        Ok(files.collect())
    }

    /// The ones named by `ids`, by their id.
    fn values_of<'a>(
        &self,
        ids: impl IntoIterator<Item = &'a String>,
    ) -> Result<HashMap<String, SettingsBytecodeInstance>> {
        self.values_at(&self.rows()?.at_ids(ids))
    }

    /// The ones at `rows`, by their id.
    fn values_at(&self, rows: &[usize]) -> Result<HashMap<String, SettingsBytecodeInstance>> {
        let values = self.values(rows)?.into_iter();
        Ok(values.map(|row| (row.settings_id.clone(), row)).collect())
    }

    /// This store as `change` makes it, which has the values of the instances
    /// at `rows` alone.
    fn changed(
        self: &Arc<Self>,
        rows: &[usize],
        change: impl FnOnce(&mut Rows) -> Result<()>,
    ) -> Result<Arc<Self>> {
        let held = self.rows()?;
        let _span = crate::app::profile::span("settled store written");
        let bytes = store_changed(&self.bytes, &held.document, rows, |document| {
            let mut whole = Rows {
                document: Arc::new(std::mem::take(document)),
                at: Arc::clone(&held.at),
            };
            change(&mut whole)?;
            *document = Arc::unwrap_or_clone(whole.document);
            put_behind_parents(document);
            Ok(())
        })?;
        Ok(Self::beside(bytes, std::slice::from_ref(self)))
    }

    /// This store with the ids that `other` has for its instances, where each
    /// has some of its own: a place opened again gives new ones.
    fn under_ids_of(self: Arc<Self>, other: &Self) -> Result<Arc<Self>> {
        let [own, others] = [&self, other].map(|store| store.rows());
        let (own, others) = (&own?.at, &others?.at);
        let holds = |all: &AHashMap<String, usize>, ids: &AHashMap<String, usize>| {
            ids.keys().all(|id| all.contains_key(id))
        };
        if holds(others, own) || holds(own, others) {
            return Ok(self);
        }
        let mut document = decode_settings_bytecode(&self.bytes)?;
        align_settings_ids_to_reference(&decode_settings_bytecode(&other.bytes)?, &mut document);
        Ok(Self::of(encode_settings_bytecode(&document)?))
    }

    /// This store with the id that `other` has for its root: the first push of
    /// a store that Renium made gives it the one of Studio's instance.
    fn under_root_of(self: Arc<Self>, other: &Self) -> Result<Arc<Self>> {
        let root = |store: &Self| {
            let rows = &store.rows()?.document.instances;
            let root = rows.iter().position(|row| row.parent_index.is_none());
            anyhow::Ok(root.map(|root| (root, rows[root].settings_id.clone())))
        };
        let (Some((row, own)), Some((_, id))) = (root(&self)?, root(other)?) else {
            return Ok(self);
        };
        if own == id {
            return Ok(self);
        }
        let mut document = decode_settings_bytecode(&self.bytes)?;
        document.instances[row].settings_id = id;
        Ok(Self::of(encode_settings_bytecode(&document)?))
    }

    fn without(self: Arc<Self>, ids: &AHashSet<String>) -> Result<Arc<Self>> {
        self.less(ids, true)
    }

    /// Without `ids`, but with what stands below them.
    fn taken_out(self: Arc<Self>, ids: &AHashSet<String>) -> Result<Arc<Self>> {
        self.less(ids, false)
    }

    fn less(self: Arc<Self>, ids: &AHashSet<String>, with_all_below: bool) -> Result<Arc<Self>> {
        let rows = self.rows()?.at_ids(ids);
        if rows.is_empty() {
            return Ok(self);
        }
        self.changed(&[], |store| {
            remove_instances_at_indices(store.document_mut(), &rows, with_all_below).map(drop)
        })
    }
}

/// The instances of a store with the row of each.
#[derive(Clone, Default)]
struct Rows {
    document: Arc<SettingsBytecode>,
    at: Arc<AHashMap<String, usize>>,
}

impl Rows {
    fn of(document: Arc<SettingsBytecode>) -> Self {
        let at = Arc::new(document.rows_of_ids());
        Self { document, at }
    }

    /// Of the instances of `document` those that `ids` name and what holds
    /// them.
    fn named<'a>(
        document: Arc<SettingsBytecode>,
        ids: impl IntoIterator<Item = &'a String>,
    ) -> Self {
        let at = Arc::default();
        let mut rows = Self { document, at };
        rows.find(ids);
        rows
    }

    /// Takes in those that `ids` name too, and what holds them.
    fn find<'a>(&mut self, ids: impl IntoIterator<Item = &'a String>) {
        let ids = ids.into_iter().filter(|id| !self.at.contains_key(*id));
        let ids = ids.collect::<AHashSet<_>>();
        if ids.is_empty() {
            return;
        }
        let instances = &self.document.instances;
        let rows = (instances.par_iter()).positions(|row| ids.contains(&row.settings_id));
        let at = Arc::make_mut(&mut self.at);
        for row in rows.collect::<Vec<_>>() {
            let mut above = Some(row);
            while let Some(row) = above
                && at.insert(instances[row].settings_id.clone(), row).is_none()
            {
                above = instances[row].parent_index;
            }
        }
    }

    fn document_mut(&mut self) -> &mut SettingsBytecode {
        Arc::make_mut(&mut self.document)
    }

    fn at_ids<'a>(&self, ids: impl IntoIterator<Item = &'a String>) -> Vec<usize> {
        let rows = ids.into_iter().filter_map(|id| self.at.get(id).copied());
        let mut rows = rows.collect::<Vec<_>>();
        rows.sort_unstable();
        rows
    }

    fn get(&self, id: &str) -> Option<&SettingsBytecodeInstance> {
        self.at.get(id).map(|row| &self.document.instances[*row])
    }

    fn parent(&self, id: &str) -> Option<&String> {
        let parent = self.get(id)?.parent_index?;
        Some(&self.document.instances[parent].settings_id)
    }

    /// Its name behind the names of what holds it.
    fn names(&self, id: &String) -> Vec<&str> {
        let above = std::iter::successors(Some(id), |id| self.parent(id));
        let names = above.filter_map(|id| self.get(id).map(|row| row.name.as_str()));
        let mut names = names.collect::<Vec<_>>();
        names.reverse();
        names
    }

    /// What the instance at `row` is, and where.
    fn place_at(&self, row: usize) -> [Option<&String>; 3] {
        let instance = &self.document.instances[row];
        let parent = instance.parent_index;
        let parent = parent.map(|parent| &self.document.instances[parent].settings_id);
        [Some(&instance.name), Some(&instance.class_name), parent]
    }

    fn place(&self, id: &str) -> Option<[Option<&String>; 3]> {
        self.at.get(id).map(|row| self.place_at(*row))
    }

    fn add(&mut self, mut instance: SettingsBytecodeInstance, parent: &str) {
        let id = instance.settings_id.clone();
        instance.parent_index = self.at.get(parent).copied();
        Arc::make_mut(&mut self.at).insert(id, self.document.instances.len());
        self.document_mut().instances.push(instance);
    }
}

/// Whether two stores hold the same instances, and the scripts among them
/// alike.
fn hold_scripts_alike([base, both]: [&Option<Arc<Store>>; 2]) -> Result<bool> {
    let (Some(base), Some(both)) = (base, both) else {
        return Ok(false);
    };
    if !same_structure_frame(&base.bytes, &both.bytes) {
        return Ok(false);
    }
    let Some([(held, rows), _]) = rows_apart(&base.bytes, &both.bytes)? else {
        return Ok(false);
    };
    let mut classes = rows.iter().map(|row| &held.instances[*row].class_name);
    Ok(!classes.any(|class| is_lua_source_class(class)))
}

/// The instances of the one that the other does not hold.
fn gone_between(then: &Rows, now: &Rows) -> AHashSet<String> {
    if Arc::ptr_eq(&then.at, &now.at) {
        return AHashSet::new();
    }
    let gone = then.at.keys().filter(|id| !now.at.contains_key(*id));
    gone.cloned().collect()
}

/// The instances that an edit which made one store of the other changed, or
/// all where that cannot be told.
pub(super) fn edited_between([before, after]: [&Arc<Store>; 2]) -> Result<AHashSet<String>> {
    if before.bytes == after.bytes {
        return Ok(AHashSet::new());
    }
    let _span = crate::app::profile::span("edited instances found");
    if let Some(sides) = rows_apart(&before.bytes, &after.bytes)? {
        let ids = sides.iter().flat_map(|(held, rows)| {
            let rows = rows.iter().map(|row| &held.instances[*row]);
            rows.map(|row| row.settings_id.clone())
        });
        return Ok(ids.collect());
    }
    let [then, now] = [before.rows()?, after.rows()?];
    Ok(then.at.keys().chain(now.at.keys()).cloned().collect())
}

/// Whether an edit that changed the instances `ids` moved one of them, or put
/// one before its siblings: Studio puts it behind those it has by then.
pub(super) fn moves_among_siblings(
    [was, now]: [&Arc<Store>; 2],
    ids: &AHashSet<String>,
) -> Result<bool> {
    let [then, stands] = [was.rows()?, now.rows()?];
    let moved = |id| then.at.contains_key(id) && then.parent(id) != stands.parent(id);
    Ok(!same_structure_frame(&was.bytes, &now.bytes)
        && ((ids.iter()).any(|id| stands.at.contains_key(id) && moved(id))
            || studio_order::disorder(&stands.document, &then.document).is_some()))
}

/// The values that two versions of an instance do not share, an attribute with `@`
/// before its name.
fn names_apart(
    before: &SettingsBytecodeInstance,
    after: &SettingsBytecodeInstance,
) -> BTreeSet<String> {
    let class = after.class_name.as_str();
    if before.class_name != class {
        return BTreeSet::from(["ClassName".to_string()]);
    }
    let properties = before.properties.keys().chain(after.properties.keys());
    let properties = properties.filter(|name| {
        let [before, after] = [before, after].map(|instance| instance.properties.get(*name));
        !reconciliation_property_values_equal(class, name, before, after)
    });
    let attributes = before.attributes.keys().chain(after.attributes.keys());
    let attributes = attributes.filter(|name| {
        !is_engine_managed_attribute(name)
            && before.attributes.get(*name) != after.attributes.get(*name)
    });
    (properties.cloned())
        .chain(attributes.map(|name| format!("@{name}")))
        .collect()
}

/// Whether the instances `ids` have in `now` too another value than `since`
/// had wherever they do in `was`: all edits show between the first and the last.
pub(super) fn shows_all_edits(
    since: &[u8],
    [was, now]: [&Arc<Store>; 2],
    ids: &AHashSet<String>,
) -> Result<bool> {
    if ids.is_empty() {
        return Ok(true);
    }
    let since = Store::beside(since.to_vec(), std::slice::from_ref(was));
    let sides = [&since, was, now];
    let [then, stood, stands] = sides.map(|store| store.values_of(ids));
    let (then, stood, stands) = (then?, stood?, stands?);
    let [placed, left, stays] = [since.rows()?, was.rows()?, now.rows()?];
    Ok(ids.iter().all(|id| {
        let (Some(then), Some(was)) = (then.get(id), stood.get(id)) else {
            return !then.contains_key(id) || !stands.contains_key(id);
        };
        let places = [placed, left, stays].map(|rows| rows.place(id));
        let [Some(placed), Some(left), Some(stays)] = places else {
            return true;
        };
        let moved = |at: usize| placed[at] == left[at] || placed[at] != stays[at];
        (0..3).all(moved) && names_apart(then, was).is_subset(&names_apart(then, &stands[id]))
    }))
}

/// Has the stores `later`, which the next push of a command settles, hold only
/// what Studio did before that push: an instance has the values it had, also
/// in the store it came from, and a new one stands without any where it holds
/// one that came or stood there. A store it did not restructure is left to
/// that push.
fn as_moved_alone(stores: &mut Vec<(&PathBuf, Versions)>, later: &[PathBuf]) -> Result<()> {
    if later.is_empty() {
        return Ok(());
    }
    let sides = (stores.iter())
        .map(|(_, store)| {
            [
                store.before.as_ref().or(store.base.as_ref()),
                store.after.as_ref(),
            ]
        })
        .map(|sides| sides.map(Option::<&Arc<Store>>::cloned))
        .collect::<Vec<_>>();
    let none = Rows::default();
    let rows = |store: &Option<Arc<Store>>| match store {
        Some(store) => store.rows().cloned(),
        None => Ok(none.clone()),
    };
    for (at, (path, mut store)) in std::mem::take(stores).into_iter().enumerate() {
        if !later.contains(path) {
            stores.push((path, store));
            continue;
        }
        let [stood, after] = &sides[at];
        let [then, now] = [rows(stood)?, rows(after)?];
        let new = (now.at.keys()).filter(|id| !then.at.contains_key(*id));
        let new = new.collect::<Vec<_>>();
        let gone = (then.at.keys()).filter(|id| !now.at.contains_key(*id));
        let gone = gone.collect::<Vec<_>>();
        let (mut gave, mut held) = (false, HashMap::new());
        for (_, [from, to]) in sides.iter().enumerate().filter(|(other, _)| *other != at) {
            if let Some(from) = from {
                let there = &from.rows()?.at;
                let came = new.iter().filter(|id| there.contains_key(**id));
                held.extend(from.values_of(came.copied())?);
            }
            let there = rows(to)?.at;
            gave |= gone.iter().any(|id| there.contains_key(*id));
        }
        let edited = match (stood, after) {
            (Some(stood), Some(after)) => edited_between([stood, after])?,
            _ if held.is_empty() && !gave => continue,
            _ => AHashSet::new(),
        };
        if let Some(after) = after {
            let mut bare = AHashSet::new();
            let stays = |id: &&String| then.at.contains_key(*id) && now.at.contains_key(*id);
            for id in held.keys().chain(edited.iter().filter(stays)) {
                let above = std::iter::successors(now.parent(id), |id| now.parent(id));
                let above =
                    above.filter(|id| !then.at.contains_key(*id) && !held.contains_key(*id));
                bare.extend(above.cloned());
            }
            let unmade = new
                .iter()
                .filter(|id| !held.contains_key(**id) && !bare.contains(**id));
            let unmade = now.at_ids(unmade.copied());
            if let Some(stood) = stood {
                held.extend(stood.values_of(&edited)?);
            }
            let rows = now.at_ids(held.keys().chain(&bare));
            let rows = rows.iter().copied().zip(after.values(&rows)?);
            let rows = rows.filter(|(_, now)| {
                let held = held.get(&now.settings_id);
                held.is_none_or(|held| !gives_the_same(held, now))
            });
            let rows = rows.map(|(row, _)| row).collect::<Vec<_>>();
            if !rows.is_empty() || !unmade.is_empty() {
                // One that holds the new ones alone is held without any.
                store.moves_scripts |= !unmade.is_empty();
                store.after = Some(after.changed(&rows, |store| {
                    for row in &rows {
                        let instance = &mut store.document_mut().instances[*row];
                        let held = held.remove(&instance.settings_id);
                        if let Some(held) = &held {
                            instance.class_name.clone_from(&held.class_name);
                        }
                        (instance.properties, instance.attributes) = held
                            .map(|held| (held.properties, held.attributes))
                            .unwrap_or_default();
                    }
                    if unmade.is_empty() {
                        return Ok(());
                    }
                    remove_instances_at_indices(store.document_mut(), &unmade, true).map(drop)
                })?);
            }
        }
        if let (Some(stood), Some(after)) = (stood, &store.after)
            && edited_between([stood, after])?.is_empty()
        {
            continue;
        }
        stores.push((path, store));
    }
    Ok(())
}

/// Whether both sides hold an instance that a command put in the store since:
/// the request before its push settled that, so the push sends the values
/// alone.
fn holds_what_came(store: &Versions) -> Result<bool> {
    let (Some(base), Some(before), Some(after)) = (&store.base, &store.before, &store.after) else {
        return Ok(false);
    };
    let [base, before, after] = [base.rows()?, before.rows()?, after.rows()?];
    let (mut ids, base, before) = (after.at.keys(), &base.at, &before.at);
    Ok(!Arc::ptr_eq(before, &after.at)
        && ids.any(|id| !before.contains_key(id) && base.contains_key(id)))
}

/// Has the stores hold what a command moved from one to another as Studio
/// moved it: without work the files alone did on it, such as the removal of
/// an instance `taken_in`. Leaves in `taken_in` those that did not move.
fn as_studio_moved(
    stores: &mut [(&PathBuf, Versions)],
    taken_in: &mut BTreeSet<String>,
) -> Result<()> {
    for from in 0..stores.len() {
        for to in (0..stores.len()).filter(|to| *to != from) {
            let store = &stores[from].1;
            let Some(base) = &store.base else {
                continue;
            };
            let unchanged = (!taken_in.is_empty()).then_some(base);
            let Some(before) = store.before.as_ref().or(unchanged) else {
                continue;
            };
            let Some(after) = &stores[to].1.after else {
                continue;
            };
            let none = Rows::default();
            let left = store.after.as_ref().map(|left| left.rows());
            let left = left.transpose()?.unwrap_or(&none);
            let stood = &before.rows()?.at;
            let ids = after.rows()?.at.keys();
            let here = ids.filter(|id| stood.contains_key(*id) && !left.at.contains_key(*id));
            let here = here.cloned().collect::<AHashSet<_>>();
            if here.is_empty() {
                continue;
            }
            let (after, went) = with_moved(base, (before, left), after, (&here, taken_in))?;
            let store = &mut stores[to].1;
            let files = store.before.take().map(|files| files.taken_out(&went));
            store.before = files.transpose()?;
            store.after = Some(after);
            store.moves_scripts = true;
            stores[from].1.moves_scripts = true;
            taken_in.retain(|id| !went.contains(id));
        }
    }
    Ok(())
}

/// The store `after` with the instances that a command moved `here`, and all
/// below them, as `base` had them, but for what the command changed itself:
/// the files' store they were in went from `before` to `left`, and it only had
/// `taken_in` those that script files changed. Also gives their ids.
fn with_moved(
    base: &Store,
    (before, left): (&Store, &Rows),
    after: &Arc<Store>,
    (here, taken_in): (&AHashSet<String>, &BTreeSet<String>),
) -> Result<(Arc<Store>, AHashSet<String>)> {
    let [both, stood, now] = [base.rows()?, before.rows()?, after.rows()?];
    let mut goes = Vec::new();
    let mut places = HashMap::new();
    for row in parents_first(&both.document) {
        let id = &row.settings_id;
        let top = now.parent(id).filter(|_| here.contains(id));
        let place = top.filter(|parent| !here.contains(*parent)).or_else(|| {
            let parent = both.parent(id).filter(|id| places.contains_key(*id))?;
            let in_place = stood.parent(id) == Some(parent);
            let stays = !in_place
                || here.contains(id)
                || taken_in.contains(id)
                || left.parent(id) == Some(parent);
            stays.then_some(parent)
        });
        if let Some(parent) = place {
            places.insert(id, parent);
            goes.push(id);
        }
    }
    let went = goes.iter().map(|id| (*id).clone()).collect::<AHashSet<_>>();
    let [held, files, taken] = [base, before, after].map(|store| store.values_of(&went));
    let (mut held, files, taken) = (held?, files?, taken?);
    let store = after.changed(&now.at_ids(&went), |store| {
        let rows = store.at_ids(here.union(&went));
        // What the files alone put below them is not theirs to take along.
        remove_instances_at_indices(store.document_mut(), &rows, false)?;
        *store = Rows::of(std::mem::take(&mut store.document));
        for id in goes {
            let mut both = held.remove(id).context("A moved instance is lost")?;
            if let (Some(files), Some(now)) = (files.get(id), taken.get(id)) {
                if files.name != now.name {
                    both.name.clone_from(&now.name);
                }
                take_changes(&mut both.properties, &files.properties, &now.properties);
                take_changes(&mut both.attributes, &files.attributes, &now.attributes);
            }
            store.add(both, places[id]);
        }
        Ok(())
    })?;
    Ok((store, went))
}

/// Whether both give the same values. One that a single of them gives counts,
/// though it says nothing in a comparison of two copies of a place.
fn gives_the_same(one: &SettingsBytecodeInstance, other: &SettingsBytecodeInstance) -> bool {
    (&one.class_name, &one.properties, &one.attributes)
        == (&other.class_name, &other.properties, &other.attributes)
}

/// Leaves out of `changes` the values that the last sync, whose state is at
/// `state`, holds as the files do: those that Studio has too, by what the push
/// `found`, and those that neither the plugin nor the native writer can set.
/// Nor does it send one that Studio has beside another one that changes it.
/// `whole` instances first get the defaults of `name_defaults`.
pub(crate) fn leave_held_values(
    changes: &mut EditorChangeSet,
    state: &Path,
    found: &mut FoundValues,
    whole: bool,
) -> Result<()> {
    let _span = crate::app::profile::span("values Studio has left out");
    let mut ids = HashMap::<String, Vec<&String>>::new();
    for row in &changes.property_changes {
        let of_service = ids.entry(row.service.clone()).or_default();
        of_service.extend(&row.settings_id);
    }
    let mut held = HashMap::new();
    for (service, ids) in ids {
        if let Some(store) = last_synced_store(state, &service) {
            held.insert(service, Store::of(store).values_of(ids)?);
        }
    }
    let last = |row: &EditorPropertyChange| {
        let last = held.get(&row.service)?.get(row.settings_id.as_ref()?)?;
        (last.class_name == row.class_name).then_some(last)
    };
    if whole {
        name_defaults(changes, last, found)?;
    }
    changes.property_changes.retain_mut(|row| {
        let Some(id) = &row.settings_id else {
            return true;
        };
        let stands = |name: &str, value: &Value| {
            let held = found.values.get(&(id.clone(), name.to_string()));
            held.is_some_and(|held| values_equal(&row.class_name, name, Some(value), held.as_ref()))
        };
        let edited = row.properties.iter().filter(|(name, _)| {
            changed_along(name).is_some_and(|along| row.properties.contains_key(along))
        });
        let along = (edited.filter(|(name, value)| !stands(name, value)))
            .filter_map(|(name, _)| changed_along(name))
            .filter(|along| stands(along, &row.properties[*along]))
            .collect::<Vec<_>>();
        row.properties
            .retain(|name, _| !along.contains(&name.as_str()));
        let Some(held) = last(row) else {
            return true;
        };
        let is_left = found.leaves(&row.path_segments);
        let class = row.class_name.as_str();
        row.properties.retain(|name, value| {
            let is_out_of_reach = || {
                found.told.contains(id)
                    && !found.values.contains_key(&(id.clone(), name.clone()))
                    && !is_native_property(class, name)
            };
            let held = held.properties.get(name).or_else(|| {
                let other = other_content_uri_name(class, name)?;
                held.properties.get(other)
            });
            held != Some(value) || !is_left && !is_out_of_reach()
        });
        if is_left && row.attributes_complete && row.attributes == held.attributes {
            row.attributes.clear();
            row.attributes_complete = false;
        }
        row.attributes_complete || !row.is_empty()
    });
    Ok(())
}

/// Has the whole instances of `changes` set to the default what the files give
/// no value and Studio has another: by what it told of them, or by the `last`
/// sync where it changed nothing. `found` keeps none of the values that stay.
fn name_defaults<'a>(
    changes: &mut EditorChangeSet,
    last: impl Fn(&EditorPropertyChange) -> Option<&'a SettingsBytecodeInstance>,
    found: &mut FoundValues,
) -> Result<()> {
    let database = rbx_reflection_database::get()?;
    let mut told = HashMap::<_, Vec<_>>::new();
    for (id, name) in (found.values.keys()).filter(|(_, name)| !name.starts_with('@')) {
        told.entry(id.clone()).or_default().push(name.clone());
    }
    for row in &mut changes.property_changes {
        let is_whole = row.attributes_complete
            && row.path_segments.len() > 1
            && row.class_name != "PackageLink";
        let Some(id) = row.settings_id.as_ref().filter(|_| is_whole) else {
            continue;
        };
        let (class, given) = (row.class_name.as_str(), &row.properties);
        let is_own = |name: &str, value: Option<&Value>| {
            use crate::bytecode::{content_successor, decal_texture_mirror};
            if given.contains_key(name) || values_equal(class, name, value, None) {
                return false;
            }
            let logical = rbx_logical_property_name(database, class, name).unwrap_or(name);
            let successor = content_successor(class, logical);
            let stored = successor.as_deref().unwrap_or(logical);
            let names = [
                Some(logical),
                Some(stored),
                decal_texture_mirror(class, stored),
            ];
            !(names.into_iter().flatten()).any(|name| given.contains_key(name))
                && takes_default(database, class, name, given)
        };
        let mut reset = Vec::new();
        for name in told.remove(id).into_iter().flatten() {
            let at = (id.clone(), name);
            if given.contains_key(&at.1) {
                continue;
            }
            if is_own(&at.1, found.values.get(&at).and_then(Option::as_ref)) {
                reset.push(at.1);
            } else {
                found.values.remove(&at);
            }
        }
        if let Some(last) = last(row).filter(|_| found.leaves(&row.path_segments)) {
            let held = last.properties.iter();
            let held = held.filter(|(name, value)| is_own(name, Some(value)));
            reset.extend(held.map(|(name, _)| name.clone()));
        }
        row.reset_properties.extend(reset);
        row.reset_properties.sort();
    }
    Ok(())
}

/// Gives `values` what differs between `before` and `after`.
fn take_changes(
    values: &mut Map<String, Value>,
    before: &Map<String, Value>,
    after: &Map<String, Value>,
) {
    for name in before.keys().chain(after.keys()) {
        if before.get(name) != after.get(name) {
            take(values, after, name);
        }
    }
}

/// Gives `values` the one of that `name` in `from`.
fn take(values: &mut Map<String, Value>, from: &Map<String, Value>, name: &str) {
    match from.get(name) {
        Some(value) => _ = values.insert(name.into(), value.clone()),
        None => _ = values.remove(name),
    }
}

/// Those of the instances `taken_in` with script files that this store got, lost
/// or made another class while Studio did not. The scripts of files that both
/// sides hold are none of them, and a new store goes on without them.
fn taken_in_alone(
    files: &SyncedFiles,
    (root, path): (&Path, &Path),
    store: &mut Versions,
    taken_in: &BTreeSet<String>,
) -> Result<AHashSet<String>> {
    let mut alone = AHashSet::new();
    let Some(after) = store.after.clone().filter(|_| !taken_in.is_empty()) else {
        return Ok(alone);
    };
    let stood = store.before.clone().or(store.base.clone());
    let then = stood.as_ref().map(|stood| stood.rows()).transpose()?;
    let class = |rows: &Rows, id: &String| rows.get(id).map(|row| row.class_name.clone());
    for id in taken_in {
        if then.and_then(|then| class(then, id)) != class(after.rows()?, id) {
            alone.insert(id.clone());
        }
    }
    if !alone.is_empty() {
        let scripts = after.scripts(root, path)?;
        let held = |file: &PathBuf| files.hashes.contains_key(file);
        alone.retain(|id| !scripts.get(id).is_some_and(held));
    }
    if !alone.is_empty() {
        match stood {
            Some(stood) => store.before = Some(stood),
            None => store.after = Some(after.without(&alone)?),
        }
    }
    Ok(alone)
}

/// The store at `path` as both sides hold it, without the instances
/// `taken_in` that the push did not send; `None` for no store.
fn settled_store(
    path: &Path,
    store: Versions,
    (push, taken_in): (Option<&SentPush<'_>>, &AHashSet<String>),
) -> Result<Option<Arc<Store>>> {
    let Versions {
        base: Some(base),
        before: Some(before),
        after: Some(after),
        ..
    } = store
    else {
        return Ok(store.after);
    };
    let read = |store: &Store| store.rows().map(drop);
    let (known, files) = rayon::join(|| read(&base).and_then(|()| read(&before)), || read(&after));
    known.and(files)?;
    let sent = push
        .map(|push| sent_rows(push.parts()?, path, &after))
        .transpose()?;
    let mut unsent = gone_between(before.rows()?, base.rows()?);
    unsent.extend(taken_in.iter().cloned());
    unsent.retain(|id| !sent.as_ref().is_some_and(|sent| sent.contains_key(id)));
    let both = with_change(&base, [&before, &after], (sent.as_ref(), &unsent))?;
    // They may differ in the order of the instances alone.
    if edited_between([&both, &after])?.is_empty() {
        return Ok(Some(after));
    }
    Ok(Some(Store::beside(both.bytes.clone(), &[after, both])))
}

/// The store `base` with what differs between two others as the second has it,
/// but for the instances `unsent`. Of their values it takes those that a push
/// `sent`, where one did.
fn with_change(
    base: &Arc<Store>,
    [before, after]: [&Arc<Store>; 2],
    (sent, unsent): (Option<&SentRows<'_>>, &AHashSet<String>),
) -> Result<Arc<Store>> {
    let is_all = sent.is_none() && unsent.is_empty() && base.bytes == before.bytes;
    if is_all && same_structure_frame(&base.bytes, &after.bytes) {
        return Ok(Arc::clone(after));
    }
    let [base, before] = [base, before].map(|store| Arc::clone(store).under_root_of(after));
    let (base, before) = (&base?, &before?);
    let [then, now] = [before.rows()?, after.rows()?];
    let (mut lost, mut whole) = fallen(base.rows()?, [then, now]);
    whole &= lost.is_disjoint(unsent);
    lost.retain(|id| !unsent.contains(id));
    // What falls whole is cut beside the search for what else changed.
    let cut = || match whole {
        true => Arc::clone(base).without(&lost),
        false => Ok(Arc::clone(base)),
    };
    let (cut, ids) = rayon::join(cut, || edited_between([before, after]));
    let mut ids = ids?;
    let sent_row = |id: &String| sent.and_then(|sent| sent.get(id));
    ids.extend(
        sent.iter()
            .flat_map(|sent| sent.keys())
            .map(|id| (*id).clone()),
    );
    let (was, mut is) = (before.values_of(&ids)?, after.values_of(&ids)?);
    let held = &base.rows()?.at;
    // The command's next push takes that back, so `base` says it until then.
    let names_lost = |instance: &SettingsBytecodeInstance| {
        let mut found = false;
        for value in instance.properties.values() {
            for_each_reference(value, &mut |reference| {
                let target = reference.get("settingsId").and_then(Value::as_str);
                found |= target.is_some_and(|id| lost.contains(id));
            });
        }
        found
    };
    is.retain(|id, instance| {
        // What `base` lacks is no change for a value that one side alone gives.
        let stands = then.place(id) == now.place(id)
            && (was.get(id)).is_some_and(|was| match held.contains_key(id) {
                true => gives_the_same(was, instance),
                false => instance_values_equal(None, was, instance),
            });
        (!stands || sent_row(id).is_some() || names_lost(instance))
            && !lost.contains(id)
            && !unsent.contains(id)
    });
    whole &= !is.values().any(names_lost);
    let base = match whole {
        true => cut?,
        false => Arc::clone(base),
    };
    if whole {
        lost.clear();
    }
    if is.is_empty() && lost.is_empty() {
        return Ok(base);
    }
    let mut changed = is.into_values().collect::<Vec<_>>();
    changed.sort_by_cached_key(|instance| {
        let above = |id: &&String| now.parent(id);
        let above = std::iter::successors(now.parent(&instance.settings_id), above);
        (above.count(), now.at[&instance.settings_id])
    });
    let rows = (base.rows()?).at_ids(changed.iter().map(|instance| &instance.settings_id));
    base.changed(&rows, |both| {
        for instance in &changed {
            let id = &instance.settings_id;
            let (was, parent) = (was.get(id), now.parent(id));
            let Some(row) = both.at.get(id).copied() else {
                if let Some(parent) = parent.filter(|id| both.at.contains_key(*id)) {
                    let mut new = instance.clone();
                    if let Some(named) = sent_row(id) {
                        new.properties.retain(|name, _| name == "Source");
                        new.attributes.clear();
                        give(*named, instance, &mut new)?;
                    }
                    both.add(new, parent);
                }
                continue;
            };
            let place = parent.and_then(|parent| both.at.get(parent)).copied();
            let rows = &both.document.instances;
            let mut above = std::iter::successors(place, |above| rows[*above].parent_index);
            // `base` may still have below it what it moved into.
            let moves =
                place.is_some() && then.parent(id) != parent && above.all(|above| above != row);
            let held = &mut both.document_mut().instances[row];
            if was.is_none_or(|was| was.name != instance.name) {
                held.name.clone_from(&instance.name);
            }
            if was.is_none_or(|was| was.class_name != instance.class_name) {
                held.class_name.clone_from(&instance.class_name);
            }
            if moves {
                held.parent_index = place;
            }
            if let Some(named) = sent_row(id) {
                give(*named, instance, held)?;
            } else if sent.is_none() {
                let none = Map::new();
                let (properties, attributes) =
                    was.map_or((&none, &none), |was| (&was.properties, &was.attributes));
                take_changes(&mut held.properties, properties, &instance.properties);
                take_changes(&mut held.attributes, attributes, &instance.attributes);
            }
        }
        let lost = both.at_ids(&lost);
        if lost.is_empty() {
            return Ok(());
        }
        remove_instances_at_indices(both.document_mut(), &lost, true).map(drop)
    })
}

/// What a command that changed the files from `then` to `now` removed in
/// Studio, which held `both`: what stood below an instance there went with
/// it, and nothing else did, wherever the files alone had moved it to. Also
/// says whether all that stands below them in `both` is among them.
fn fallen(both: &Rows, [then, now]: [&Rows; 2]) -> (AHashSet<String>, bool) {
    let (mut lost, mut whole) = (AHashSet::new(), true);
    let gone = gone_between(then, now);
    if gone.is_empty() {
        return (lost, whole);
    }
    let children = settings_children_by_parent(&both.document);
    let id = |row: usize| &both.document.instances[row].settings_id;
    let stood_alone = |id: &&String| !then.parent(id).is_some_and(|id| gone.contains(id));
    let mut falling = both.at_ids(gone.iter().filter(stood_alone));
    while let Some(row) = falling.pop() {
        if !lost.insert(id(row).clone()) {
            continue;
        }
        for row in children[row].iter().copied() {
            let id = id(row);
            match gone.contains(id) || then.parent(id) == now.parent(id) {
                true => falling.push(row),
                false => whole = false,
            }
        }
    }
    (lost, whole)
}

/// Files as a pull leaves them where they and Studio both changed since the
/// last sync.
pub(crate) struct PulledEdits {
    /// The files: Studio's changes with the files' own over them.
    pub(crate) files: ProjectSnapshot,
    /// What both sides hold, where that is not what Studio holds.
    pub(crate) settled: SettledFiles,
    /// The files that hold work Studio does not have.
    pub(crate) own: Vec<PathBuf>,
    /// The files both sides changed in one place, which kept their own there.
    pub(crate) conflicts: Vec<PathBuf>,
    /// The instances that `with_what_may_have_moved` put back.
    pub(crate) back: Vec<String>,
}

/// A `store` read from a place file with the ids that `other` has for the
/// instances `as_opened` had to name, where it has any.
pub(super) fn with_ids_since(store: &[u8], other: &[u8]) -> Result<Option<Vec<u8>>> {
    let named = |row: &&SettingsBytecodeInstance| row.settings_id.starts_with(OPENED_ID);
    let store = Store::of(store.to_vec());
    let rows = store.rows()?;
    if !rows.document.instances.iter().any(|row| named(&row)) {
        return Ok(None);
    }
    let other = Store::of(other.to_vec());
    let others = other.rows()?;
    let mut left = HashMap::<_, VecDeque<_>>::new();
    for row in &others.document.instances {
        if !rows.at.contains_key(&row.settings_id) {
            let place = (others.names(&row.settings_id), &row.class_name);
            left.entry(place).or_default().push_back(&row.settings_id);
        }
    }
    let ids = rows.document.instances.iter().map(|row| {
        let id = Some(row).filter(named).and_then(|row| {
            let place = (rows.names(&row.settings_id), &row.class_name);
            left.get_mut(&place)?.pop_front()
        });
        id.unwrap_or(&row.settings_id).clone()
    });
    let ids = ids.collect::<Vec<_>>();
    let same = (rows.document.instances.iter().map(|row| &row.settings_id)).eq(&ids);
    (!same).then(|| with_ids(&store.bytes, &ids)).transpose()
}

/// What `with_what_may_have_moved` put back.
#[derive(Default)]
pub(super) struct BackInFiles {
    /// The stores and the ids of what is on top.
    tops: Vec<(PathBuf, String)>,
    /// The files it changed.
    pub(super) paths: HashSet<PathBuf>,
}

/// Puts back into the stores of `files` what those `of` the `last` sync had and
/// none has now: nothing tells whether it was deleted or moved into one that
/// is `lost`. The scripts of a lost one have their text back too, and are
/// scripts again where another store has a folder in the place of one. Not
/// where nothing tells the text and `studio` has the script no more.
pub(super) fn with_what_may_have_moved(
    files: &mut ProjectSnapshot,
    [last, studio]: [&ProjectSnapshot; 2],
    lost: &[PathBuf],
    of: &dyn Fn(&PathBuf) -> bool,
) -> Result<BackInFiles> {
    let mut back = BackInFiles::default();
    if lost.is_empty() {
        return Ok(back);
    }
    let [mut now, was] = [&*files, last].map(|side| {
        let stores = side.entries.iter().filter(|(path, _)| is_store_path(path));
        let stores = stores.filter_map(|(path, entry)| match entry {
            SnapshotEntry::File(bytes) => Some((path.clone(), Store::of(bytes.clone()))),
            _ => None,
        });
        stores.collect::<BTreeMap<_, _>>()
    });
    let mut stands = HashMap::new();
    for (path, store) in &now {
        let ids = store.rows()?.at.keys();
        stands.extend(ids.map(|id| (id.clone(), path.clone())));
    }
    let mut all = BTreeMap::<_, AHashSet<_>>::new();
    for (own, store) in was.iter().filter(|(path, _)| of(path)) {
        let rows = store.rows()?;
        let gone = rows.at.keys().filter(|id| !stands.contains_key(*id));
        let gone = gone.cloned().collect::<AHashSet<_>>();
        let mut under = BTreeMap::<_, Vec<_>>::new();
        for instance in store.values_of(&gone)?.into_values() {
            let above = |id: &&String| rows.parent(id);
            let mut above = std::iter::successors(rows.parent(&instance.settings_id), above);
            let depth = above.clone().count();
            // All services can have the same id.
            let place = above.find_map(|id| match rows.parent(id) {
                Some(_) => stands.get(id),
                None => now.get_key_value(own).map(|(path, _)| path),
            });
            if let Some(path) = place {
                let order = (depth, rows.at[&instance.settings_id]);
                under
                    .entry(path.clone())
                    .or_default()
                    .push((order, instance));
            }
        }
        for (path, mut instances) in under {
            instances.sort_unstable_by_key(|(order, _)| *order);
            let store = now[&path].changed(&[], |held| {
                for (_, instance) in instances {
                    let id = instance.settings_id.clone();
                    let parent = rows.parent(&id).context("A service is in each store")?;
                    if !gone.contains(parent) {
                        back.tops.push((path.clone(), id.clone()));
                    }
                    all.entry(path.clone()).or_default().insert(id);
                    held.add(instance, parent);
                }
                Ok(())
            })?;
            let entry = SnapshotEntry::File(store.bytes.clone());
            files.entries.insert(path.clone(), entry);
            now.insert(path, store);
        }
    }
    let mut texts = HashMap::new();
    for store in lost {
        texts.extend(script_paths_by_settings_id(&last.entries, store)?);
    }
    let unread = |path: &PathBuf| last.entries.get(path).is_some_and(is_lost_text);
    let mut unread = (texts.iter().filter(|(_, path)| unread(path)))
        .map(|(id, _)| id.clone())
        .collect::<HashSet<_>>();
    if !unread.is_empty() {
        for path in studio.entries.keys().filter(|path| is_store_path(path)) {
            for id in script_paths_by_settings_id(&studio.entries, path)?.keys() {
                unread.remove(id);
            }
        }
    }
    texts.retain(|id, _| !unread.contains(id));
    for store in lost.iter().filter_map(|path| was.get(path)) {
        let mut folders = BTreeMap::<_, AHashSet<_>>::new();
        for script in &store.rows()?.document.instances {
            let id = &script.settings_id;
            let Some(path) = stands.get(id) else {
                continue;
            };
            let folder = now[path].rows()?.get(id);
            let had =
                (was.get(path).map(|was| was.rows()).transpose()?).and_then(|was| was.get(id));
            if !unread.contains(id)
                && folder.is_some_and(|folder| stands_for_script(folder, script))
                && had.is_none_or(|had| is_lua_source_class(&had.class_name))
            {
                (folders.entry(path.clone()).or_default()).insert(id.clone());
            }
        }
        for (path, ids) in folders {
            let scripts = store.values_of(&ids)?;
            let rows = now[&path].rows()?.at_ids(&ids);
            let store = now[&path].changed(&rows, |held| {
                for (id, script) in &scripts {
                    let row = held.at[id];
                    restore_script(&mut held.document_mut().instances[row], script);
                }
                Ok(())
            })?;
            let entry = SnapshotEntry::File(store.bytes.clone());
            files.entries.insert(path.clone(), entry);
            now.insert(path.clone(), store);
            (back.tops).extend(ids.iter().map(|id| (path.clone(), id.clone())));
            all.entry(path).or_default().extend(ids);
        }
    }
    let mut places = HashMap::new();
    for (path, ids) in &all {
        let rows = now[path].rows()?;
        let mut above = storage::store_target(path).unwrap_or_default();
        above.pop();
        let mut index = StoreIndex::new(&rows.document);
        for id in ids {
            let row = rows.at[id];
            let mut place = index.path(&rows.document, row);
            place.put_below(&above);
            places.insert(id.as_str(), (path, row, place));
        }
    }
    // The files name them where they had moved to.
    let edited = |path: &PathBuf, store: &Store| {
        !lost.contains(path) && was.get(path).is_none_or(|was| was.bytes != store.bytes)
    };
    let edited = now.iter().filter(|(path, store)| edited(path, store));
    for (path, _) in edited.filter(|_| !places.is_empty()) {
        let mut document = settings_document(files.entries.get(path))?;
        let mut named = false;
        for instance in &mut document.instances {
            for record in [&mut instance.properties, &mut instance.attributes] {
                visit_reference_objects_mut(record, |reference| {
                    let id = reference.get("settingsId").and_then(Value::as_str);
                    let place = id.and_then(|id| places.get_key_value(id));
                    let Some((id, (at, row, place))) = place else {
                        return;
                    };
                    named = true;
                    set_reference_target(reference, id, place);
                    if *at == path {
                        reference.retain(|key, _| key == "_type");
                        reference.insert("instanceIndex".into(), json!(row + 1));
                    }
                });
            }
        }
        if named {
            let store = SnapshotEntry::file(encode_settings_bytecode(&document)?);
            files.entries.insert(path.clone(), store);
            back.paths.insert(path.clone());
        }
    }
    back.paths.extend(all.keys().cloned());
    for (path, ids) in &all {
        for (id, script) in script_paths_by_settings_id(&files.entries, path)? {
            let forms = [Some(script.clone()), other_file_form(&script)];
            let stands = (forms.iter().flatten()).any(|form| files.entries.contains_key(form));
            let text = texts.get(&id).filter(|_| ids.contains(&id) && !stands);
            if let Some(text) = text.and_then(|was| last.entries.get(was)) {
                files.entries.insert(script.clone(), text.clone());
                back.paths.insert(script);
            }
        }
    }
    Ok(back)
}

/// What the files got back of a store, such as by Git, after a pull of that
/// service alone took it out, where Studio has it in another store.
struct PutBack {
    path: PathBuf,
    /// The store at the last sync, and that of the files.
    was: Arc<Store>,
    now: Arc<Store>,
    /// The ids of those instances, a parent before what it holds, each with
    /// Studio's store that has it and its path there.
    moved: Vec<(String, PathBuf, Value)>,
}

/// Looks for that in the `stores`: each at the last sync, in the files and in
/// Studio.
fn put_back(
    stores: impl Iterator<Item = (PathBuf, [Option<FileBytes>; 3])>,
) -> Result<Vec<PutBack>> {
    let (mut files, mut there) = (Vec::new(), Vec::new());
    for (path, sides) in stores {
        let [Some(was), now, studio] = sides.map(|store| store.map(Store::of)) else {
            continue;
        };
        for (side, changed) in [(now, &mut files), (studio, &mut there)] {
            let side = side.filter(|side| !same_structure_frame(&was.bytes, &side.bytes));
            changed.extend(side.map(|side| (path.clone(), Arc::clone(&was), side)));
        }
    }
    files.retain(|(path, ..)| there.iter().any(|(other, ..)| other != path));
    let mut came = HashMap::new();
    for (path, was, now) in there.iter().filter(|_| !files.is_empty()) {
        let was = &was.rows()?.at;
        let new = now.rows()?.at.iter();
        let new = new.filter(|(id, _)| !was.contains_key(*id));
        came.extend(new.map(|(id, row)| (id, (path, now, *row))));
    }
    let mut found = Vec::new();
    for (path, was, now) in files.iter().filter(|_| !came.is_empty()) {
        let (stood, document) = (&was.rows()?.at, &now.rows()?.document);
        let mut moved = Vec::new();
        for row in parents_first(document) {
            let id = &row.settings_id;
            if let Some((to, theirs, at)) = came.get(id)
                && *to != path
                && !stood.contains_key(id)
                && let other = &theirs.rows()?.document.instances[*at]
                && (&other.name, &other.class_name) == (&row.name, &row.class_name)
            {
                moved.push((id.clone(), (*to).clone(), json!(theirs.rows()?.names(id))));
            }
        }
        if !moved.is_empty() {
            let (path, was, now) = (path.clone(), Arc::clone(was), Arc::clone(now));
            found.push(PutBack {
                path,
                was,
                now,
                moved,
            });
        }
    }
    Ok(found)
}

/// Those of the `stores` in which Studio has what the files got back of
/// another. The files are those at `project`, and Studio's those at `studio`
/// where it holds others.
pub(crate) fn stores_beside_put_back(
    last_sync: &SyncedFiles,
    [project, studio]: [&Path; 2],
    stores: &[&PathBuf],
) -> Result<BTreeSet<PathBuf>> {
    let sides = stores.iter().map(|path| {
        let [now, there] = [project, studio].map(|root| fs::read(root.join(path)).ok());
        let sides = [
            last_sync.kept(path),
            now.map(Into::into),
            there.map(Into::into),
        ];
        ((*path).clone(), sides)
    });
    let found = put_back(sides)?.into_iter();
    Ok(found
        .flat_map(|back| back.moved.into_iter().map(|(_, to, _)| to))
        .collect())
}

/// The stores `changed` by Studio, whose files are at `studio`, in which it has
/// now what the files at `project` took out of others, `edited`, and those.
pub(crate) fn stores_with_removed(
    last_sync: &SyncedFiles,
    [project, studio]: [&Path; 2],
    edited: &[&PathBuf],
    changed: &[&PathBuf],
) -> Result<BTreeSet<PathBuf>> {
    let differing = |root: &Path, paths: &[&PathBuf]| {
        let sides = paths.iter().filter_map(|path| {
            let [was, is] = [
                last_sync.kept(path)?,
                fs::read(root.join(path)).ok()?.into(),
            ];
            let differs = !same_structure_frame(&was, &is);
            differs.then(|| ((*path).clone(), [was, is].map(Store::of)))
        });
        sides.collect::<Vec<_>>()
    };
    let mut found = BTreeSet::new();
    let edited = differing(project, edited);
    if edited.is_empty() {
        return Ok(found);
    }
    let beside = |path: &&&PathBuf| edited.iter().any(|(other, _)| *other != ***path);
    let changed = changed.iter().filter(beside).copied().collect::<Vec<_>>();
    for (path, [was, is]) in differing(studio, &changed) {
        let (was, is) = (&was.rows()?.at, &is.rows()?.at);
        for (other, [stood, stands]) in edited.iter().filter(|(other, _)| *other != path) {
            let (stood, stands) = (&stood.rows()?.at, &stands.rows()?.at);
            let gone = |id: &String| stood.contains_key(id) && !stands.contains_key(id);
            if is.keys().any(|id| !was.contains_key(id) && gone(id)) {
                found.extend([path.clone(), other.clone()]);
            }
        }
    }
    Ok(found)
}

/// Has the `last` sync of the project at `root` hold again what the files got
/// back so, as that pull found it: for them it did not happen, and Studio moved
/// the instance.
pub(super) fn with_moves_put_back(
    root: Option<&Path>,
    last: &mut ProjectSnapshot,
    [project, studio]: [&ProjectSnapshot; 2],
    differences: &HashSet<PathBuf>,
) -> Result<()> {
    let stores = differences.iter().filter(|path| is_store_path(path));
    let sides = stores.map(|path| {
        let sides = [&*last, project, studio].map(|side| match side.entries.get(path) {
            Some(SnapshotEntry::File(store)) => Some(store.clone()),
            _ => None,
        });
        (path.clone(), sides)
    });
    let Some(root) = root else {
        return Ok(());
    };
    for mut back in put_back(sides)? {
        let id = back.moved[0].0.clone();
        let holds = |store: &[u8]| {
            let rows = Store::of(store.to_vec());
            rows.rows().is_ok_and(|rows| rows.at.contains_key(&id))
        };
        let Some((before, texts)) = before_taken_out(root, &back.path, holds)? else {
            continue;
        };
        let before = Store::of(before);
        let held = &before.rows()?.at;
        back.moved.retain(|(id, ..)| held.contains_key(id));
        let store = back.store(&before)?;
        let files = script_paths_in_store(&before, &back.path)?;
        let places = script_paths_in_store(&store, &back.path)?;
        for (id, ..) in &back.moved {
            let text = files.get(id).and_then(|path| texts.get(path));
            let (Some(text), Some(place)) = (text, places.get(id)) else {
                continue;
            };
            let folders = place.ancestors().skip(1).map(Path::to_path_buf);
            let folders =
                folders.filter(|path| project.entries.get(path) == Some(&SnapshotEntry::Directory));
            (last.entries).extend(folders.map(|path| (path, SnapshotEntry::Directory)));
            (last.entries).insert(place.clone(), SnapshotEntry::file(text.as_slice()));
        }
        let store = SnapshotEntry::File(store.bytes.clone());
        last.entries.insert(back.path, store);
    }
    Ok(())
}

/// The store that both sides hold `now`, with what the files removed from it
/// since it `was` and Studio no longer has there, the ids of these, and whether
/// a script is among them. Of the scripts the `files` may still name those that
/// are `gone`. What was `seen` in another store did not stay unseen.
pub(crate) fn with_removed_unseen(
    [was, files, now]: [FileBytes; 3],
    gone: &HashSet<String>,
    seen: &[FileBytes],
) -> Result<Option<(FileBytes, HashSet<String>, bool)>> {
    let [was, files, now] = [was, files, now].map(Store::of);
    let (stood, here, there) = (was.rows()?, files.rows()?, now.rows()?);
    let removed = stood.at.keys().filter(|id| {
        !there.at.contains_key(*id) && (!here.at.contains_key(*id) || gone.contains(*id))
    });
    let mut removed = removed.cloned().collect::<HashSet<_>>();
    for store in seen {
        if removed.is_empty() {
            break;
        }
        let store = Store::of(store.clone());
        let ids = &store.rows()?.at;
        removed.retain(|id| !ids.contains_key(id));
    }
    if removed.is_empty() {
        return Ok(None);
    }
    let mut values = was.values_of(&removed)?;
    let holds_scripts = (values.values()).any(|row| is_lua_source_class(&row.class_name));
    let store = now.changed(&[], |store| {
        let depth = |id: &String| std::iter::successors(Some(id), |id| stood.parent(id)).count();
        let mut rows = stood.at_ids(&removed);
        rows.sort_by_cached_key(|row| (depth(&stood.document.instances[*row].settings_id), *row));
        for row in rows {
            let id = &stood.document.instances[row].settings_id;
            let Some(instance) = values.remove(id) else {
                continue;
            };
            let mut above = std::iter::successors(stood.parent(id), |id| stood.parent(id));
            if let Some(parent) = above.find(|id| store.at.contains_key(*id)) {
                store.add(instance, parent);
            }
        }
        Ok(())
    })?;
    Ok(Some((store.bytes.clone(), removed, holds_scripts)))
}

fn script_paths_in_store(store: &Store, path: &Path) -> Result<HashMap<String, PathBuf>> {
    let entry = SnapshotEntry::File(store.bytes.clone());
    script_paths_of(&scripts_document(Some(&entry))?, path)
}

impl PutBack {
    /// The store of the last sync with those instances where the files have
    /// them, as they were `before`, and with the references that led to them in
    /// Studio's.
    fn store(&self, before: &Store) -> Result<Arc<Store>> {
        let mut own = before.values_of(self.moved.iter().map(|(id, ..)| id))?;
        let places = self.moved.iter().map(|(id, _, place)| (place, id));
        let places = places.collect::<HashMap<_, _>>();
        let services = self
            .moved
            .iter()
            .filter_map(|(_, to, _)| store_service_name(to));
        let services = services.collect::<BTreeSet<_>>();
        let sought = SoughtStrings::of(
            services.iter().map(String::as_str),
            std::iter::empty(),
            std::iter::empty(),
        );
        let led = |reference: &Map<String, Value>| {
            let segments = reference.get("pathSegments");
            segments.and_then(|path| places.get(path)).copied()
        };
        let (was, now) = (&self.was, &self.now);
        let holders = rows_led_out(&was.bytes, Some(&now.bytes), &sought, |reference| {
            led(reference).is_some()
        })?;
        let stood = &was.rows()?.document.instances;
        let ids = holders.iter().map(|row| &stood[*row].settings_id);
        let files = now.values_of(ids)?;
        was.changed(&holders, |store| {
            for row in holders.iter().copied() {
                let instance = &mut store.document_mut().instances[row];
                let Some(files) = files.get(&instance.settings_id) else {
                    continue;
                };
                for (name, value) in &mut instance.properties {
                    if let Some(id) = value.as_object().and_then(led)
                        && let Some(own) = files.properties.get(name)
                        && own.get("settingsId").and_then(Value::as_str) == Some(id)
                    {
                        value.clone_from(own);
                    }
                }
            }
            let above = &now.rows()?;
            for (id, ..) in &self.moved {
                let mut parents = std::iter::successors(above.parent(id), |id| above.parent(id));
                let parent = parents.find(|id| store.at.contains_key(*id));
                let instance = own.remove(id).context("An instance is lost")?;
                store.add(instance, parent.context("A store has no service")?);
            }
            Ok(())
        })
    }
}

/// Merges what the `project` files and Studio changed since the last sync
/// under `scope`. `apart` has the stores of either whose same-named siblings
/// Studio may have in another order. What is `lost` says nothing. The stores out
/// of the scope stand `beside` it. `None` where neither side can be kept without
/// the other.
pub(crate) fn pulled_edits(
    last_sync: &SyncedFiles,
    scope: &ScopeSet,
    (mut project, studio): (ProjectSnapshot, &ProjectSnapshot),
    apart: [&ProjectSnapshot; 2],
    lost: &dyn Fn(&Path) -> bool,
    beside: &StoreBeside<'_>,
) -> Result<Option<PulledEdits>> {
    let unlike =
        |project: &ProjectSnapshot| (project.unlike(studio).cloned()).collect::<HashSet<_>>();
    let mut differences = unlike(&project);
    let within = |path: &Path| scope.contains(path);
    let sides = (&project, studio);
    let none = &LeftAlone::default();
    let (mut baseline, _) = last_sync_of((last_sync, none), sides, &differences, &within)?;
    // No edit is meant by a store file that is gone and what went with it.
    let mut unknown = (baseline.entries).extract_if(|path, held| lost(path) && is_lost_text(held));
    let any_lost = baseline.entries.keys().any(|path| lost(path));
    for (path, held) in baseline.entries.iter_mut().filter(|_| any_lost) {
        if is_store_path(path)
            && project.entries.get(path) != Some(held)
            && let (SnapshotEntry::File(store), Some(SnapshotEntry::File(studio))) =
                (&*held, studio.entries.get(path))
            && let Some(store) = with_ids_since(store, studio)?
        {
            *held = SnapshotEntry::file(store);
        }
    }
    let mut stores = Vec::new();
    for (path, held) in baseline.entries.iter().filter(|(path, _)| lost(path)) {
        differences.insert(path.clone());
        project.entries.insert(path.clone(), held.clone());
        stores.extend(is_store_path(path).then(|| path.clone()));
    }
    let went = super::lost_stores::leave_what_moved(&mut project, &baseline, &stores, lost)?;
    (baseline.entries).extend(went.iter().filter_map(|path| unknown.remove_entry(path)));
    let sides = [&mut project, &mut baseline];
    super::lost_stores::leave_what_a_push_moved(sides, studio, &stores, lost)?;
    let sides = [&baseline, studio];
    let put_back = with_what_may_have_moved(&mut project, sides, &stores, &|_| true)?;
    differences.extend(put_back.paths);
    for [from, to] in scripts_in_other_form(&project, &stores, &[&baseline], false) {
        let text = project.entries.remove(&from);
        (project.entries).extend(text.map(|text| (to.clone(), text)));
        differences.extend([from, to]);
    }
    let [files, there] = apart;
    if !there.entries.is_empty() {
        for side in [&mut project, &mut baseline] {
            super::studio_order::stand_as_studio(side, files, there)?;
        }
        differences.extend(unlike(&project));
    }
    let sides = SnapshotSides {
        baseline: Some(&baseline),
        editor: &project,
        studio,
        paired: None,
        aligned: None,
        lost: &[],
        circles: &[],
        beside: Some(beside),
    };
    let (mut files, open, changes) = merge_snapshot_sides(
        &sides,
        ConflictPreference::Editor.into(),
        Some(&differences),
    )?;
    if !open.is_empty() {
        return Ok(None);
    }
    // Studio may have moved a script that nobody sent to where another one stands.
    let moved = (changes.editor.iter()).filter(|path| {
        is_source_path(path)
            && ![&baseline, &files]
                .iter()
                .any(|side| side.entries.contains_key(*path))
    });
    let moved = moved.filter_map(|path| Some((path, project.entries.get(path)?)));
    let mut moved = moved.collect::<Vec<_>>();
    if !moved.is_empty() {
        let new = (files.entries.iter())
            .filter(|(path, entry)| project.entries.get(*path) != Some(*entry))
            .map(|(_, entry)| entry)
            .collect::<Vec<_>>();
        moved.retain(|(_, text)| !new.contains(text));
    }
    // One that the last sync knows elsewhere went with what Studio removed.
    if !moved.is_empty() {
        let mut known = HashSet::new();
        for (path, entry) in &baseline.entries {
            if let SnapshotEntry::File(store) = entry
                && is_store_path(path)
            {
                known.extend(Store::of(store.clone()).rows()?.at.keys().cloned());
            }
        }
        let scripts = changes.editor_script_paths.values().flatten();
        let known = scripts.filter(|(id, _)| known.contains(*id));
        let known = known.map(|(_, path)| path).collect::<HashSet<_>>();
        if moved.iter().any(|(path, _)| !known.contains(path)) {
            return Ok(None);
        }
    }
    let conflicts = changes.settled;
    // No store of the files names a script that is new there, which can stand
    // where another one was.
    let named = changes.editor_script_paths.values().flatten();
    let named = named.map(|(_, path)| path).collect::<HashSet<_>>();
    let is_known = |path: &PathBuf| named.contains(path) || files.entries.contains_key(path);
    let is_new = |path: &PathBuf| {
        is_source_path(path)
            && !is_known(path)
            && !other_file_form(path).is_some_and(|other| is_known(&other))
    };
    let new = (changes.editor.iter()).filter(|path| is_new(path));
    let new = new
        .flat_map(|path| path.ancestors())
        .collect::<HashSet<_>>();
    let kept = project.entries.iter().filter(|(path, _)| {
        !changes.editor.contains(*path)
            || new.contains(path.as_path()) && !files.entries.contains_key(*path)
    });
    let kept = kept.map(|(path, entry)| (path.clone(), entry.clone()));
    let kept = kept.collect::<Vec<_>>();
    files.entries.extend(kept);
    // A folder that is new in Studio stands without the scripts that the files
    // removed: its instance would seem removed with them.
    let new = (changes.studio.iter()).filter(|path| {
        studio.entries.get(*path) == Some(&SnapshotEntry::Directory)
            && ![&baseline, &project, &files]
                .iter()
                .any(|side| side.entries.contains_key(*path))
    });
    let new = new.map(|path| (path.clone(), SnapshotEntry::Directory));
    let new = new.collect::<Vec<_>>();
    files.entries.extend(new);
    let removed = (conflicts.iter())
        .filter(|conflict| conflict.kind == ConflictKind::Removal)
        .filter_map(|conflict| Some(conflict.instance.as_ref()?.id.clone()))
        .collect::<HashSet<_>>();
    // A script Studio removed stays for its conflict alone, wherever it is now.
    let kept_script = |conflict: &Conflict| {
        let paths = changes.editor_script_paths.get(Path::new(&conflict.path))?;
        let script = paths.get(&conflict.instance.as_ref()?.id)?;
        [Some(script.clone()), other_file_form(script)]
            .into_iter()
            .flatten()
            .find(|path| project.entries.contains_key(path))
            .filter(|_| conflict.kind == ConflictKind::Removal)
    };
    // The files may have had the script in the other form of its file.
    let in_place = |path: PathBuf| match other_file_form(&path) {
        Some(other) if !files.entries.contains_key(&path) && files.entries.contains_key(&other) => {
            other
        }
        _ => path,
    };
    let conflicts = (conflicts.iter())
        .flat_map(|conflict| [Some(PathBuf::from(&conflict.path)), kept_script(conflict)])
        .flatten()
        .map(in_place)
        .collect::<BTreeSet<_>>();
    let settled = if conflicts.is_empty() {
        SettledFiles::new()
    } else {
        let lost = LostFiles::find(&sides)?;
        let own = lost.as_ref().map_or(&project, |lost| &lost.files);
        let sides = [&baseline, studio, &files, own];
        settled_beside(last_sync, sides, &differences, (&conflicts, &removed))?
    };
    let own = (changes.studio.into_iter())
        .filter(|path| !matches!(files.entries.get(path), Some(SnapshotEntry::Directory)))
        .collect();
    let mut back = Vec::new();
    for (path, id) in put_back.tops {
        if let Some(SnapshotEntry::File(store)) = files.entries.get(&path) {
            let store = Store::of(store.clone());
            let rows = store.rows()?;
            back.extend((rows.at.contains_key(&id)).then(|| rows.names(&id).join("/")));
        }
    }
    Ok(Some(PulledEdits {
        files,
        settled,
        own,
        conflicts: conflicts.into_iter().collect(),
        back,
    }))
}

/// What both sides hold after a pull that left the files' own at each of
/// `conflicts`: there still what the last sync left, so that each stays to be
/// decided. The sides are the last sync, Studio and the files as pulled and as
/// they were, with the scripts whose file is gone. `removed` has the instances
/// that one side removed and the other changed.
fn settled_beside(
    last_sync: &SyncedFiles,
    sides @ [_, studio, ..]: [&ProjectSnapshot; 4],
    differences: &HashSet<PathBuf>,
    (conflicts, removed): (&BTreeSet<PathBuf>, &HashSet<String>),
) -> Result<SettledFiles> {
    let synced = |path: &PathBuf| {
        let other = || last_sync.hashes.get(&other_file_form(path)?);
        last_sync.hashes.get(path).or_else(other).cloned()
    };
    let mut settled = (conflicts.iter())
        .map(|path| (path.clone(), synced(path)))
        .collect::<SettledFiles>();
    let in_a_store = |path: &PathBuf| is_store_path(path) || is_source_path(path);
    if !conflicts.iter().any(in_a_store) {
        return Ok(settled);
    }
    let mut stores = Vec::new();
    let changed = || differences.iter().filter(|path| is_store_path(path));
    let classes = |document: &SettingsBytecode| {
        let rows = document.instances.iter();
        rows.filter(|row| is_lua_source_class(&row.class_name))
            .map(|row| (row.settings_id.clone(), row.class_name.clone()))
            .collect::<HashMap<_, _>>()
    };
    let own = changed().map(|store| scripts_document(sides[3].entries.get(store)));
    let own = own
        .map(|store| Ok(classes(&store?)))
        .collect::<Result<Vec<_>>>()?;
    for store in changed() {
        let entries = sides.map(|side| side.entries.get(store));
        let named = |entries: [Option<&SnapshotEntry>; 4]| {
            let documents = entries.into_iter().map(scripts_document);
            let mut documents = documents.collect::<Result<Vec<_>>>()?;
            // One whose file is gone is a folder in the files as pulled.
            let here = classes(&documents[3]);
            for row in &mut documents[2].instances {
                let mut stores = std::iter::once(&here).chain(&own);
                let class = stores.find_map(|scripts| scripts.get(&row.settings_id));
                if let Some(class) = class.filter(|_| row.class_name == "Folder") {
                    row.class_name.clone_from(class);
                }
            }
            let files = documents.iter().zip(sides).map(|(document, side)| {
                let names = script_paths_of(document, store)?;
                Ok(script_files(names, |path| side.entries.contains_key(path)))
            });
            files.collect::<Result<Vec<_>>>()
        };
        let mut files = named(entries)?;
        let mut paths = files.iter().flat_map(HashMap::values).flatten();
        // One to be decided may be in this store in Studio alone.
        let taken_in = match entries[1] {
            Some(SnapshotEntry::File(theirs)) if !removed.is_empty() => {
                let theirs = Store::of(theirs.clone());
                let rows = theirs.rows()?;
                removed.iter().any(|id| rows.at.contains_key(id))
            }
            _ => false,
        };
        let contested =
            taken_in || conflicts.contains(store) || paths.any(|path| conflicts.contains(path));
        let mut aligned = [const { None }; 4];
        if contested
            && let [Some(base), theirs, Some(merged), own] = entries.map(|entry| match entry {
                Some(SnapshotEntry::File(bytes)) => Some(Store::of(bytes)),
                _ => None,
            })
        {
            let merged = merged.under_ids_of(&base)?;
            for (side, store) in [(1, theirs), (3, own)] {
                let store = store.map(|store| store.under_ids_of(&base)?.under_ids_of(&merged));
                aligned[side] = store.transpose()?;
            }
            aligned[2] = Some(merged);
        }
        let aligned = aligned.map(|store| Some(SnapshotEntry::file(store?.bytes.clone())));
        let entries = std::array::from_fn(|side| aligned[side].as_ref().or(entries[side]));
        if contested {
            files = named(entries)?;
        }
        let held = match entries {
            [
                Some(SnapshotEntry::File(base)),
                Some(SnapshotEntry::File(theirs)),
                Some(SnapshotEntry::File(files)),
                _,
            ] if contested => {
                let held = without_own_changes([base, theirs, files], removed)?;
                let digest = last_sync.keep(store, &held.bytes)?;
                settled.insert(store.clone(), Some(digest));
                Some(SnapshotEntry::file(held.bytes.clone()))
            }
            _ => None,
        };
        let names = script_paths_of(&scripts_document(held.as_ref().or(entries[1]))?, store)?;
        stores.push((files, script_files(names, |_| true)));
    }
    let scripts = stores.iter().flat_map(|(files, _)| &files[..2]);
    let scripts = scripts.flat_map(HashMap::values);
    settled.extend(scripts.map(|[_, script]| (script.clone(), None)));
    for (here, both) in &stores {
        for (id, [name, _]) in both {
            // One that moved is in another store on some side. Two scripts of
            // two stores may have one id as well.
            let [was, theirs, files, own] = std::array::from_fn(|side| {
                let elsewhere = stores.iter().filter(|(_, both)| !both.contains_key(id));
                let elsewhere = elsewhere.map(|(files, _)| files);
                (std::iter::once(here).chain(elsewhere)).find_map(|files| files[side].get(id))
            });
            let mut places = [was, theirs, files, own].into_iter().flatten().flatten();
            let contested = removed.contains(id) || places.any(|path| conflicts.contains(path));
            let text = match theirs.filter(|_| !contested) {
                Some([_, script]) => match studio.entries.get(script) {
                    Some(SnapshotEntry::File(text)) => Some(text.sha256().to_owned()),
                    _ => None,
                },
                None => was.or(theirs).and_then(|[_, script]| synced(script)),
            };
            settled.insert(file_in_place(name, [theirs, was]), text);
        }
    }
    Ok(settled)
}

/// The store that both sides hold where the files' third one was merged from
/// the other two, the last sync's and Studio's: without what the files alone
/// have, and with the last sync's of what both changed or, of `removed`, one
/// changed and the other removed.
fn without_own_changes(stores: [&Vec<u8>; 3], removed: &HashSet<String>) -> Result<Arc<Store>> {
    let [base, studio, files] = stores.map(|store| Store::of(store.clone()));
    let mut base = with_new_on_both(&base, [&studio, &files])?;
    let with_own = |base: &Arc<Store>| {
        let with_own = with_change(base, [&studio, &files], (None, &AHashSet::new()))?;
        // Those that both sides have elsewhere fell with what the files alone
        // removed there.
        let mut fell = gone_between(files.rows()?, with_own.rows()?);
        let had = base.rows()?;
        fell.retain(|id| had.get(id).is_some());
        anyhow::Ok((with_own, fell))
    };
    let (mut own_beside, mut fell) = with_own(&base)?;
    if !fell.is_empty() {
        base = placed_as_in(&files, &base, &fell)?;
        (own_beside, fell) = with_own(&base)?;
    }
    // Those below an instance that is new on both sides found no parent there.
    let mut own = gone_between(files.rows()?, studio.rows()?);
    let had = base.rows()?;
    own.retain(|id| had.get(id).is_none());
    own.extend(fell);
    own.extend(removed.iter().cloned());
    // One to be decided would fall with what held it, which may be gone from
    // both sides.
    let is = files.rows()?;
    for id in removed {
        let above = std::iter::successors(had.parent(id), |above| had.parent(above));
        own.extend(above.filter(|above| is.get(above).is_none()).cloned());
    }
    with_change(&base, [&own_beside, &files], (None, &own))
}

/// `base` with the instances that are new on both sides, each without the values
/// in which these differ.
fn with_new_on_both(base: &Arc<Store>, [studio, files]: [&Arc<Store>; 2]) -> Result<Arc<Store>> {
    let [theirs, here] = [studio.rows()?, files.rows()?];
    let mut new = gone_between(theirs, base.rows()?);
    new.retain(|id| theirs.place(id) == here.place(id));
    if new.is_empty() {
        return Ok(Arc::clone(base));
    }
    let (there, mut is) = (studio.values_of(&new)?, files.values_of(&new)?);
    let mut new = new.iter().collect::<Vec<_>>();
    new.sort_unstable_by_key(|id| theirs.at[*id]);
    base.changed(&[], |both| {
        for id in new {
            let parent = theirs.parent(id).filter(|id| both.at.contains_key(*id));
            if let (Some(parent), Some(was), Some(mut held)) =
                (parent, there.get(id), is.remove(id))
            {
                (held.properties).retain(|name, value| was.properties.get(name) == Some(value));
                (held.attributes).retain(|name, value| was.attributes.get(name) == Some(value));
                both.add(held, parent);
            }
        }
        Ok(())
    })
}

/// The store `base` with the instances `ids` below what holds them in `files`,
/// where it has that.
fn placed_as_in(files: &Store, base: &Arc<Store>, ids: &AHashSet<String>) -> Result<Arc<Store>> {
    let now = files.rows()?;
    base.changed(&[], |both| {
        for row in both.at_ids(ids) {
            let instances = &both.document.instances;
            let parent = now.parent(&instances[row].settings_id);
            let parent = parent.and_then(|parent| both.at.get(parent)).copied();
            let mut above = std::iter::successors(parent, |above| instances[*above].parent_index);
            if parent.is_some() && above.all(|above| above != row) {
                both.document_mut().instances[row].parent_index = parent;
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::support::{settings_document, settings_instance};

    /// A store of folders, each with its id, name and the row of its parent.
    fn folders(rows: &[(&str, &str, usize)]) -> Vec<u8> {
        let root = settings_instance("root", "Workspace", "Workspace", None);
        let rows = rows
            .iter()
            .map(|(id, name, parent)| settings_instance(*id, *name, "Folder", Some(*parent)));
        let rows = std::iter::once(root).chain(rows).collect();
        encode_settings_bytecode(&settings_document(rows)).unwrap()
    }

    fn held(sides: [&[(&str, &str, usize)]; 3], removed: &[&str]) -> Vec<String> {
        let [base, studio, files] = sides.map(folders);
        let removed = removed.iter().map(|id| id.to_string()).collect();
        let held = without_own_changes([&base, &studio, &files], &removed).unwrap();
        let rows = held.rows().unwrap();
        let mut places = (rows.at.keys())
            .map(|id| rows.names(id).join("/"))
            .collect::<Vec<_>>();
        places.sort();
        places
    }

    /// An empty folder leaves with its instance, and one that somebody removed
    /// from the disk stays known until a push tells of it.
    #[test]
    fn an_empty_folder_leaves_the_baseline_with_its_instance() -> Result<()> {
        let root = crate::tests::support::temp_dir("baseline-empty-folder");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        let service = PathBuf::from("src/Workspace");
        fs::create_dir_all(root.join(&service).join("Here"))?;
        let store = PathBuf::from("src/Workspace/__roblox_sync_settings.renium");
        let here = ("here", "Here", 0);
        let lost = ("lost", "Lost", 0);
        let [was, now] = [
            folders(&[("a", "A", 0), ("b", "B", 1), here, lost]),
            folders(&[here, lost]),
        ];
        let synced = [&was, &now].map(|bytes| SyncedFiles {
            hashes: Arc::new(PathMap::from([(store.clone(), sha256_hex(bytes))])),
            ..Default::default()
        });
        let names = ["A", "A/B", "A/B/C", "Here", "Lost"];
        let mut held = ProjectSnapshot::default();
        let empty = names.map(|name| (service.join(name), SnapshotEntry::Directory));
        held.entries.extend(empty);
        held.entries.insert(store.clone(), SnapshotEntry::file(was));
        let (after, _) = baseline_after(
            held,
            (&root, &["src".into()]),
            [&synced[0], &synced[1]],
            HashMap::from([(store, now)]),
            |_| true,
        )?;
        let left = names.map(|name| after.entries.contains_key(service.join(name)));
        assert_eq!(left, [false, false, false, true, true]);
        Ok(())
    }

    /// Nor does one that still holds a file, or stands on the disk.
    #[test]
    fn only_empty_folders_that_are_gone_leave_with_their_instances() -> Result<()> {
        let root = crate::tests::support::temp_dir("folders-gone-with-instances");
        let _cleanup = crate::system::files::OnDrop::new(|| _ = fs::remove_dir_all(&root));
        let service = PathBuf::from("src/Workspace");
        fs::create_dir_all(root.join(&service).join("Stands"))?;
        let rows = [("a", "Gone", 0), ("b", "Holds", 0), ("c", "Stands", 0)];
        let sides = store_sides([&folders(&rows), &folders(&[])]);
        let store = service.join("__roblox_sync_settings.renium");
        let mut project = ProjectSnapshot::default();
        for name in ["Gone", "Holds", "Holds/Below", "Stands"] {
            let folder = (service.join(name), SnapshotEntry::Directory);
            project.entries.extend([folder]);
        }
        let script = service.join("Holds/Below/Script.luau");
        (project.entries).insert(script, SnapshotEntry::file(b"return 1"));
        let gone = folders_gone_with_instances(&root, &project, &[(store, sides)].into())?;
        assert_eq!(gone, [service.join("Gone")]);
        Ok(())
    }

    /// What a pull of some services finds in another one of them did not stay
    /// unseen, and what stood below it goes to what is left above.
    #[test]
    fn a_removal_stays_in_mind_unless_the_pull_saw_where_it_went() -> Result<()> {
        let kept = ("kept", "Kept", 0);
        let was = folders(&[("a", "A", 0), ("b", "B", 1), ("c", "C", 0), kept]);
        let now = folders(&[kept]);
        let places = |seen: &[&[(&str, &str, usize)]]| -> Result<Option<Vec<String>>> {
            let seen = seen.iter().map(|rows| folders(rows).into());
            let seen = seen.collect::<Vec<FileBytes>>();
            let sides = [&was, &now, &now].map(|store| store.clone().into());
            let Some((store, left, holds_scripts)) =
                with_removed_unseen(sides, &HashSet::new(), &seen)?
            else {
                return Ok(None);
            };
            assert!(!holds_scripts);
            let store = Store::of(store);
            let rows = store.rows()?;
            let mut places = (rows.at.keys())
                .filter(|id| left.contains(*id))
                .map(|id| rows.names(id).join("/"))
                .collect::<Vec<_>>();
            places.sort();
            assert_eq!(
                (left.len(), rows.at.len()),
                (places.len(), places.len() + 2)
            );
            Ok(Some(places))
        };
        let all = ["Workspace/A", "Workspace/A/B", "Workspace/C"];
        assert_eq!(places(&[])?, Some(all.map(String::from).to_vec()));
        let left = ["Workspace/B", "Workspace/C"];
        let seen: &[(&str, &str, usize)] = &[("a", "A", 0)];
        assert_eq!(places(&[seen])?, Some(left.map(String::from).to_vec()));
        let others: &[(&str, &str, usize)] = &[("b", "B", 0), ("c", "C", 0)];
        assert_eq!(places(&[seen, others])?, None);
        let sides = [&now, &now, &now].map(|store| store.clone().into());
        assert!(with_removed_unseen(sides, &HashSet::new(), &[])?.is_none());
        Ok(())
    }

    /// Files as the last sync has them do not name it otherwise either.
    #[test]
    fn only_a_store_that_changed_since_names_what_moved_by_its_new_place() -> Result<()> {
        let root = crate::tests::support::temp_dir("refer-to-moved");
        let _cleanup = crate::system::files::OnDrop::new(|| _ = fs::remove_dir_all(&root));
        let target = |name: &str| {
            let service = settings_instance("ss", "ServerStorage", "ServerStorage", None);
            let target = settings_instance("target", name, "Folder", Some(0));
            settings_document(vec![service, target])
        };
        let holder = |attribute: &str| -> Result<Vec<u8>> {
            let service = settings_instance("rs", "ReplicatedStorage", "ReplicatedStorage", None);
            let mut holder = settings_instance("holder", "Holder", "ObjectValue", Some(0));
            let place = json!({
                "_type": "Ref", "settingsId": "target", "pathSegments": ["ServerStorage", "Old"],
            });
            holder.properties.insert("Value".into(), place);
            (holder.attributes).insert("Kind".into(), json!(attribute));
            encode_settings_bytecode(&settings_document(vec![service, holder]))
        };
        let path = PathBuf::from("instances/ReplicatedStorage.renium");
        let moved_store = PathBuf::from("instances/ServerStorage.renium");
        let store = holder("synced")?;
        let files = SyncedFiles {
            path: root.join("state/synced.json"),
            hashes: Arc::new(PathMap::from([(path.clone(), sha256_hex(&store))])),
            ..Default::default()
        };
        files.keep(&path, store.clone())?;
        fs::create_dir_all(root.join("instances"))?;
        for (now, is_named_anew) in [(store.clone(), false), (holder("edited")?, true)] {
            fs::write(root.join(&path), now)?;
            let moved = [target("Old"), target("New")].map(Arc::new);
            let mut settled = SettledFiles::new();
            let moved = BTreeMap::from([(moved_store.clone(), moved)]);
            refer_to_moved((&files, &root), moved, |_| true, &mut settled)?;
            let digest = settled.get(&path).cloned().flatten();
            assert_eq!(digest.is_some(), is_named_anew);
            if let Some(digest) = digest {
                let kept = files.kept_as(&path, &digest).context("no copy")?;
                let kept = decode_settings_bytecode(&kept)?;
                let place = &kept.instances[1].properties["Value"]["pathSegments"];
                assert_eq!(*place, json!(["ServerStorage", "New"]));
            }
        }
        Ok(())
    }

    #[test]
    fn a_store_takes_the_id_of_studios_service_for_the_row_of_the_service() -> Result<()> {
        let store = |ids: [&str; 2], service: usize| {
            let mut rows = vec![settings_instance(ids[1], "Part", "Folder", Some(service))];
            let root = settings_instance(ids[0], "Workspace", "Workspace", None);
            rows.insert(service, root);
            Ok::<_, anyhow::Error>(Store::of(encode_settings_bytecode(&settings_document(
                rows,
            ))?))
        };
        let studio = store(["studio", "part"], 0)?;
        for service in [0, 1] {
            let own = store(["made", "part"], service)?;
            let taken = Arc::clone(&own).under_root_of(&studio)?;
            let rows = &taken.rows()?.document.instances;
            let ids = rows.iter().map(|row| (&*row.settings_id, &*row.name));
            let ids = ids.collect::<BTreeMap<_, _>>();
            assert_eq!(ids, [("part", "Part"), ("studio", "Workspace")].into());
        }
        // One that has it already is not written again.
        let other = store(["studio", "other"], 0)?;
        let same = Arc::clone(&studio).under_root_of(&other)?;
        assert!(Arc::ptr_eq(&same, &studio));
        Ok(())
    }

    /// Where both sides gave values alone, no instance is looked for elsewhere.
    #[test]
    fn values_alone_are_told_from_what_changes_the_instances() -> Result<()> {
        let store = |values: [&str; 2], rows: usize| {
            let root = settings_instance("root", "Workspace", "Workspace", None);
            let mut part = settings_instance("part", "Part", "Folder", Some(0));
            for (name, value) in ["Files", "Studio"].into_iter().zip(values) {
                part.attributes.insert(name.into(), json!(value));
            }
            let more = settings_instance("more", "More", "Folder", Some(0));
            let all = [root, part, more].into_iter().take(rows).collect();
            encode_settings_bytecode(&settings_document(all))
        };
        let (was, now) = (store(["old", "old"], 2)?, store(["new", "old"], 2)?);
        let after = values_beside_own_changes([&was, &now, &store(["old", "own"], 2)?])?;
        let after = after.flatten().context("these are values alone")?;
        let attributes = decode_settings_bytecode(&after)?.instances[1]
            .attributes
            .clone();
        let wanted = json!({"Files": "new", "Studio": "own"});
        assert_eq!(json!(attributes), wanted);
        let more = values_beside_own_changes([&was, &now, &store(["old", "own"], 3)?])?;
        assert!(more.is_none());
        Ok(())
    }

    #[test]
    fn what_the_files_alone_have_is_not_held_by_both() {
        // Both sides gave the folder another name, and moved the same one there.
        let sides: [&[_]; 3] = [
            &[("shelf", "Shelf", 0), ("box", "Box", 1)],
            &[
                ("shelf", "Shelf", 0),
                ("new", "Theirs", 0),
                ("box", "Box", 2),
            ],
            &[("new", "Mine", 0), ("box", "Box", 1), ("pin", "Pin", 2)],
        ];
        let places = ["Workspace", "Workspace/Shelf", "Workspace/Shelf/Box"];
        assert_eq!(held(sides, &[]), places);
    }

    #[test]
    fn what_is_new_on_both_sides_is_held_without_what_differs() {
        let store = |mark: Option<i32>| {
            let mut rows = vec![settings_instance("root", "Workspace", "Workspace", None)];
            if let Some(mark) = mark {
                let mut lamp = settings_instance("lamp", "Lamp", "Part", Some(0));
                lamp.attributes.insert("Same".into(), json!(1));
                lamp.attributes.insert("Mark".into(), json!(mark));
                rows.push(lamp);
            }
            Store::of(encode_settings_bytecode(&settings_document(rows)).unwrap())
        };
        let (base, studio, files) = (store(None), store(Some(2)), store(Some(3)));
        let both = with_new_on_both(&base, [&studio, &files]).unwrap();
        let lamp = both.values_of([&"lamp".to_string()]).unwrap();
        let held = lamp["lamp"].attributes.keys().collect::<Vec<_>>();
        assert_eq!(held, ["Same"]);
        let same = with_new_on_both(&both, [&studio, &files]).unwrap();
        assert!(
            Arc::ptr_eq(&both, &same),
            "the store is written for nothing"
        );
    }

    #[test]
    fn an_attribute_says_what_it_says_whatever_its_name_is() {
        let [one, other] = ["rbxassetid://7", "http://www.roblox.com/asset/?id=7"].map(|text| {
            let mut row = settings_instance("row", "Row", "Folder", None);
            row.attributes.insert("IconContent".into(), json!(text));
            Store::of(encode_settings_bytecode(&settings_document(vec![row])).unwrap())
        });
        let edited = EditedValues {
            names: ["@IconContent".to_string()].into(),
            ids: vec!["row".into()],
        };
        let was = one.values_of(&edited.ids).unwrap();
        let found = (&[edited][..], &FoundValues::default());
        let own = own_values_beside(Some(&other), (&one, was), found).unwrap();
        let synced = own.synced.into_values().collect::<Vec<_>>();
        assert_eq!(synced, [Some(json!("http://www.roblox.com/asset/?id=7"))]);
    }
}
