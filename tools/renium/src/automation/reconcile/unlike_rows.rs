//! The three copies of a store a merge takes, the last sync's, the files'
//! and Studio's, read by the instances one of them holds another way.

use super::replacement::{instances_read, rows_read, sparse_document};
use super::*;
use crate::project::version_control::{RowsBeside, rows_beside};
use crate::settings::bytecode::blocks::{
    BlockStore, EditedStore, decode_rows_with_structure, is_block_store, same_structure_frame,
};
use crate::settings::equivalence::{
    align_instance_values, canonicalize_instances, match_block_stores_compact,
};

const COMPARED_AT_ONCE: usize = 4_096;

/// One of those copies, each instance under the id it has in the merge, and
/// the rows of it that were read. Every other instance stands without its
/// values in the documents of all three and in what they merge to: they hold
/// the same in it.
pub(super) struct CopyRead {
    store: Vec<u8>,
    rows: Vec<usize>,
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
/// between the files and Studio.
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
    let in_place = same_structure_frame(base, files);
    if ![base, files, studio]
        .iter()
        .all(|bytes| is_block_store(bytes))
        || !in_place && reuses_an_id(base, files)?
    {
        return Ok(None);
    }
    let studio = match paired.filter(|_| files == base) {
        Some(change) => Some(with_ids(studio, &ids_of(&change.previous))?),
        None => under_ids_of(base, studio)?,
    };
    let files = if in_place {
        Some(files.to_vec())
    } else {
        under_ids_of(base, files)?
    };
    let (Some(studio), Some(files)) = (studio, files) else {
        return Ok(None);
    };
    let Some(mut rows) = rows_beside(base, &studio, &files)? else {
        return Ok(None);
    };
    // With the UniqueIds at their places as well, the files' ids stand.
    if in_place && rows.sides[2].unique_ids != rows.sides[0].unique_ids {
        return Ok(None);
    }
    leave_other_spellings(&mut rows, base, &studio)?;
    read_what_places_them(&mut rows);
    let read = rows.read();
    let documents = (rows.sides.into_par_iter())
        .zip([base, &studio, &files])
        .zip(&read)
        .map(|((side, bytes), read)| {
            let instances = decode_rows_with_structure(bytes, &side.instances, read)?;
            let document = SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances: side.instances,
            };
            rows_read(document, read, instances, false)
        })
        .collect::<Result<Vec<_>>>()?;
    let [base, studio_document, files_document] = <[_; 3]>::try_from(documents)
        .ok()
        .context("Three copies make three documents")?;
    let [_, studio_read, files_read] = read;
    Ok(Some((
        [base, files_document, studio_document],
        UnlikeRows {
            files: CopyRead {
                store: files,
                rows: files_read,
            },
            studio: CopyRead {
                store: studio,
                rows: studio_read,
            },
        },
    )))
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
    let Some((ids, _)) = match_block_stores_compact(base, copy)? else {
        return Ok(None);
    };
    with_ids(copy, &ids).map(Some)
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
    /// The store of `merged`, each instance that was not read with the values
    /// this copy holds.
    pub(super) fn encoded(&self, merged: &SettingsBytecode) -> Result<Vec<u8>> {
        EditedStore::with_rows(&self.store, &self.rows)?
            .rewriting_moved_blocks()
            .encode_restructured(merged)
    }

    /// The document of this copy as a push reads it.
    pub(super) fn with_the_rest_unread(&self, mut document: SettingsBytecode) -> SettingsBytecode {
        let mut read = self.rows.iter().copied().peekable();
        for (row, instance) in document.instances.iter_mut().enumerate() {
            if read.next_if_eq(&row).is_none() {
                crate::settings::held::stand_unchanged(&mut instance.properties);
            }
        }
        document
    }
}

/// The instances of `store` at `rows`, whose structure that is.
pub(super) fn instances_at(
    store: &[u8],
    structure: &SettingsBytecode,
    rows: &[usize],
) -> Result<Vec<SettingsBytecodeInstance>> {
    if is_block_store(store) {
        return decode_rows_with_structure(store, &structure.instances, rows);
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
    if !is_block_store(store) {
        let mut document = decode_settings_bytecode(store)?;
        change(&mut document)?;
        return encode_settings_bytecode(&document);
    }
    let structure = SettingsBytecode::decode_structure(store)?;
    let held = decode_rows_with_structure(store, &structure.instances, rows)?;
    let mut document = rows_read(structure, rows, held, false)?;
    change(&mut document)?;
    let copy = CopyRead {
        store: store.to_vec(),
        rows: rows.to_vec(),
    };
    copy.encoded(&document)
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
