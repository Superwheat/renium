//! The three copies of a store a merge takes, the last sync's, the files'
//! and Studio's, read by the instances one of them holds another way.

use super::replacement::{instances_read, rows_read, sparse_document};
use super::*;
use crate::project::version_control::{RowsBeside, rows_beside};
use crate::settings::bytecode::blocks::{
    BlockStore, EditedStore, decode_rows_with_structure, instance_count, is_block_store,
    same_structure_frame,
};
use crate::settings::bytecode::property_edit::StoreRows;
use crate::settings::bytecode::{for_each_reference, reindex_store_reference_indices};
use crate::settings::equivalence::{
    align_instance_values, canonicalize_instances, match_block_stores_compact,
    settings_ids_told_alone_with_unique_ids,
};
use crate::snapshot::refs::store_service;

const COMPARED_AT_ONCE: usize = 4_096;

/// One of those copies, each instance under the id it has in the merge, with
/// the rows of it that stand in the merge and those of them that were read.
/// One that was not read stands without its values: all three hold the same
/// in it. The rest, which all three hold the same with nothing the merge
/// takes under it, stand in neither the three documents nor what they merge
/// to.
pub(super) struct CopyRead {
    store: Vec<u8>,
    records: Vec<SettingsBytecodeInstance>,
    stands: Vec<usize>,
    read: Vec<usize>,
}

pub(super) struct UnlikeRows {
    pub(super) files: CopyRead,
    pub(super) studio: CopyRead,
}

/// The documents a merge of these copies takes, the files' and Studio's
/// instances under the ids of the last sync's they are. `None` where the
/// whole documents have to be merged: a copy is no store in blocks, the files
/// hold an id of the last sync for an instance of another class, or nothing
/// pairs the instances of two copies. `paired` is the change a push found
/// between the files and Studio, of all Studio holds or of what an import
/// keeps of it.
pub(super) fn unlike_rows(
    [base, files, studio]: [Option<&SnapshotEntry>; 3],
    paired: Option<&PreparedEditorSettingsChange>,
) -> Result<Option<([SettingsBytecode; 3], UnlikeRows)>> {
    let (
        Some(SnapshotEntry::File(base)),
        Some(SnapshotEntry::File(files)),
        Some(SnapshotEntry::File(studio)),
    ) = (base, files, studio)
    else {
        return Ok(None);
    };
    let in_place = |copy: &[u8]| same_structure_frame(base, copy);
    let (files_in_place, mut studio_in_place) = (in_place(files), in_place(studio));
    if ![base, files, studio]
        .iter()
        .all(|bytes| is_block_store(bytes))
        || !files_in_place && reuses_an_id(base, files)?
    {
        return Ok(None);
    }
    let paired = paired.filter(|change| {
        files == base && instance_count(studio) == Some(change.previous.instances.len())
    });
    let (studio, files, mut rows) = loop {
        let (studio, files) = rayon::join(
            || match paired {
                _ if studio_in_place => Ok(Some(studio.to_vec())),
                Some(change) => with_ids(studio, &ids_of(&change.previous)).map(Some),
                None => under_ids_of(base, studio),
            },
            || match files_in_place {
                true => Ok(Some(files.to_vec())),
                false => under_ids_of(base, files),
            },
        );
        let (Some(studio), Some(files)) = (studio?, files?) else {
            return Ok(None);
        };
        let Some(rows) = rows_beside(base, &studio, &files)? else {
            return Ok(None);
        };
        // With the UniqueIds at their places as well, the ids stand.
        let [base_ids, studio_ids, files_ids] = rows.sides.each_ref().map(|side| &side.unique_ids);
        if files_in_place && files_ids != base_ids {
            return Ok(None);
        }
        if !studio_in_place || studio_ids == base_ids {
            break (studio, files, rows);
        }
        studio_in_place = false;
    };
    leave_other_spellings(&mut rows, base, &studio)?;
    read_what_places_them(&mut rows);
    let (stands, read) = (rows_that_stand(&rows), rows.read());
    let copies = (rows.sides.into_par_iter())
        .zip([base.clone(), studio, files])
        .zip(stands.into_par_iter().zip(read))
        .map(|((side, store), (stands, read))| {
            let instances = decode_rows_with_structure(&store, &side.instances, &read)?;
            let mut document = SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances: side.instances,
            };
            document = rows_read(document, &read, instances, false)?;
            let mut place = vec![None; document.instances.len()];
            for (now, row) in stands.iter().enumerate() {
                place[*row] = Some(now);
            }
            let mut records = std::mem::take(&mut document.instances);
            for row in &stands {
                let bare = records[*row].bare();
                let mut instance = std::mem::replace(&mut records[*row], bare);
                instance.parent_index = instance.parent_index.and_then(|parent| place[parent]);
                document.instances.push(instance);
            }
            let copy = CopyRead {
                store,
                records,
                stands,
                read,
            };
            Ok((document, copy))
        })
        .collect::<Result<Vec<_>>>()?;
    let [
        (base, _),
        (studio_document, studio),
        (files_document, files),
    ] = <[_; 3]>::try_from(copies)
        .ok()
        .context("Three copies make three documents")?;
    Ok(Some((
        [base, files_document, studio_document],
        UnlikeRows { files, studio },
    )))
}

/// The rows of each copy that stand in the documents a merge takes: the ones
/// it reads, what stands above them, and what stands under or beside a script
/// or what holds one, which names a script's file.
fn rows_that_stand(rows: &RowsBeside) -> [Vec<usize>; 3] {
    let mut stands = rows.same.iter().map(|same| !same).collect::<Vec<_>>();
    let above =
        |side: &StoreRows, row: usize, seen: &mut Vec<bool>, stands: &mut dyn FnMut(usize)| {
            let mut at = Some(row);
            while let Some(row) = at.filter(|row| !std::mem::replace(&mut seen[*row], true)) {
                stands(row);
                at = side.instances[row].parent_index;
            }
        };
    for (side, in_base) in rows.sides.iter().zip(&rows.in_base) {
        let count = side.instances.len();
        let mut holds_script = vec![false; count];
        for (row, instance) in side.instances.iter().enumerate() {
            if is_lua_source_class(&instance.class_name) {
                above(side, row, &mut holds_script, &mut |_| {});
            }
        }
        let mut seen = vec![false; count];
        for (row, instance) in side.instances.iter().enumerate() {
            if instance
                .parent_index
                .is_some_and(|parent| holds_script[parent])
                || in_base[row].is_none_or(|row| stands[row])
            {
                above(side, row, &mut seen, &mut |row| {
                    if let Some(row) = in_base[row] {
                        stands[row] = true;
                    }
                });
            }
        }
    }
    rows.in_base.each_ref().map(|in_base| {
        (in_base.iter().enumerate())
            .filter(|(_, row)| row.is_none_or(|row| stands[row]))
            .map(|(row, _)| row)
            .collect()
    })
}

fn reuses_an_id(base: &[u8], files: &[u8]) -> Result<bool> {
    let base = SettingsBytecode::decode_structure(base)?;
    let files = SettingsBytecode::decode_structure(files)?;
    let classes = (base.instances.iter())
        .map(|instance| (instance.settings_id.as_str(), instance.class_name.as_str()))
        .collect::<AHashMap<_, _>>();
    Ok(files.instances.iter().any(|instance| {
        (classes.get(instance.settings_id.as_str()))
            .is_some_and(|class| *class != instance.class_name)
    }))
}

/// `copy` with the ids `align_observation_ids_to_baseline` gives its
/// instances.
fn under_ids_of(base: &[u8], copy: &[u8]) -> Result<Option<Vec<u8>>> {
    if copy == base {
        return Ok(Some(copy.to_vec()));
    }
    let ids = match ids_told_alone(base, copy)? {
        Some(ids) => ids,
        None => match match_block_stores_compact(base, copy)? {
            Some((ids, _)) => ids,
            None => return Ok(None),
        },
    };
    with_ids(copy, &ids).map(Some)
}

/// Those ids, where an id, a UniqueId or its place under its parent tells
/// every instance of `copy` by itself.
fn ids_told_alone(base: &[u8], copy: &[u8]) -> Result<Option<Vec<String>>> {
    let read = |bytes| {
        let store = BlockStore::open(bytes)?;
        let mut document = store.structure()?;
        let unique_ids = store.extract_unique_ids_and_root_camera(&mut document.instances)?;
        anyhow::Ok((document, unique_ids))
    };
    let (base, copy) = rayon::join(|| read(base), || read(copy));
    let ((base, base_ids), (copy, copy_ids)) = (base?, copy?);
    let told = settings_ids_told_alone_with_unique_ids(&base, &copy, &base_ids, &copy_ids);
    Ok(told.map(|(ids, _)| ids))
}

fn ids_of(document: &SettingsBytecode) -> Vec<String> {
    let ids = document.instances.iter();
    ids.map(|instance| instance.settings_id.clone()).collect()
}

fn with_ids(copy: &[u8], ids: &[String]) -> Result<Vec<u8>> {
    let store = BlockStore::open(copy.to_vec())?;
    let records = store.structure()?.instances;
    if records.iter().map(|record| &record.settings_id).eq(ids) {
        return Ok(copy.to_vec());
    }
    store.settle_ids_and_rows(records, ids, &BTreeMap::new())
}

/// Leaves unread the instances the files hold as the last sync does and
/// Studio only writes another way: the merge takes them as Studio has them.
fn leave_other_spellings(rows: &mut RowsBeside, base: &[u8], studio: &[u8]) -> Result<()> {
    let [base_rows, studio_rows, files_rows] = &rows.sides;
    let [in_studio, in_files] = &rows.of_base;
    let mut named = vec![false; base_rows.instances.len()];
    for (side, in_base) in rows.sides.iter().zip(&rows.in_base) {
        for row in side.named.iter().filter_map(|row| in_base[*row]) {
            named[row] = true;
        }
    }
    let pairs = (base_rows.instances.iter().enumerate())
        .filter(|(row, instance)| {
            !rows.same[*row]
                && !named[*row]
                && instance.parent_index.is_some()
                && !is_lua_source_class(&instance.class_name)
        })
        .filter_map(|(row, _)| {
            let (studio, files) = (in_studio[row]?, in_files[row]?);
            (files_rows.digests[files] == base_rows.digests[row]
                && files_rows.unique_ids[files] == base_rows.unique_ids[row]
                && studio_rows.unique_ids[studio] == base_rows.unique_ids[row])
                .then_some((row, studio))
        })
        .collect::<Vec<_>>();
    let service = (base_rows.instances.iter())
        .find(|instance| instance.parent_index.is_none())
        .map(|instance| instance.name.as_str());
    let read = |bytes: &[u8], side: &[SettingsBytecodeInstance], rows: &[usize]| {
        let mut read = decode_rows_with_structure(bytes, side, rows)?;
        canonicalize_instances(&mut read)?;
        anyhow::Ok(read)
    };
    for pairs in pairs.chunks(COMPARED_AT_ONCE) {
        let (in_base, in_studio) = pairs.iter().copied().unzip::<_, _, Vec<_>, Vec<_>>();
        let (of_base, of_studio) = rayon::join(
            || read(base, &base_rows.instances, &in_base),
            || read(studio, &studio_rows.instances, &in_studio),
        );
        let same = (of_base?.into_par_iter().zip(of_studio?))
            .map(|(base, mut studio)| {
                if let Some(moved) = &studio_rows.moved {
                    moved.in_state_whole(&mut studio);
                }
                let mut aligned = studio.clone();
                align_instance_values(service, &base, &mut aligned);
                aligned == studio
                    && (&base.name, base.parent_index) == (&studio.name, studio.parent_index)
                    && instance_values_equal(service, &base, &studio)
            })
            .collect::<Vec<_>>();
        for (row, same) in in_base.into_iter().zip(same) {
            rows.same[row] = same;
        }
    }
    Ok(())
}

/// Has the instances read that place the ones that differ: what a push names
/// them by in each copy, and the ones that hold a UniqueId of theirs.
fn read_what_places_them(rows: &mut RowsBeside) {
    let mut placing = Vec::new();
    for ((side, in_base), unlike) in rows.sides.iter().zip(&rows.in_base).zip(rows.read()) {
        let none = vec![false; side.instances.len()];
        let mut differs = none.clone();
        for row in unlike {
            differs[row] = true;
        }
        let read = instances_read(&side.instances, (&differs, &none), (true, true));
        placing.extend(read.into_iter().filter_map(|row| in_base[row]));
    }
    for row in placing {
        rows.same[row] = false;
    }
    let unique_ids = (rows.sides.iter().zip(rows.read()))
        .flat_map(|(side, read)| read.into_iter().map(|row| side.unique_ids[row]))
        .filter(|unique_id| *unique_id != [0; 16])
        .collect::<HashSet<_>>();
    for (side, in_base) in rows.sides.iter().zip(&rows.in_base) {
        for (unique_id, row) in side.unique_ids.iter().zip(in_base) {
            if unique_ids.contains(unique_id)
                && let Some(row) = row
            {
                rows.same[*row] = false;
            }
        }
    }
}

impl CopyRead {
    pub(super) fn store(&self) -> &[u8] {
        &self.store
    }

    /// The store of what the merge made of `own`, this copy's document in it,
    /// or of that document itself: each instance that was not read with the
    /// values this copy holds, and the rest where they stand.
    pub(super) fn encoded(
        &self,
        merged: SettingsBytecode,
        own: Option<&SettingsBytecode>,
    ) -> Result<Vec<u8>> {
        let merged = match own {
            Some(own) => self.merged_with_the_rest(own, merged)?,
            None => self.with_the_rest(merged),
        };
        let structure = SettingsBytecode::decode_structure(&self.store)?;
        EditedStore::with_rows(&self.store, Arc::new(structure), &self.read)?
            .rewriting_moved_blocks()
            .encode_restructured(&merged)
    }

    /// The document of this copy as a push reads it.
    pub(super) fn with_the_rest_unread(&self, document: SettingsBytecode) -> SettingsBytecode {
        let mut document = self.with_the_rest(document);
        let mut read = self.read.iter().copied().peekable();
        for (row, instance) in document.instances.iter_mut().enumerate() {
            if read.next_if_eq(&row).is_none() {
                crate::settings::held::stand_unchanged(&mut instance.properties);
            }
        }
        document
    }

    /// `document`, which holds this copy's instances that stand in the merge
    /// at their places, with the rest of them.
    fn with_the_rest(&self, document: SettingsBytecode) -> SettingsBytecode {
        let mut instances = self.records.clone();
        for (row, mut instance) in self.stands.iter().zip(document.instances) {
            instance.parent_index = instances[*row].parent_index;
            instances[*row] = instance;
        }
        SettingsBytecode {
            version: document.version,
            instances,
        }
    }

    /// What the merge made of this copy's document `own` with the rest of its
    /// instances: each where it stands in this copy, and what the merge took
    /// from the other behind its siblings.
    fn merged_with_the_rest(
        &self,
        own: &SettingsBytecode,
        mut merged: SettingsBytecode,
    ) -> Result<SettingsBytecode> {
        let same_tree = own.instances.len() == merged.instances.len()
            && (own.instances.iter().zip(&merged.instances)).all(|(own, merged)| {
                (&own.settings_id, own.parent_index) == (&merged.settings_id, merged.parent_index)
            });
        let mut whole = if same_tree {
            self.with_the_rest(merged)
        } else {
            let mut merged_at = (merged.instances.iter().enumerate())
                .map(|(at, instance)| (instance.settings_id.as_str(), at))
                .collect::<AHashMap<_, _>>();
            // Each instance of the result, of the rest or of the merge.
            let mut placed = Vec::with_capacity(self.records.len());
            let mut of_row = vec![None; self.records.len()];
            let mut of_merged = vec![None; merged.instances.len()];
            let mut own = self.stands.iter().zip(&own.instances).peekable();
            for (row, of_row) in of_row.iter_mut().enumerate() {
                let taken = match own.next_if(|(stands, _)| **stands == row) {
                    None => Err(row),
                    Some((_, own)) => match merged_at.remove(own.settings_id.as_str()) {
                        Some(at) => Ok(at),
                        None => continue,
                    },
                };
                *of_row = Some(placed.len());
                if let Ok(at) = taken {
                    of_merged[at] = *of_row;
                }
                placed.push(taken);
            }
            for (at, of_merged) in of_merged.iter_mut().enumerate() {
                if of_merged.is_none() {
                    *of_merged = Some(placed.len());
                    placed.push(Ok(at));
                }
            }
            let mut children = vec![Vec::new(); placed.len()];
            let mut order = Vec::new();
            for (at, taken) in placed.iter().enumerate() {
                let parent = match taken {
                    Err(row) => (self.records[*row].parent_index).map(|parent| of_row[parent]),
                    Ok(at) => (merged.instances[*at].parent_index).map(|parent| of_merged[parent]),
                };
                match parent {
                    None => order.push((at, None)),
                    Some(parent) => children[parent
                        .context("A merge left out what an unchanged instance stands in")?]
                    .push(at),
                }
            }
            order.reverse();
            let mut instances = Vec::with_capacity(placed.len());
            while let Some((at, parent_index)) = order.pop() {
                let below = (children[at].iter().rev()).map(|at| (*at, Some(instances.len())));
                order.extend(below);
                let mut instance = match placed[at] {
                    Err(row) => self.records[row].bare(),
                    Ok(at) => {
                        let bare = merged.instances[at].bare();
                        std::mem::replace(&mut merged.instances[at], bare)
                    }
                };
                instance.parent_index = parent_index;
                instances.push(instance);
            }
            SettingsBytecode {
                version: merged.version,
                instances,
            }
        };
        reindex_references(&mut whole);
        Ok(whole)
    }
}

/// Has the references of a merged document say where what they name stands.
fn reindex_references(document: &mut SettingsBytecode) {
    let mut named = HashSet::new();
    for instance in &document.instances {
        for value in (instance.properties.values()).chain(instance.attributes.values()) {
            for_each_reference(value, &mut |reference| {
                let id = reference.get("settingsId").or(reference.get("instanceId"));
                named.extend(id.and_then(Value::as_str).map(str::to_string));
            });
        }
    }
    let indices = (document.instances.iter().enumerate())
        .filter(|(_, instance)| named.contains(&instance.settings_id))
        .map(|(at, instance)| (instance.settings_id.clone(), at))
        .collect::<HashMap<_, _>>();
    let service = store_service(document).unwrap_or_default().to_string();
    if !named.is_empty() {
        for instance in &mut document.instances {
            reindex_store_reference_indices(&mut instance.properties, &indices, &service);
            reindex_store_reference_indices(&mut instance.attributes, &indices, &service);
        }
    }
}

/// The instances of `store`, which holds `instances`, at `rows`.
pub(super) fn instances_at(
    store: &[u8],
    instances: &[SettingsBytecodeInstance],
    rows: &[usize],
) -> Result<Vec<SettingsBytecodeInstance>> {
    if is_block_store(store) {
        return decode_rows_with_structure(store, instances, rows);
    }
    let document = decode_settings_bytecode(store)?;
    let rows = rows.iter().map(|row| document.instances[*row].clone());
    Ok(rows.collect())
}

/// The instances the two hold another way, of the files' copy, which may
/// lack the store, and of the other.
pub(super) fn instances_apart(
    files: Option<&SnapshotEntry>,
    other: &SnapshotEntry,
) -> Result<[Vec<SettingsBytecodeInstance>; 2]> {
    if let (Some(SnapshotEntry::File(files)), SnapshotEntry::File(other)) = (files, other)
        && [files, other].iter().all(|store| is_block_store(store))
        && let Some(rows) = rows_beside(files, other, other)?
    {
        let [files_read, read, _] = rows.read();
        let [files_side, side, _] = &rows.sides;
        return Ok([
            decode_rows_with_structure(files, &files_side.instances, &files_read)?,
            decode_rows_with_structure(other, &side.instances, &read)?,
        ]);
    }
    Ok([
        settings_document(files)?.instances,
        settings_document(Some(other))?.instances,
    ])
}

/// `store` as `change` makes it, which has the values of the instances at
/// `rows` alone.
pub(super) fn rows_changed(
    store: &[u8],
    rows: &[usize],
    change: impl FnOnce(&mut SettingsBytecode) -> Result<()>,
) -> Result<Vec<u8>> {
    let structure = Arc::new(SettingsBytecode::decode_structure(store)?);
    store_changed(store, &structure, rows, change)
}

/// `rows_changed` of a store that holds the instances of `structure`.
pub(super) fn store_changed(
    store: &[u8],
    structure: &Arc<SettingsBytecode>,
    rows: &[usize],
    change: impl FnOnce(&mut SettingsBytecode) -> Result<()>,
) -> Result<Vec<u8>> {
    if !is_block_store(store) {
        let mut document = decode_settings_bytecode(store)?;
        change(&mut document)?;
        return encode_settings_bytecode(&document);
    }
    let held = decode_rows_with_structure(store, &structure.instances, rows)?;
    let mut document = rows_read(SettingsBytecode::clone(structure), rows, held, false)?;
    change(&mut document)?;
    EditedStore::with_rows(store, Arc::clone(structure), rows)?.encode_restructured(&document)
}

/// The store the merge wrote, read where `previous`, Studio's document of
/// that merge, is.
pub(super) fn merged_beside(
    previous: &SettingsBytecode,
    merged: Option<&SnapshotEntry>,
) -> Result<SettingsBytecode> {
    let Some(SnapshotEntry::File(merged)) = merged else {
        return settings_document(merged);
    };
    let unread = (previous.instances.iter())
        .filter(|instance| crate::settings::held::stands_unchanged(&instance.properties))
        .map(|instance| instance.settings_id.as_str())
        .collect::<HashSet<_>>();
    let structure = SettingsBytecode::decode_structure(merged)?;
    let read = (structure.instances.iter().enumerate())
        .filter(|(_, instance)| !unread.contains(instance.settings_id.as_str()))
        .map(|(row, _)| row)
        .collect::<Vec<_>>();
    let rows = decode_rows_with_structure(merged, &structure.instances, &read)?;
    sparse_document(structure.instances, &read, rows, structure.version, false)
}

/// Reads every instance a push's change left in the files' store and in
/// Studio's, each under the counterpart the change gives it.
pub(super) fn read_the_rest(
    change: &mut PreparedEditorSettingsChange,
    (files, studio): (Option<&SnapshotEntry>, Option<&SnapshotEntry>),
) -> Result<()> {
    use crate::settings::equivalence::read_unread_instances;
    let (Some(SnapshotEntry::File(files)), Some(SnapshotEntry::File(studio))) = (files, studio)
    else {
        bail!("A store changed while its push was being prepared; retry the sync");
    };
    let ids = ids_of(&change.previous);
    read_unread_instances(&mut change.current, files)?;
    read_unread_instances(&mut change.previous, &with_ids(studio, &ids)?)?;
    align_equivalent_values(&change.current, &mut change.previous);
    Ok(())
}
