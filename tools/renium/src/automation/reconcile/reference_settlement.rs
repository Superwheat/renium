//! References between stores after a merge.
//!
//! Each store is merged by itself. One side can remove an instance of one
//! store while the other side points a reference in another store at it:
//! each store changed on one side only, both merges are clean, and the
//! reference is left without a target. This pass looks at the merged stores
//! together and settles such a reference the way one store's merge settles
//! its own: by the side its conflict takes, the instance comes back when
//! that side still has it, and the reference is cleared when that side
//! removed it; an open conflict changes neither. An instance that comes back
//! is settled in turn, with the references it holds into its own store,
//! which follow the side that brought it back. Where the merge keeps an
//! instance that one side removed, the references that side cleared with it
//! come back too. A target that stands in another store now is none removed:
//! the reference follows it.

use super::*;
use crate::bytecode::edit::{instance_path_key, instance_path_parts_key};
use crate::bytecode::references::PlacedStores;
use crate::editor::paths::{build_editor_instance_paths, build_editor_instance_paths_for_indices};
use crate::project::structural::{MovedReference, moved_references_between_documents};
use crate::project::version_control::{names_nothing, restore_removed_instances};
use crate::settings::bytecode::blocks::same_structure_frame;
use crate::settings::bytecode::{
    SETTINGS_REFERENCE_SELECTOR_KEYS, for_each_reference, for_each_reference_mut,
    strict_reference_path,
};
use crate::settings::instance::rows_by_id;
use crate::settings::tree::{editor_service_root_index, settings_children_by_parent};
use crate::snapshot::export::is_store_of;

fn is_store_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(is_service_settings_file_name)
}

fn store_service(document: &SettingsBytecode) -> Option<&str> {
    document
        .instances
        .iter()
        .find(|instance| instance.parent_index.is_none())
        .map(|instance| instance.name.as_str())
}

fn reference_id(reference: &Map<String, Value>) -> Option<&str> {
    reference
        .get("settingsId")
        .or_else(|| reference.get("instanceId"))
        .and_then(Value::as_str)
}

fn reference_service(reference: &Map<String, Value>) -> Option<&str> {
    reference
        .get("pathSegments")
        .and_then(Value::as_array)
        .and_then(|segments| segments.first())
        .and_then(Value::as_str)
}

/// The store of `project` at `path` where a reference to an instance the
/// project has nowhere names none, which is all Studio can hold of it.
/// `None` where it has no such reference.
pub(super) fn without_lost_references(
    project: &ProjectSnapshot,
    path: &Path,
) -> Result<Option<SnapshotEntry>> {
    let mut held = HashMap::new();
    for (path, entry) in &project.entries {
        if let SnapshotEntry::File(bytes) = entry
            && is_store_path(path)
        {
            let instances = SettingsBytecode::decode_structure(bytes)?.instances;
            let ids = instances.into_iter().map(|instance| instance.settings_id);
            let service = crate::project::storage::store_service_name(path);
            held.insert(service, ids.collect::<HashSet<_>>());
        }
    }
    let own = crate::project::storage::store_service_name(path);
    let mut document = settings_document(project.entries.get(path))?;
    let mut lost = false;
    let records = (document.instances.iter_mut())
        .flat_map(|instance| [&mut instance.properties, &mut instance.attributes]);
    for value in records.flat_map(|record| record.values_mut()) {
        for_each_reference_mut(value, &mut |reference| {
            let service = reference_service(reference).map(str::to_string);
            let ids = held.get(&service.or_else(|| own.clone()));
            if reference_id(reference)
                .zip(ids)
                .is_some_and(|(id, ids)| !ids.contains(id))
            {
                lost = true;
                for selector in SETTINGS_REFERENCE_SELECTOR_KEYS {
                    reference.remove(selector);
                }
            }
        });
    }
    let store = lost
        .then(|| encode_settings_bytecode(&document))
        .transpose()?;
    Ok(store.map(SnapshotEntry::file))
}

fn classes_by_exact_path(document: &SettingsBytecode, service: &str) -> HashMap<String, String> {
    build_editor_instance_paths(document, service)
        .into_iter()
        .zip(&document.instances)
        .filter_map(|(path, instance)| {
            let path = path?;
            Some((
                instance_path_parts_key(&path.path_segments, &path.path_ordinals),
                instance.class_name.clone(),
            ))
        })
        .collect()
}

/// The instances of one store that the merge's base had and the merged
/// store lacks.
struct LostTargets {
    store: PathBuf,
    service: String,
    /// The store as the base had it and as the merge has it: names, classes,
    /// ids and parents.
    base: Arc<SettingsBytecode>,
    merged: Arc<SettingsBytecode>,
    paths: HashMap<usize, EditorInstancePath>,
    names: InstanceNames<'static>,
    by_id: HashMap<String, usize>,
    by_exact_path: HashMap<String, usize>,
    by_segments: HashMap<String, usize>,
    /// Those that the side which kept them has under another name or in
    /// another place, by their exact path there.
    by_path_since: HashMap<String, usize>,
    /// Read for a reference that names one of them by its path alone.
    kept: std::cell::OnceCell<KeptTargets>,
}

/// What tells whether a path that led to a lost instance led to it alone and
/// leads nowhere now.
struct KeptTargets {
    base_ids: HashSet<String>,
    /// How many instances of the base stand at each path without ordinals.
    base_segments: HashMap<String, usize>,
    /// The exact paths of the instances the merged store holds.
    merged_paths: HashSet<String>,
}

impl LostTargets {
    fn find(
        store: &Path,
        base: &SnapshotEntry,
        merged: &SnapshotEntry,
    ) -> Result<Option<(String, Self)>> {
        let (SnapshotEntry::File(base), SnapshotEntry::File(merged)) = (base, merged) else {
            return Ok(None);
        };
        if base == merged || same_structure_frame(base, merged) {
            return Ok(None);
        }
        let read = SettingsBytecode::held_structure;
        let (base, merged) = rayon::join(|| read(base), || read(merged));
        let (base, merged) = (base?, merged?);
        let Some(service) = store_service(&base).map(str::to_string) else {
            return Ok(None);
        };
        let lost = (rows_by_id(&base.instances, &merged.instances)
            .iter()
            .enumerate())
        .filter_map(|(index, kept)| kept.is_none().then_some(index))
        .collect::<Vec<_>>();
        if lost.is_empty() {
            return Ok(None);
        }
        let paths = build_editor_instance_paths_for_indices(&base, &service, &lost);
        let by_id = (paths.keys())
            .map(|index| (base.instances[*index].settings_id.clone(), *index))
            .collect();
        let by_exact_path = (paths.iter())
            .map(|(index, path)| {
                let key = instance_path_parts_key(&path.path_segments, &path.path_ordinals);
                (key, *index)
            })
            .collect();
        let by_segments = (paths.iter())
            .map(|(index, path)| (instance_path_key(&path.path_segments), *index))
            .collect();
        Ok(Some((
            service.clone(),
            Self {
                store: store.to_path_buf(),
                service,
                base,
                merged,
                paths,
                names: InstanceNames::default(),
                by_id,
                by_exact_path,
                by_segments,
                by_path_since: HashMap::new(),
                kept: std::cell::OnceCell::new(),
            },
        )))
    }

    /// Knows them by the paths that `side`, which kept them, has now too.
    fn note_paths_of(&mut self, side: &SnapshotEntry) -> Result<()> {
        let SnapshotEntry::File(store) = side else {
            return Ok(());
        };
        let store = SettingsBytecode::held_structure(store)?;
        let rows = rows_by_id(&self.base.instances, &store.instances);
        let targets = (self.paths.keys())
            .filter_map(|target| Some((rows[*target]?, *target)))
            .collect::<HashMap<_, _>>();
        let rows = targets.keys().copied().collect::<Vec<_>>();
        let paths = build_editor_instance_paths_for_indices(&store, &self.service, &rows);
        self.by_path_since = (paths.into_iter())
            .map(|(row, path)| {
                let key = instance_path_parts_key(&path.path_segments, &path.path_ordinals);
                (key, targets[&row])
            })
            .filter(|(key, _)| !self.by_exact_path.contains_key(key))
            .collect();
        Ok(())
    }

    fn kept(&self) -> &KeptTargets {
        self.kept.get_or_init(|| {
            let mut base_segments = HashMap::new();
            for path in (build_editor_instance_paths(&self.base, &self.service).iter()).flatten() {
                *(base_segments.entry(instance_path_key(&path.path_segments))).or_insert(0) += 1;
            }
            KeptTargets {
                base_ids: (self.base.instances.iter())
                    .map(|instance| instance.settings_id.clone())
                    .collect(),
                base_segments,
                merged_paths: (build_editor_instance_paths(&self.merged, &self.service).iter())
                    .flatten()
                    .map(|path| instance_path_parts_key(&path.path_segments, &path.path_ordinals))
                    .collect(),
            }
        })
    }

    /// The lost instance a reference names. An id of the store decides: the
    /// instance with it is the target, lost or kept, whatever stands at the
    /// reference's path now. Without one the path does, and a path the
    /// merged store still resolves keeps a target, as the place build takes
    /// the path when the id names nothing.
    fn named(&self, reference: &Map<String, Value>) -> Option<usize> {
        let id = reference_id(reference);
        if let Some(index) = id.and_then(|id| self.by_id.get(id)) {
            return Some(*index);
        }
        let (segments, ordinals) = strict_reference_path(reference).ok().flatten()?;
        let (key, index) = match &ordinals {
            Some(ordinals) => {
                let key = instance_path_parts_key(&segments, ordinals);
                if let Some(index) = self.by_path_since.get(&key).filter(|_| id.is_none()) {
                    return Some(*index);
                }
                let index = *self.by_exact_path.get(&key)?;
                (key, index)
            }
            None => {
                let key = instance_path_key(&segments);
                let index = *self.by_segments.get(&key)?;
                (key, index)
            }
        };
        let kept = self.kept();
        let leads_there_alone = match ordinals {
            Some(_) => !kept.merged_paths.contains(&key),
            None => kept.base_segments[&key] == 1,
        };
        let names_another = id.is_some_and(|id| kept.base_ids.contains(id));
        (leads_there_alone && !names_another).then_some(index)
    }

    fn exact_path(&self, index: usize) -> Option<String> {
        (self.paths.get(&index))
            .map(|path| instance_path_parts_key(&path.path_segments, &path.path_ordinals))
    }

    fn label(&self, index: usize) -> String {
        self.names.dotted(&self.base, index)
    }
}

/// One side of the merge, read store by store as the settlement asks.
struct Side<'a> {
    snapshot: &'a ProjectSnapshot,
    instances: HashMap<PathBuf, (HashSet<String>, HashMap<String, String>)>,
    documents: HashMap<PathBuf, Option<SettingsBytecode>>,
}

impl<'a> Side<'a> {
    fn new(snapshot: &'a ProjectSnapshot) -> Self {
        Self {
            snapshot,
            instances: HashMap::new(),
            documents: HashMap::new(),
        }
    }

    /// Whether the side still has the instance: under its id, or at its
    /// path when the side numbers its instances differently. An instance of
    /// another class at that path is one that took its place.
    fn has_target(&mut self, lost: &LostTargets, service: &str, index: usize) -> Result<bool> {
        if !self.instances.contains_key(&lost.store) {
            let held = match self.snapshot.entries.get(&lost.store) {
                Some(SnapshotEntry::File(bytes)) => {
                    let document = SettingsBytecode::held_structure(bytes)?;
                    (
                        document
                            .instances
                            .iter()
                            .map(|instance| instance.settings_id.clone())
                            .collect(),
                        classes_by_exact_path(&document, service),
                    )
                }
                _ => Default::default(),
            };
            self.instances.insert(lost.store.clone(), held);
        }
        let (ids, classes) = &self.instances[&lost.store];
        let target = &lost.base.instances[index];
        Ok(ids.contains(&target.settings_id)
            || lost
                .exact_path(index)
                .is_some_and(|path| classes.get(&path) == Some(&target.class_name)))
    }

    /// Whether the side's copy of a store holds this reference: its path is
    /// the one the target had when that store was written.
    fn has_reference(&mut self, store: &Path, reference: &Map<String, Value>) -> Result<bool> {
        if !self.documents.contains_key(store) {
            let document = match self.snapshot.entries.get(store) {
                entry @ Some(SnapshotEntry::File(_)) => Some(decoded_settings_document(entry)?),
                _ => None,
            };
            self.documents.insert(store.to_path_buf(), document);
        }
        let Some(document) = &self.documents[store] else {
            return Ok(false);
        };
        let mut found = false;
        for instance in &document.instances {
            for value in instance
                .properties
                .values()
                .chain(instance.attributes.values())
            {
                for_each_reference(value, &mut |held| {
                    found |= reference_id(held) == reference_id(reference)
                        && (held.get("pathSegments") == reference.get("pathSegments")
                            || reference_id(held).is_some()
                                && reference_service(held) == reference_service(reference));
                });
            }
        }
        Ok(found)
    }
}

/// A reference of a merged store to an instance a store lost.
struct BrokenReference {
    store: PathBuf,
    instance: usize,
    attribute: bool,
    field: String,
    reference: Map<String, Value>,
    service: String,
    target: usize,
    /// The side that brought the holder back, when the settlement did.
    follows: Option<ConflictSide>,
}

impl BrokenReference {
    fn record<'a>(&self, holder: &'a SettingsBytecodeInstance) -> &'a Map<String, Value> {
        if self.attribute {
            &holder.attributes
        } else {
            &holder.properties
        }
    }
}

/// The references to lost instances: every one that leads into another
/// store, and those the instances in `restored` (put back by the settlement,
/// by store, with the side that brought each back) hold into their own
/// store, which no store's merge has seen.
fn broken_references(
    merged: &PathMap<SnapshotEntry>,
    lost: &BTreeMap<String, LostTargets>,
    restored: &BTreeMap<PathBuf, HashMap<String, ConflictSide>>,
    holders: &mut BTreeMap<PathBuf, SettingsBytecode>,
) -> Result<Vec<BrokenReference>> {
    let mut broken = Vec::new();
    for (path, entry) in merged {
        let SnapshotEntry::File(bytes) = entry else {
            continue;
        };
        if !is_store_path(path) {
            continue;
        }
        let needles = (lost.iter())
            .filter(|(_, lost)| lost.store != *path || restored.contains_key(path))
            .map(|(service, _)| vec![service.clone()])
            .collect::<Vec<_>>();
        if needles.is_empty() {
            continue;
        }
        let Some(mut document) =
            SettingsBytecode::decode_if_contains_any_string_set(bytes, &needles)?
        else {
            continue;
        };
        if restored.contains_key(path) {
            stabilize_settings_reference_ids(&mut document);
        }
        let Some(holder_service) = store_service(&document).map(str::to_string) else {
            continue;
        };
        let found = broken.len();
        let restored = restored.get(path);
        for (instance, holder) in document.instances.iter().enumerate() {
            let follows = restored.and_then(|ids| ids.get(&holder.settings_id).copied());
            let restored = follows.is_some();
            for (attribute, record) in [(false, &holder.properties), (true, &holder.attributes)] {
                for (field, value) in record {
                    for_each_reference(value, &mut |reference| {
                        let service = match reference_service(reference) {
                            Some(service) if service != holder_service => service,
                            _ if restored => holder_service.as_str(),
                            _ => return,
                        };
                        if let Some(target) =
                            lost.get(service).and_then(|lost| lost.named(reference))
                        {
                            broken.push(BrokenReference {
                                store: path.clone(),
                                instance,
                                attribute,
                                field: field.clone(),
                                reference: reference.clone(),
                                service: service.to_string(),
                                target,
                                follows,
                            });
                        }
                    });
                }
            }
        }
        if broken.len() > found {
            holders.insert(path.clone(), document);
        }
    }
    Ok(broken)
}

/// Gives Studio's document of a merge the instances it holds unread that a
/// rewrite of the merged store, from `before` to `after`, changed.
fn read_where_rewritten(
    studio: &mut SettingsBytecode,
    before: &SettingsBytecode,
    after: &SettingsBytecode,
) {
    let after = (after.instances.iter())
        .map(|instance| (instance.settings_id.as_str(), instance))
        .collect::<HashMap<_, _>>();
    let rewritten = (before.instances.iter())
        .filter(|before| {
            (after.get(before.settings_id.as_str())).is_none_or(|after| {
                after.properties != before.properties || after.attributes != before.attributes
            })
        })
        .map(|instance| (instance.settings_id.as_str(), instance))
        .collect::<HashMap<_, _>>();
    for instance in &mut studio.instances {
        if crate::settings::held::stands_unchanged(&instance.properties)
            && let Some(held) = rewritten.get(instance.settings_id.as_str())
        {
            instance.properties.clone_from(&held.properties);
            instance.attributes.clone_from(&held.attributes);
        }
    }
}

/// The merge as the settlement rewrites it.
struct MergeOutcome<'a> {
    sides: &'a SnapshotSides<'a>,
    merged: &'a mut PathMap<SnapshotEntry>,
    changes: &'a mut MergeChanges,
}

impl MergeOutcome<'_> {
    /// Replaces a merged store and records what that means for each side.
    /// The files are compared with the result. Studio matched the store
    /// before the rewrite when it was not marked changed, so it now differs
    /// and is paired by that earlier content.
    fn rewrite_store(
        &mut self,
        path: &Path,
        before: SettingsBytecode,
        document: &SettingsBytecode,
    ) -> Result<()> {
        self.merged.insert(
            path.to_path_buf(),
            SnapshotEntry::file(encode_settings_bytecode(document)?),
        );
        let unchanged_in_files = match self.sides.editor.entries.get(path) {
            Some(entry) => settings_documents_equivalent(
                &settings_document(Some(entry))?,
                &settings_document(self.merged.get(path))?,
            ),
            None => false,
        };
        if unchanged_in_files {
            self.changes.editor.remove(path);
        } else {
            self.changes.editor.insert(path.to_path_buf());
        }
        if self.changes.studio.insert(path.to_path_buf()) {
            self.changes
                .aligned_studio
                .insert(path.to_path_buf(), before);
        } else if let Some(aligned) = self.changes.aligned_studio.get_mut(path) {
            read_where_rewritten(aligned, &before, document);
        }
        Ok(())
    }

    /// Gives restored scripts their source files back: the merge dropped
    /// each with its instance, and the side that brought it back still has
    /// it.
    fn restore_script_sources(
        &mut self,
        store: &Path,
        restored: &HashSet<String>,
        preferred: &ProjectSnapshot,
    ) -> Result<()> {
        let merged_paths = script_paths_by_settings_id(self.merged, store)?;
        let preferred_paths = script_paths_by_settings_id(&preferred.entries, store)?;
        for settings_id in restored {
            let (Some(path), Some(source)) = (
                merged_paths.get(settings_id),
                preferred_paths
                    .get(settings_id)
                    .and_then(|path| preferred.entries.get(path)),
            ) else {
                continue;
            };
            self.merged.insert(path.clone(), source.clone());
            for (side, changed) in [
                (self.sides.editor, &mut self.changes.editor),
                (self.sides.studio, &mut self.changes.studio),
            ] {
                if entries_equivalent(path, side.entries.get(path), Some(source)) {
                    changed.remove(path);
                } else {
                    changed.insert(path.clone());
                }
            }
        }
        Ok(())
    }

    /// Has the given references of one merged store name what each `leads_to`,
    /// or nothing.
    fn refer_anew<'m>(
        &mut self,
        store: &Path,
        document: &mut SettingsBytecode,
        references: Vec<BrokenReference>,
        leads_to: impl Fn(&BrokenReference) -> Option<&'m MovedReference>,
    ) -> Result<()> {
        let before = settings_document(self.merged.get(store))?;
        for reference in references {
            let target = leads_to(&reference);
            let holder = &mut document.instances[reference.instance];
            let record = if reference.attribute {
                &mut holder.attributes
            } else {
                &mut holder.properties
            };
            let Some(value) = record.get_mut(&reference.field) else {
                continue;
            };
            for_each_reference_mut(value, &mut |held| {
                if *held != reference.reference {
                    return;
                }
                match target {
                    Some(target) => target.name_in(held),
                    None => {
                        for selector in SETTINGS_REFERENCE_SELECTOR_KEYS {
                            held.remove(selector);
                        }
                    }
                }
            });
            if target.is_some() {
                self.changes.named.insert(store.to_path_buf());
            }
        }
        self.rewrite_store(store, before, document)
    }

    /// Puts lost instances of one store back, as the merge's base had them.
    /// Returns the ids of the instances the store gained.
    fn restore_targets(
        &mut self,
        store: &Path,
        settings_ids: &HashSet<String>,
        baseline: &ProjectSnapshot,
        preferred: &ProjectSnapshot,
    ) -> Result<HashSet<String>> {
        let before = settings_document(self.merged.get(store))?;
        let mut source = settings_document(baseline.entries.get(store))?;
        remove_reconciliation_derived_properties(&mut source);
        let restored = restore_removed_instances(&before, &source, settings_ids);
        let held = before
            .instances
            .iter()
            .map(|instance| instance.settings_id.as_str())
            .collect::<HashSet<_>>();
        let restored_ids = restored
            .instances
            .iter()
            .filter(|instance| !held.contains(instance.settings_id.as_str()))
            .map(|instance| instance.settings_id.clone())
            .collect::<HashSet<_>>();
        self.rewrite_store(store, before, &restored)?;
        self.restore_script_sources(store, &restored_ids, preferred)?;
        Ok(restored_ids)
    }
}

/// Where the `merged` stores have what one of the `versions` has elsewhere, by
/// its id.
fn moved_since(
    versions: [&ProjectSnapshot; 3],
    merged: &PathMap<SnapshotEntry>,
) -> Result<HashMap<String, MovedReference>> {
    let read = |entries: &PathMap<SnapshotEntry>| {
        let stores = (entries.par_iter()).filter(|(path, _)| is_store_path(path));
        let stores = stores.filter_map(|(path, entry)| match entry {
            SnapshotEntry::File(store) => {
                let service = crate::project::storage::store_service_name(path)?;
                Some(SettingsBytecode::decode_structure(store).map(|store| (service, store)))
            }
            _ => None,
        });
        stores.collect::<Result<BTreeMap<_, _>>>()
    };
    let (is, placed) = (read(merged)?, PlacedStores::default());
    let mut moved = HashMap::new();
    for version in versions {
        let since = moved_references_between_documents(&read(&version.entries)?, &is, &placed);
        moved.extend((since.into_values()).map(|there| (there.settings_id.clone(), there)));
    }
    Ok(moved)
}

/// The baseline instances each store lost in the merge, by service. Only a
/// store that the merge changed for a side can have lost one.
fn lost_targets(
    baseline: &ProjectSnapshot,
    merged: &PathMap<SnapshotEntry>,
    changes: &MergeChanges,
) -> Result<BTreeMap<String, LostTargets>> {
    let changed_stores = changes
        .editor
        .iter()
        .chain(&changes.studio)
        .filter(|path| is_store_path(path))
        .collect::<BTreeSet<_>>();
    let mut lost = BTreeMap::new();
    for path in changed_stores {
        let (Some(base), Some(now)) = (baseline.entries.get(path), merged.get(path)) else {
            continue;
        };
        if let Some((service, targets)) = LostTargets::find(path, base, now)? {
            lost.insert(service, targets);
        }
    }
    Ok(lost)
}

/// A side that removed an instance refers to it in no other store either,
/// which is no change of its own. Where the merge keeps the instance, those
/// references come back as the other side has them. A store's own merge has
/// done so for its own references, except to what is `restored` since.
fn refer_to_what_stayed(
    outcome: &mut MergeOutcome<'_>,
    baseline: &ProjectSnapshot,
    restored: &BTreeMap<PathBuf, HashMap<String, ConflictSide>>,
) -> Result<()> {
    let sides = outcome.sides;
    // An instance under another id in Studio's store is none it removed.
    let studio = sides.aligned.unwrap_or(sides.studio);
    let changed = outcome.changes.editor.union(&outcome.changes.studio);
    let changed = changed.filter(|path| is_store_path(path)).cloned();
    let changed = changed.collect::<Vec<_>>();
    for (side, other) in [(sides.editor, studio), (studio, sides.editor)] {
        let (mut stayed, mut held) = (BTreeMap::new(), HashMap::new());
        for path in &changed {
            let entries = (
                baseline.entries.get(path),
                side.entries.get(path),
                outcome.merged.get(path),
            );
            let (Some(base), Some(there), Some(now)) = entries else {
                continue;
            };
            let (SnapshotEntry::File(on_side), SnapshotEntry::File(now)) = (there, now) else {
                continue;
            };
            if same_structure_frame(on_side, now) {
                continue;
            }
            if let Some((service, mut removed)) = LostTargets::find(path, base, there)? {
                if let Some(kept) = other.entries.get(path) {
                    removed.note_paths_of(kept)?;
                }
                let now = SettingsBytecode::held_structure(now)?;
                held.insert(
                    service.clone(),
                    rows_by_id(&removed.base.instances, &now.instances),
                );
                stayed.insert(service, removed);
            }
        }
        stayed.retain(|service, removed: &mut LostTargets| {
            (removed.paths.keys()).any(|target| held[service][*target].is_some())
        });
        if stayed.is_empty() {
            continue;
        }
        let mut holders = BTreeMap::new();
        let own = (stayed.values())
            .filter(|removed| restored.contains_key(&removed.store))
            .map(|removed| {
                let ids = (removed.base.instances.iter())
                    .map(|instance| (instance.settings_id.clone(), ConflictSide::Editor));
                (removed.store.clone(), ids.collect())
            })
            .collect();
        let references = broken_references(&baseline.entries, &stayed, &own, &mut holders)?;
        let mut removed_there = Side::new(side);
        let mut cleared = BTreeMap::<PathBuf, Vec<BrokenReference>>::new();
        for reference in references {
            let (service, target) = (&reference.service, reference.target);
            if held[service][target].is_some()
                && !removed_there.has_target(&stayed[service], service, target)?
            {
                let of_store = cleared.entry(reference.store.clone()).or_default();
                of_store.push(reference);
            }
        }
        let moved = match cleared.is_empty() {
            true => HashMap::new(),
            false => moved_since([baseline, sides.editor, studio], outcome.merged)?,
        };
        for (store, references) in cleared {
            let holders = &holders[&store].instances;
            let read = |side: &PathMap<_>| settings_document(side.get(&store));
            let before = read(outcome.merged)?;
            let (on_side, on_other) = (read(&side.entries)?, read(&other.entries)?);
            let rows = [&on_side, &on_other, &before]
                .map(|document| rows_by_id(holders, &document.instances));
            let mut document = before.clone();
            let mut came_back = false;
            for reference in references {
                let rows = rows.each_ref().map(|rows| rows[reference.instance]);
                let [Some(here), Some(there), Some(row)] = rows else {
                    continue;
                };
                let value = |document: &SettingsBytecode, row: usize| {
                    let record = reference.record(&document.instances[row]);
                    let value = record.get(&reference.field);
                    value.filter(|value| !names_nothing(Some(value))).cloned()
                };
                if value(&on_side, here).is_some() || value(&before, row).is_some() {
                    continue;
                }
                let Some(mut kept) = value(&on_other, there) else {
                    continue;
                };
                for_each_reference_mut(&mut kept, &mut |held| {
                    let removed = reference_service(held).and_then(|to| stayed.get(to));
                    let target = removed.and_then(|removed| {
                        let target = &removed.base.instances[removed.named(held)?];
                        moved.get(&target.settings_id)
                    });
                    if let Some(target) = target {
                        target.name_in(held);
                    }
                });
                let holder = &mut document.instances[row];
                let record = if reference.attribute {
                    &mut holder.attributes
                } else {
                    &mut holder.properties
                };
                record.insert(reference.field, kept);
                came_back = true;
            }
            if came_back {
                outcome.rewrite_store(&store, before, &document)?;
            }
        }
    }
    Ok(())
}

/// What the decisions settle for the references the merge broke.
#[derive(Default)]
struct Settlement {
    /// The lost instances to put back, by service and the side that brings
    /// them back.
    restores: BTreeMap<(String, ConflictSide), HashSet<String>>,
    /// The references to clear, by store.
    clears: BTreeMap<PathBuf, Vec<BrokenReference>>,
}

/// The conflict of a reference whose target the other side removed;
/// `held` says whether the files and Studio still hold the target.
fn reference_conflict(
    reference: &BrokenReference,
    targets: &LostTargets,
    (holders, names): (&SettingsBytecode, &InstanceNames),
    held: [bool; 2],
) -> Conflict {
    let at = names.path(holders, reference.instance);
    let target_id = &targets.base.instances[reference.target].settings_id;
    let label = targets.label(reference.target);
    let [on_editor, on_studio] = held;
    let place = |held: bool| held.then(|| json!(label));
    let effect = |held: bool| {
        if held {
            format!(
                "keeps {}, bringing {label} back if removed",
                reference.field
            )
        } else {
            format!("clears {} if {label} stays removed", reference.field)
        }
    };
    Conflict::new(
        ConflictKind::Reference,
        &reference.store,
        format!(
            "{}: {}: {} refers to {label} (id={target_id}), which {} removed; deciding studio {}; deciding editor {}",
            conflict_path(&reference.store),
            at,
            reference.field,
            if on_studio { "the files" } else { "Studio" },
            effect(on_studio),
            effect(on_editor)
        ),
    )
    .instance(&holders.instances[reference.instance].settings_id, at)
    .field(&reference.field)
    .values(
        Some(&json!(label)),
        place(on_editor).as_ref(),
        place(on_studio).as_ref(),
    )
}

/// Decides each broken reference. One that was already broken on the side
/// it came from is not the merge's doing and stays as it is. The others
/// take the side their conflict takes: the target comes back when that side
/// still has it and the reference is cleared when that side removed it, unless
/// another decision brings the target back; an open conflict changes neither.
fn decide(
    broken: Vec<BrokenReference>,
    lost: &BTreeMap<String, LostTargets>,
    holders: &BTreeMap<PathBuf, SettingsBytecode>,
    sides: &SnapshotSides<'_>,
    conflicts: &mut ConflictLog,
) -> Result<Settlement> {
    let mut editor = Side::new(sides.editor);
    let mut studio = Side::new(sides.studio);
    let mut settlement = Settlement::default();
    let mut names = HashMap::<PathBuf, InstanceNames>::new();
    for reference in broken {
        let targets = &lost[&reference.service];
        let valid_on = |side: &mut Side<'_>| -> Result<bool> {
            Ok(
                side.has_target(targets, &reference.service, reference.target)?
                    && side.has_reference(&reference.store, &reference.reference)?,
            )
        };
        if !valid_on(&mut editor)? && !valid_on(&mut studio)? {
            continue;
        }
        let held = [
            editor.has_target(targets, &reference.service, reference.target)?,
            studio.has_target(targets, &reference.service, reference.target)?,
        ];
        let names = names.entry(reference.store.clone()).or_default();
        let holders = (&holders[&reference.store], &*names);
        let mut conflict = reference_conflict(&reference, targets, holders, held);
        let Some(side) = conflicts.consult(&mut conflict, reference.follows) else {
            conflicts.record(conflict);
            continue;
        };
        let target_id = &targets.base.instances[reference.target].settings_id;
        let kept = match side {
            ConflictSide::Editor => held[0],
            ConflictSide::Studio => held[1],
        };
        if kept {
            settlement
                .restores
                .entry((reference.service.clone(), side))
                .or_default()
                .insert(target_id.clone());
            conflicts.restored(&conflict_path(&targets.store), target_id, &mut conflict);
        } else {
            settlement
                .clears
                .entry(reference.store.clone())
                .or_default()
                .push(reference);
        }
    }
    let mut back = HashSet::new();
    for ((service, _), ids) in &settlement.restores {
        let targets = &lost[service];
        for id in ids {
            let above = |row: &usize| targets.base.instances[*row].parent_index;
            let rows = std::iter::successors(targets.by_id.get(id).copied(), above);
            back.extend(rows.map(|row| (service, row)));
        }
    }
    for references in settlement.clears.values_mut() {
        references.retain(|reference| !back.contains(&(&reference.service, reference.target)));
    }
    Ok(settlement)
}

/// Settles the references the per-store merges left without a target. An
/// instance that comes back brings its own references along, into its store
/// and into others, and their targets can be lost as well, so the settlement
/// runs again until a round restores nothing.
pub(super) fn settle_references_between_stores(
    sides: &SnapshotSides<'_>,
    merged: &mut PathMap<SnapshotEntry>,
    conflicts: &mut ConflictLog,
    changes: &mut MergeChanges,
) -> Result<()> {
    let Some(baseline) = sides.baseline else {
        return Ok(());
    };
    let mut outcome = MergeOutcome {
        sides,
        merged,
        changes,
    };
    let mut restored = BTreeMap::<PathBuf, HashMap<String, ConflictSide>>::new();
    loop {
        let lost = lost_targets(baseline, outcome.merged, outcome.changes)?;
        if lost.is_empty() {
            break;
        }
        let mut holders = BTreeMap::new();
        let broken = broken_references(outcome.merged, &lost, &restored, &mut holders)?;
        if broken.is_empty() {
            break;
        }
        let studio = sides.aligned.unwrap_or(sides.studio);
        let moved = moved_since([baseline, sides.editor, studio], outcome.merged)?;
        let leads_to = |reference: &BrokenReference| {
            let targets = &lost[&reference.service].base.instances;
            moved.get(&targets[reference.target].settings_id)
        };
        let (follow, broken) =
            (broken.into_iter()).partition::<Vec<_>, _>(|broken| leads_to(broken).is_some());
        let mut follows = BTreeMap::<PathBuf, Vec<BrokenReference>>::new();
        for reference in follow {
            let of_store = follows.entry(reference.store.clone()).or_default();
            of_store.push(reference);
        }
        let settlement = decide(broken, &lost, &holders, sides, conflicts)?;
        for (store, references) in follows.into_iter().chain(settlement.clears) {
            if let Some(document) = holders.get_mut(&store) {
                outcome.refer_anew(&store, document, references, leads_to)?;
            }
        }
        let mut gained = false;
        for ((service, side), settings_ids) in settlement.restores {
            let store = &lost[&service].store;
            let preferred = match side {
                ConflictSide::Editor => sides.editor,
                ConflictSide::Studio => sides.studio,
            };
            let added = outcome.restore_targets(store, &settings_ids, baseline, preferred)?;
            gained |= !added.is_empty();
            restored
                .entry(store.clone())
                .or_default()
                .extend(added.into_iter().map(|id| (id, side)));
        }
        if !gained {
            break;
        }
    }
    refer_to_what_stayed(&mut outcome, baseline, &restored)
}

/// A store of the files can be from another time, as one that Git brought back,
/// or have been away while a target moved, and then names it where nothing
/// stands any more. It takes the path of what it led to in the `files`, or else
/// that of the last sync or of Studio, where one of these leads to something,
/// and to the target where the files know its id. Where none does, the target
/// moved in the files too and is found by the id it has on that side. A target
/// in a store that is no part of the merge stands where that is `beside` it,
/// and one that came into the store of the reference has no path. What the
/// merge took from Studio leads to what stands there in Studio, as does what
/// names the same instance where another stands by now.
pub(super) fn refer_to_where_it_stands(
    sides: &SnapshotSides<'_>,
    merged: &mut PathMap<SnapshotEntry>,
    otherwise: Vec<(PathBuf, Vec<NamedOtherwise>)>,
    changes: &mut MergeChanges,
) -> Result<()> {
    const PATH: [&str; 2] = ["pathSegments", "pathOrdinals"];
    let files = &sides.editor.entries;
    let (mut trees, mut files_trees) = (HashMap::new(), HashMap::new());
    let mut others = [Some(sides.studio), sides.baseline].map(|side| (side, HashMap::new()));
    let (studio, mut studio_trees) = (sides.aligned.unwrap_or(sides.studio), HashMap::new());
    let by_path = |place: EditorInstancePath| {
        let [segments, ordinals] = PATH;
        [
            (segments, Some(json!(place.path_segments))),
            (ordinals, Some(json!(place.path_ordinals))),
        ]
    };
    for (path, names) in otherwise {
        let mut leading = Vec::new();
        for named in names {
            let id = named.held.as_object().and_then(reference_id);
            for reference in [&named.held]
                .into_iter()
                .chain(named.others.iter().flatten())
            {
                let service = reference.as_object().and_then(reference_service);
                let Some((service, beside)) = service.zip(sides.beside) else {
                    continue;
                };
                if !trees.contains_key(service) && store_of(service, merged).is_none() {
                    let stores = beside(service)?;
                    for (trees, store) in [&mut files_trees, &mut trees].into_iter().zip(stores) {
                        let tree = store.map(|store| store_tree(&store)).transpose()?;
                        trees.insert(service.to_owned(), tree);
                    }
                }
            }
            if let Some(Some(taken)) = named.others.last()
                && let Some(target) = standing_at(taken, &studio.entries, &mut studio_trees)?
                && standing_at(taken, merged, &mut trees)? != Some(target)
                && let Some(place) = place_of(target, taken, &trees)
            {
                leading.push((by_path(place), taken.clone(), named.at()));
            }
            // Another one took the place its target had when Studio's session
            // named that, and Studio still leads to the target.
            let named_there = |other: &Value| {
                let session = other.get("debugId").filter(|session| session.is_string());
                session.is_some() && named.held.get("debugId") == session
            };
            if let Some(Some(other)) = named.others.last()
                && id.is_none()
                && named_there(other)
                && let Some(target) = standing_at(other, &studio.entries, &mut studio_trees)?
                && standing_at(&named.held, merged, &mut trees)?.is_some_and(|now| now != target)
                && standing_at(other, merged, &mut trees)?.is_some()
                && let Some(place) = place_of(target, other, &trees)
            {
                let at = named.at();
                leading.push((by_path(place), named.held, at));
                continue;
            }
            let mut leads = |reference: &Value| {
                let there = standing_at(reference, merged, &mut trees)?;
                Ok::<_, anyhow::Error>(there.is_some_and(|there| id.is_none_or(|id| id == there)))
            };
            if leads(&named.held)? {
                continue;
            }
            if let (Some(id), Some(SnapshotEntry::File(store))) = (id, merged.get(&path))
                && SettingsBytecode::held_rows(store)?.1.contains_key(id)
            {
                let at = named.at();
                leading.push((PATH.map(|key| (key, None)), named.held, at));
                continue;
            }
            let mut place = None;
            for other in named.others.iter().flatten() {
                if leads(other)? {
                    place = Some(PATH.map(|key| (key, other.get(key).cloned())));
                    break;
                }
            }
            let target = standing_at(&named.held, files, &mut files_trees)?;
            let target = target.filter(|target| id.is_none_or(|id| id == *target));
            let there = target.and_then(|target| place_of(target, &named.held, &trees));
            place = there.map(by_path).or(place);
            let found = named.others.iter().rev().zip(&mut others).rev();
            for (other, (side, side_trees)) in found {
                let Some(other) = other.as_ref().filter(|_| place.is_none()) else {
                    continue;
                };
                let mut target = other.as_object().and_then(reference_id);
                if let Some(side) = side.filter(|_| target.is_none()) {
                    target = standing_at(other, &side.entries, side_trees)?;
                }
                let target = target.filter(|target| id.is_none_or(|id| id == *target));
                let there = target.and_then(|target| place_of(target, other, &trees));
                place = there.map(by_path);
            }
            let at = named.at();
            leading.extend(place.map(|place| (place, named.held, at)));
        }
        if leading.is_empty() {
            continue;
        }
        let mut document = settings_document(merged.get(&path))?;
        let rows = document.rows_of_ids();
        let stands_here = |held: &Map<String, Value>| {
            !held.contains_key("pathSegments")
                && reference_id(held).is_some_and(|id| rows.contains_key(id))
        };
        let mut renamed = false;
        for (place, was, (id, property)) in leading {
            let held = (rows.get(&id))
                .and_then(|row| document.instances[*row].properties.get_mut(&property))
                .filter(|held| PATH.iter().all(|key| held.get(key) == was.get(key)))
                .filter(|held| !held.as_object().is_some_and(&stands_here))
                .and_then(Value::as_object_mut);
            let Some(held) = held else {
                continue;
            };
            for (key, value) in place {
                match value {
                    Some(value) => held.insert(key.to_string(), value),
                    None => held.remove(key),
                };
            }
            renamed = true;
        }
        if renamed {
            let store = SnapshotEntry::file(encode_settings_bytecode(&document)?);
            merged.insert(path.clone(), store);
            changes.named.insert(path.clone());
            changes.editor.insert(path);
        }
    }
    Ok(())
}

/// Where the service that `reference` leads into has the instance `id`, of
/// those in `trees`.
fn place_of(
    id: &str,
    reference: &Value,
    trees: &HashMap<String, Option<StoreTree>>,
) -> Option<EditorInstancePath> {
    let service = reference_service(reference.as_object()?)?;
    let (store, _) = trees.get(service)?.as_ref()?;
    let row = (store.instances.iter()).position(|row| row.settings_id == id)?;
    build_editor_instance_paths_for_indices(store, service, &[row]).remove(&row)
}

/// A store with the children of each of its instances.
type StoreTree = (Arc<SettingsBytecode>, Vec<Vec<usize>>);

fn store_tree(store: &FileBytes) -> Result<StoreTree> {
    let store = SettingsBytecode::held_structure(store)?;
    let children = settings_children_by_parent(&store);
    Ok((store, children))
}

fn store_of<'a>(service: &str, merged: &'a PathMap<SnapshotEntry>) -> Option<&'a FileBytes> {
    merged.iter().find_map(|(path, entry)| match entry {
        SnapshotEntry::File(store) if is_store_of(path, service) => Some(store),
        _ => None,
    })
}

/// Says of each reference in `changes` whose target neither the `sent` project
/// nor the files at `root` have that it is lost: Studio, which keeps a
/// reference while a target is still to come, empties it.
pub(super) fn mark_lost_references(
    changes: &mut EditorChangeSet,
    (root, sent): (&Path, &ProjectSnapshot),
) -> Result<()> {
    let mut trees = HashMap::new();
    let mut unsent = HashMap::new();
    let properties = (changes.property_changes.iter_mut()).map(|change| &mut change.properties);
    for value in properties.flat_map(|properties| properties.values_mut()) {
        let Some(path) = value["pathSegments"].as_array() else {
            continue;
        };
        let names = [path.first(), path.last()].map(|name| name.and_then(Value::as_str));
        let [Some(service), Some(name)] = names else {
            continue;
        };
        if standing_at(value, &sent.entries, &mut trees)?.is_some() {
            continue;
        }
        // A push of some files leaves out what the others have.
        let mut stores = sent.entries.keys();
        let Some(store) = stores.find(|path| is_store_of(path, service)) else {
            continue;
        };
        if !unsent.contains_key(service) {
            let Ok(bytes) = fs::read(root.join(store)) else {
                continue;
            };
            unsent.insert(service.to_string(), Some(store_tree(&bytes.into())?));
        }
        if standing_at(value, &PathMap::new(), &mut unsent)?.is_some() {
            continue;
        }
        let Some(Some((store, _))) = unsent.get(service) else {
            continue;
        };
        let id = value.as_object().and_then(reference_id);
        // A script that is new in the files has no row yet.
        let is_file_of_it = |path: &PathBuf| {
            let above = path.parent().and_then(Path::file_name);
            let file = path.file_name().and_then(|file| file.to_str());
            let rest = file.and_then(|file| file.strip_prefix(name));
            !is_store_path(path)
                && (above == Some(name.as_ref())
                    || rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('.')))
        };
        if !(store.instances.iter()).any(|row| Some(row.settings_id.as_str()) == id)
            && !sent.entries.keys().any(is_file_of_it)
        {
            if push_flow::requires_temporary_stage(root)? {
                return Ok(());
            }
            value["lost"] = true.into();
        }
    }
    Ok(())
}

/// The id of the instance that `merged` has at the path of `reference`, with
/// the `trees` of the services read so far.
pub(super) fn standing_at<'a>(
    reference: &Value,
    merged: &PathMap<SnapshotEntry>,
    trees: &'a mut HashMap<String, Option<StoreTree>>,
) -> Result<Option<&'a str>> {
    let reference = reference.as_object().context("A reference is an object")?;
    let Some((segments, ordinals)) = strict_reference_path(reference)? else {
        return Ok(None);
    };
    let Some((service, below)) = segments.split_first() else {
        return Ok(None);
    };
    if !trees.contains_key(service) {
        let tree = store_of(service, merged).map(store_tree).transpose()?;
        trees.insert(service.clone(), tree);
    }
    let Some((store, children)) = &trees[service] else {
        return Ok(None);
    };
    let mut row = editor_service_root_index(store, service);
    for (index, name) in below.iter().enumerate() {
        let nth = ordinals.as_ref().map_or(1, |ordinals| ordinals[index + 1]);
        row = row.and_then(|row| {
            let mut named =
                (children[row].iter()).filter(|row| store.instances[**row].name == *name);
            named.nth(nth - 1).copied()
        });
    }
    Ok(row.map(|row| store.instances[row].settings_id.as_str()))
}
