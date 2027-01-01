//! The three copies of a store a merge takes, the last sync's, the files'
//! and Studio's, read by the instances one of them holds another way.

use super::replacement::{instances_read, rows_as_whole, rows_read, sparse_document};
use super::*;
use crate::project::version_control::{
    RowsBeside, StoreSide, rows_apart, rows_beside, rows_placed_apart,
};
use crate::settings::bytecode::blocks::bulk_diff::ids_in_the_same_tree;
use crate::settings::bytecode::blocks::{
    BlockStore, EditedStore, decode_rows_with_structure, instance_count, reads_in_blocks,
    rows_referring, same_structure_frame, values_unlike,
};
use crate::settings::bytecode::{for_each_reference, reindex_store_reference_indices};
use crate::settings::equivalence::{
    align_instance_values, canonicalize_instances, ids_told_in_order, match_block_stores_compact,
};
use crate::settings::tree::settings_children_by_parent;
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
    structure: Arc<SettingsBytecode>,
    stands: Vec<usize>,
    read: Vec<usize>,
    /// Which of those read all three hold the same.
    alike: Vec<bool>,
}

pub(super) struct UnlikeRows {
    pub(super) base: CopyRead,
    pub(super) files: CopyRead,
    pub(super) studio: CopyRead,
}

/// The documents a merge of these copies takes, the files' and Studio's
/// instances under the ids of the last sync's they are. `None` where the
/// whole documents have to be merged: a copy is no store in blocks, the files
/// hold an id of the last sync for an instance of another class, or nothing
/// pairs the instances of two copies. `paired` is the change a push found
/// between the files and Studio, of all Studio holds or of what an import
/// keeps of it, and `aligned` Studio's copy with the ids of the files'. Without
/// a last sync the files' copy stands for its.
pub(super) fn unlike_rows(
    [base, files, studio]: [Option<&SnapshotEntry>; 3],
    paired: Option<&PreparedEditorSettingsChange>,
    aligned: Option<&SnapshotEntry>,
) -> Result<Option<([SettingsBytecode; 3], UnlikeRows)>> {
    let first_pairing = base.is_none();
    let (
        Some(SnapshotEntry::File(base)),
        Some(SnapshotEntry::File(files)),
        Some(SnapshotEntry::File(studio)),
    ) = (base.or(files), files, studio)
    else {
        return Ok(None);
    };
    let in_place = |copy: &[u8]| same_structure_frame(base, copy);
    let files_in_place = in_place(files);
    let studio = match aligned {
        Some(SnapshotEntry::File(aligned)) => aligned,
        _ => studio,
    };
    let mut studio_told = in_place(studio) || pair_off(base, studio);
    if ![base, files, studio]
        .iter()
        .all(|bytes| reads_in_blocks(bytes))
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
                _ if studio_told => Ok(Some(studio.to_vec())),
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
            if std::mem::take(&mut studio_told) {
                continue;
            }
            return Ok(None);
        };
        if files_in_place && rows.sides[2].unique_ids != rows.sides[0].unique_ids {
            return Ok(None);
        }
        if !studio_told || ids_stand(&rows) {
            break (studio, files, rows);
        }
        studio_told = false;
    };
    leave_other_spellings(&mut rows, base, &studio)?;
    read_what_places_them(&mut rows);
    if first_pairing {
        read_what_tells_them(&mut rows, [base, &studio])?;
    }
    let (stands, read) = (rows_that_stand(&rows), rows.read());
    // A row of a block all three hold is read of the first alone.
    let shared = &rows.shared;
    let is_shared = |row: &usize| shared.get(*row) == Some(&true);
    let in_all = read[0]
        .iter()
        .copied()
        .filter(is_shared)
        .collect::<Vec<_>>();
    let taken = |store: &[u8], side: &StoreSide, read: &[usize]| {
        let held = &side.structure.instances;
        rows_as_whole(held, decode_rows_with_structure(store, held, read)?, false)
    };
    let in_all = taken(base, &rows.sides[0], &in_all)?;
    let copies = (rows.sides.into_par_iter())
        .zip([base.to_vec(), studio, files])
        .zip(stands.into_par_iter().zip(read).zip(&rows.in_base))
        .map(|((side, store), ((stands, read), in_base))| {
            let own = read.iter().copied().filter(|row| !is_shared(row));
            let own = taken(&store, &side, &own.collect::<Vec<_>>())?;
            let (mut own, mut in_all) = (own.into_iter(), in_all.iter().cloned());
            let values = read.iter().filter_map(|row| match is_shared(row) {
                true => in_all.next(),
                false => own.next(),
            });
            let alike = (read.iter())
                .map(|row| in_base[*row].is_some_and(|row| rows.alike[row]))
                .collect();
            let structure = side.structure;
            let held = &structure.instances;
            let mut values = read.iter().zip(values).peekable();
            let instances = (stands.iter())
                .map(|row| {
                    let read = values.next_if(|(read, _)| *read == row);
                    let mut instance = read.map_or_else(|| held[*row].bare(), |(_, read)| read);
                    instance.parent_index = (instance.parent_index)
                        .and_then(|parent| stands.binary_search(&parent).ok());
                    instance
                })
                .collect();
            let document = SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances,
            };
            let copy = CopyRead {
                store: store.to_vec(),
                structure,
                stands,
                read,
                alike,
            };
            Ok((document, copy))
        })
        .collect::<Result<Vec<_>>>()?;
    let [
        (base_document, base),
        (studio_document, studio),
        (files_document, files),
    ] = <[_; 3]>::try_from(copies)
        .ok()
        .context("Three copies make three documents")?;
    Ok(Some((
        [base_document, files_document, studio_document],
        UnlikeRows {
            base,
            files,
            studio,
        },
    )))
}

/// The rows of each copy that stand in the documents a merge takes: the ones
/// it reads, what stands above them, and what stands under or beside a script
/// or what holds one, which names a script's file.
fn rows_that_stand(rows: &RowsBeside) -> [Vec<usize>; 3] {
    let mut stands = rows.same.iter().map(|same| !same).collect::<Vec<_>>();
    let above =
        |side: &StoreSide, row: usize, seen: &mut Vec<bool>, stands: &mut dyn FnMut(usize)| {
            let mut at = Some(row);
            while let Some(row) = at.filter(|row| !std::mem::replace(&mut seen[*row], true)) {
                stands(row);
                at = side.structure.instances[row].parent_index;
            }
        };
    for (side, in_base) in rows.unlike_trees() {
        let instances = &side.structure.instances;
        let count = instances.len();
        let mut holds_script = vec![false; count];
        for (row, instance) in instances.iter().enumerate() {
            if is_lua_source_class(&instance.class_name) {
                above(side, row, &mut holds_script, &mut |_| {});
            }
        }
        let mut seen = vec![false; count];
        for (row, instance) in instances.iter().enumerate() {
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
    let base = SettingsBytecode::held_structure(base)?;
    let files = SettingsBytecode::held_structure(files)?;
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
pub(crate) fn under_ids_of(base: &[u8], copy: &[u8]) -> Result<Option<Vec<u8>>> {
    if copy == base {
        return Ok(Some(copy.to_vec()));
    }
    let ids = ids_under(base, copy)?;
    ids.map(|ids| with_ids(copy, &ids)).transpose()
}

/// Those ids, by the rows of `copy`.
pub(super) fn ids_under(base: &[u8], copy: &[u8]) -> Result<Option<Vec<String>>> {
    Ok(match ids_told_in_order(base, copy)? {
        Some(ids) => Some(ids),
        None => match_block_stores_compact(base, copy)?.map(|(ids, _)| ids),
    })
}

/// Whether one of two copies of a store holds no id the other lacks.
fn pair_off(one: &[u8], other: &[u8]) -> bool {
    let structure = |store| SettingsBytecode::held_structure(store).ok();
    let Some((one, other)) = structure(one).zip(structure(other)) else {
        return false;
    };
    fn ids(store: &SettingsBytecode) -> AHashSet<&str> {
        let ids = store.instances.iter();
        ids.map(|instance| instance.settings_id.as_str()).collect()
    }
    let (one, other) = rayon::join(|| ids(&one), || ids(&other));
    one.is_subset(&other) || other.is_subset(&one)
}

/// Whether `merged`, which a merge made of `files`, holds each of their
/// instances under its id there.
pub(super) fn keeps_ids(files: Option<&SnapshotEntry>, merged: Option<&SnapshotEntry>) -> bool {
    match (files, merged) {
        (Some(SnapshotEntry::File(files)), Some(SnapshotEntry::File(merged))) => {
            pair_off(files, merged)
        }
        _ => false,
    }
}

/// Whether each instance Studio's copy holds under an id of the last sync is
/// the one that had it, by its UniqueId, or without one by its place.
fn ids_stand(rows: &RowsBeside) -> bool {
    let ([base, studio, _], in_base) = (&rows.sides, &rows.in_base[1]);
    let stands = |(row, at): (usize, &Option<usize>)| {
        let Some(at) = *at else {
            return true;
        };
        let (was, now) = (
            &base.structure.instances[at],
            &studio.structure.instances[row],
        );
        base.unique_ids[at] == studio.unique_ids[row]
            && was.class_name == now.class_name
            && (base.unique_ids[at] != [0; 16]
                || was.name == now.name
                    && was.parent_index == now.parent_index.and_then(|parent| in_base[parent]))
    };
    in_base.par_iter().enumerate().all(stands)
}

pub(super) fn ids_of(document: &SettingsBytecode) -> Vec<String> {
    let ids = document.instances.iter();
    ids.map(|instance| instance.settings_id.clone()).collect()
}

pub(crate) fn with_ids(copy: &[u8], ids: &[String]) -> Result<Vec<u8>> {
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
    let base_instances = &base_rows.structure.instances;
    let mut named = vec![false; base_instances.len()];
    for (side, in_base) in rows.sides.iter().zip(&rows.in_base) {
        for row in side.named.iter().filter_map(|row| in_base[*row]) {
            named[row] = true;
        }
    }
    let pairs = (base_instances.iter().enumerate())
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
    let service = (base_instances.iter())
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
            || read(base, base_instances, &in_base),
            || read(studio, &studio_rows.structure.instances, &in_studio),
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
    let is_read = |same: &[bool], row: &Option<usize>| row.is_none_or(|row| !same[row]);
    for (side, in_base) in rows.unlike_trees() {
        let instances = &side.structure.instances;
        let none = vec![false; instances.len()];
        let differs = (in_base.iter())
            .map(|row| is_read(&rows.same, row))
            .collect::<Vec<_>>();
        let read = instances_read(instances, (&differs, &none), (true, true));
        placing.extend(read.into_iter().filter_map(|row| in_base[row]));
    }
    for row in placing {
        rows.same[row] = false;
    }
    let ids_of = |(side, in_base): (&'_ StoreSide, &'_ [Option<usize>])| {
        let ids = side.unique_ids.iter().copied().zip(in_base.iter().copied());
        ids.filter(|(unique_id, _)| *unique_id != [0; 16])
            .collect::<Vec<_>>()
    };
    let ids = rows.unlike_trees().flat_map(ids_of).collect::<Vec<_>>();
    let read = (ids.iter())
        .filter(|(_, row)| is_read(&rows.same, row))
        .map(|(unique_id, _)| *unique_id)
        .collect::<AHashSet<_>>();
    for (unique_id, row) in ids {
        if let Some(row) = row
            && read.contains(&unique_id)
        {
            rows.same[row] = false;
        }
    }
}

/// Has the instances read whose place does not tell them without a last sync,
/// but what they hold: with all below them those that are named or placed
/// another way in Studio, and same-named siblings where one of them or an
/// instance below it differs or they stand in another order, and what refers to
/// one of those by its place.
fn read_what_tells_them(rows: &mut RowsBeside, stores: [&[u8]; 2]) -> Result<()> {
    let mut told = Vec::new();
    let base = &rows.sides[0].structure.instances;
    let sides = rows.sides.iter().zip(&rows.in_base).zip(stores);
    for ((side, in_base), store) in sides {
        let instances = &side.structure.instances;
        let elsewhere = |row: usize| {
            let (now, was) = (&instances[row], in_base[row].map(|row| &base[row]));
            was.is_some_and(|was| {
                let parent = now.parent_index.and_then(|parent| in_base[parent]);
                (&was.name, was.parent_index) != (&now.name, parent)
            })
        };
        let mut unlike = vec![false; instances.len()];
        for (row, of_base) in in_base.iter().enumerate() {
            let mut at = Some(row).filter(|_| of_base.is_none_or(|row| !rows.alike[row]));
            while let Some(row) = at.filter(|row| !std::mem::replace(&mut unlike[*row], true)) {
                at = instances[row].parent_index;
            }
        }
        let name = |row: usize| (instances[row].parent_index, instances[row].name.as_str());
        let mut of_name = AHashMap::<_, (usize, bool, Option<usize>)>::new();
        for (row, unlike) in unlike.iter().enumerate() {
            let (count, differs, before) = of_name.entry(name(row)).or_default();
            *count += 1;
            *differs |= unlike | (in_base[row] < *before);
            *before = in_base[row];
        }
        let children = settings_children_by_parent(&side.structure);
        let mut read = vec![false; instances.len()];
        let mut below = (0..instances.len())
            .filter(|row| elsewhere(*row) || matches!(of_name[&name(*row)], (2.., true, _)))
            .collect::<Vec<_>>();
        while let Some(row) = below.pop() {
            if !std::mem::replace(&mut read[row], true) {
                told.extend(in_base[row]);
                below.extend(&children[row]);
            }
        }
        if read.contains(&true) {
            let leads = |_: Option<&str>, place: Option<usize>, _: &[String]| {
                place.is_some_and(|row| read.get(row) == Some(&true))
            };
            let referring = rows_referring(store, leads)?;
            told.extend(referring.into_iter().filter_map(|row| in_base[row]));
        }
    }
    for row in told {
        rows.same[row] = false;
    }
    Ok(())
}

impl UnlikeRows {
    /// The three documents with every instance, those that all three hold the
    /// same without their values.
    pub(super) fn whole(&self, documents: [SettingsBytecode; 3]) -> [SettingsBytecode; 3] {
        let [base, files, studio] = documents;
        let (base, (files, studio)) = rayon::join(
            || self.base.with_the_rest(base),
            || {
                rayon::join(
                    || self.files.with_the_rest(files),
                    || self.studio.with_the_rest(studio),
                )
            },
        );
        [base, files, studio]
    }

    /// How the instances of the three documents are named.
    pub(super) fn names(&self) -> [InstanceNames<'_>; 3] {
        [&self.base, &self.files, &self.studio]
            .map(|copy| InstanceNames::of_rows(&copy.structure, &copy.stands))
    }
}

impl CopyRead {
    pub(super) fn store(&self) -> &[u8] {
        &self.store
    }

    /// All instances of this copy, without their values.
    pub(super) fn instances(&self) -> &[SettingsBytecodeInstance] {
        &self.structure.instances
    }

    pub(super) fn ids_of_the_rest(&self) -> impl Iterator<Item = &str> {
        let mut stands = self.stands.iter().peekable();
        let rows = self.structure.instances.iter().enumerate();
        rows.filter(move |(row, _)| stands.next_if_eq(&row).is_none())
            .map(|(_, instance)| &*instance.settings_id)
    }

    /// The store of `document`, which holds all instances of this copy or of
    /// the others, with the values of those that were read alone.
    pub(super) fn encoded_whole(&self, mut document: SettingsBytecode) -> Result<Vec<u8>> {
        reindex_references(&mut document);
        EditedStore::with_rows(&self.store, Arc::clone(&self.structure), &self.read)?
            .rewriting_moved_blocks()
            .encode_restructured(&document)
    }

    /// The store of what the merge made of `own`, this copy's document in it,
    /// or of that document itself: each instance that was not read with the
    /// values this copy holds, and the rest where they stand.
    pub(super) fn encoded(
        &self,
        mut merged: SettingsBytecode,
        own: Option<&SettingsBytecode>,
    ) -> Result<Vec<u8>> {
        // An instance all three hold the same, which was read to place others,
        // stands as this copy holds it where the merge left it alone.
        let mut read = self.read.clone();
        let mut alike = self.alike.iter();
        read.retain(|row| {
            let at = self.stands.binary_search(row).unwrap_or_default();
            let alike = alike.next() == Some(&true);
            let id = &self.structure.instances[*row].settings_id;
            let left = merged.instances.get_mut(at).filter(|merged| {
                alike
                    && merged.settings_id == *id
                    && own.is_none_or(|own| own.instances[at] == **merged)
            });
            let changed = left.is_none();
            if let Some(left) = left {
                left.properties.clear();
                left.attributes.clear();
            }
            changed
        });
        let merged = match own {
            Some(own) => self.merged_with_the_rest(own, merged)?,
            None => self.with_the_rest(merged),
        };
        EditedStore::with_rows(&self.store, Arc::clone(&self.structure), &read)?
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
        let mut whole = self.structure.bare();
        whole.version = document.version;
        for (row, mut instance) in self.stands.iter().zip(document.instances) {
            instance.parent_index = whole.instances[*row].parent_index;
            whole.instances[*row] = instance;
        }
        whole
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
            let records = &self.structure.instances;
            let mut placed = Vec::with_capacity(records.len());
            let mut of_row = vec![None; records.len()];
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
            let mut tops = Vec::new();
            let mut parents = Vec::with_capacity(placed.len());
            for (at, taken) in placed.iter().enumerate() {
                let parent = match taken {
                    Err(row) => (records[*row].parent_index).map(|parent| of_row[parent]),
                    Ok(at) => (merged.instances[*at].parent_index).map(|parent| of_merged[parent]),
                };
                let parent = parent
                    .map(|parent| {
                        parent.context("A merge left out what an unchanged instance stands in")
                    })
                    .transpose()?;
                match parent {
                    None => tops.push(at),
                    Some(parent) => children[parent].push(at),
                }
                parents.push(parent);
            }
            // A copy that keeps the rows of another rather than their order
            // keeps them here too, but for one that now belongs to a later one.
            let order = if stands_depth_first(records) {
                let mut order = Vec::with_capacity(placed.len());
                tops.reverse();
                while let Some(at) = tops.pop() {
                    order.push(at);
                    tops.extend(children[at].iter().rev());
                }
                order
            } else {
                let count = placed.len();
                crate::settings::instance::after_their_parents(0..count, count, |at| parents[at])
            };
            let mut stands = vec![0; placed.len()];
            for (row, at) in order.iter().enumerate() {
                stands[*at] = row;
            }
            let mut instances = Vec::with_capacity(order.len());
            for at in order {
                let mut instance = match placed[at] {
                    Err(row) => records[row].bare(),
                    Ok(at) => {
                        let bare = merged.instances[at].bare();
                        std::mem::replace(&mut merged.instances[at], bare)
                    }
                };
                instance.parent_index = parents[at].map(|parent| stands[parent]);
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

/// Whether each of `instances` stands before those below it, and these before
/// its next sibling.
fn stands_depth_first(instances: &[SettingsBytecodeInstance]) -> bool {
    let mut open = Vec::new();
    instances.iter().enumerate().all(|(row, instance)| {
        while instance.parent_index != open.last().copied() && open.pop().is_some() {}
        let stands = instance.parent_index == open.last().copied();
        open.push(row);
        stands
    })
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

/// `studio`, each store of it with the ids of the files' where the two hold
/// the same instances at the same places in the same blocks
/// (`BlockStore::with_ids_of`), or the same tree (`ids_in_the_same_tree`), or
/// else as `kept` says (`ids_in_kept_order`), or with those its instances had
/// when the two were last `synced`.
pub(super) fn with_the_files_ids(
    files: &ProjectSnapshot,
    studio: &ProjectSnapshot,
    (kept, synced): (
        impl Fn(&Path) -> Option<Vec<String>> + Sync,
        impl Fn(&Path) -> Option<FileBytes> + Sync,
    ),
) -> ProjectSnapshot {
    let _span = crate::app::profile::span("Studio's stores under the files' ids");
    let aligned = |(path, [files, held]): (&PathBuf, [&FileBytes; 2])| {
        if !reads_in_blocks(held) || !reads_in_blocks(files) {
            return None;
        }
        let (store, theirs) = (
            BlockStore::open(&**held).ok()?,
            BlockStore::open(&**files).ok()?,
        );
        if store.holds_structure_of(&theirs) {
            return None;
        }
        let in_place = store.with_ids_of(&theirs).ok()?;
        let in_the_same_tree = || {
            let service = super::replacement::settings_path_service_name(path)?;
            with_ids(held, &ids_in_the_same_tree(&theirs, &store, service).ok()??).ok()
        };
        let as_kept = || with_ids(held, &kept(path)?).ok();
        in_place
            .or_else(in_the_same_tree)
            .or_else(as_kept)
            .or_else(|| under_ids_of(&synced(path)?, held).ok()?)
            .map(|store| (path.clone(), SnapshotEntry::file(store)))
    };
    let stores = (files.unlike_stores(studio).into_par_iter())
        .filter_map(aligned)
        .collect::<Vec<_>>();
    let mut studio = studio.clone();
    studio.entries.extend(stores);
    studio
}

/// The instances of `store`, which holds `instances`, at `rows`.
pub(crate) fn instances_at(
    store: &[u8],
    instances: &[SettingsBytecodeInstance],
    rows: &[usize],
) -> Result<Vec<SettingsBytecodeInstance>> {
    if reads_in_blocks(store) {
        return decode_rows_with_structure(store, instances, rows);
    }
    let document = decode_settings_bytecode(store)?;
    let rows = rows.iter().map(|row| document.instances[*row].clone());
    Ok(rows.collect())
}

/// An instance with the id and the name of its parent.
pub(super) type Placed = (SettingsBytecodeInstance, Option<[String; 2]>);

/// The instances the two hold another way, of the files' copy, which may
/// lack the store, and of the other.
pub(super) fn instances_apart(
    files: Option<&SnapshotEntry>,
    other: &SnapshotEntry,
) -> Result<[Vec<Placed>; 2]> {
    let parents = |rows: &[SettingsBytecodeInstance], all: &[SettingsBytecodeInstance]| {
        let parents = rows.iter().map(|row| {
            let parent = &all[row.parent_index?];
            Some([&parent.settings_id, &parent.name].map(String::clone))
        });
        parents.collect::<Vec<_>>()
    };
    let apart = |files: &FileBytes, other: &FileBytes| {
        let Some(unlike) = values_unlike(files, other)? else {
            return rows_apart(files, other);
        };
        let tree = SettingsBytecode::held_structure(files)?;
        let rows = unlike.into_keys().collect::<Vec<_>>();
        anyhow::Ok(Some([(Arc::clone(&tree), rows.clone()), (tree, rows)]))
    };
    if let (Some(SnapshotEntry::File(files)), SnapshotEntry::File(other)) = (files, other)
        && [files, other].iter().all(|store| reads_in_blocks(store))
        && let Some([of_files, of_other]) = apart(files, other)?
    {
        let read = |store, (structure, rows): (Arc<SettingsBytecode>, Vec<usize>)| {
            let read = decode_rows_with_structure(store, &structure.instances, &rows)?;
            let parents = parents(&read, &structure.instances);
            anyhow::Ok(read.into_iter().zip(parents).collect())
        };
        return Ok([read(files, of_files)?, read(other, of_other)?]);
    }
    let whole = |store| {
        let rows = settings_document(store)?.instances;
        let parents = parents(&rows, &rows);
        anyhow::Ok(rows.into_iter().zip(parents).collect())
    };
    Ok([whole(files)?, whole(Some(other))?])
}

/// `store` as `change` makes it, which has the values of the instances at
/// `rows` alone.
pub(super) fn rows_changed(
    store: &[u8],
    rows: &[usize],
    change: impl FnOnce(&mut SettingsBytecode) -> Result<()>,
) -> Result<Vec<u8>> {
    let structure = SettingsBytecode::held_structure(store)?;
    store_changed(store, &structure, rows, change)
}

/// `store` with what `synced` holds of each instance that both have, or `None`
/// where that is what it holds.
pub(super) fn with_values_of(synced: &[u8], store: &[u8]) -> Result<Option<Vec<u8>>> {
    if synced == store || ![synced, store].iter().all(|store| reads_in_blocks(store)) {
        return Ok(None);
    }
    if same_structure_frame(synced, store) {
        return Ok(Some(synced.to_vec()));
    }
    let Some(([(_, apart), (held, _)], [in_synced, _])) = rows_placed_apart(store, synced)? else {
        return Ok(None);
    };
    let (rows, theirs): (Vec<_>, Vec<_>) = (apart.into_iter())
        .filter_map(|row| Some((row, in_synced[row]?)))
        .unzip();
    if rows.is_empty() {
        return Ok(None);
    }
    let held = &held.instances;
    let theirs = decode_rows_with_structure(synced, held, &theirs)?;
    let theirs = rows_as_whole(held, theirs, false)?;
    let store = rows_changed(store, &rows, |document| {
        for (row, theirs) in rows.iter().zip(theirs) {
            let row = &mut document.instances[*row];
            if row.class_name == theirs.class_name {
                (row.properties, row.attributes) = (theirs.properties, theirs.attributes);
            }
        }
        Ok(())
    })?;
    Ok(Some(store))
}

/// The instances of the stores that the two hold another way: while they are
/// held, whoever reads these stores shares them.
pub(super) fn structures_apart(
    files: &ProjectSnapshot,
    studio: &ProjectSnapshot,
) -> Vec<Arc<SettingsBytecode>> {
    (files.unlike_stores(studio).into_par_iter())
        .flat_map_iter(|(_, sides)| sides)
        .filter_map(|store| SettingsBytecode::held_structure(store).ok())
        .collect()
}

pub(super) fn held_structure(entry: &SnapshotEntry) -> Option<Arc<SettingsBytecode>> {
    match entry {
        SnapshotEntry::File(store) => SettingsBytecode::held_structure(store).ok(),
        _ => None,
    }
}

/// `store`, which holds the instances of `structure`, with those at `rows`
/// having what `now` holds otherwise than `was` as it is there.
pub(super) fn with_values_at(
    store: &[u8],
    structure: &Arc<SettingsBytecode>,
    rows: &[usize],
    [was, now]: [&[SettingsBytecodeInstance]; 2],
) -> Result<Vec<u8>> {
    const ATTRIBUTES: &str = "Attributes";
    let _span = crate::app::profile::span("values of a store written");
    let apart = |at: usize| {
        let sides = [&was[at], &now[at]].map(|side| &side.properties);
        let names = sides.into_iter().flat_map(Map::keys);
        names.filter(move |name| sides[0].get(*name) != sides[1].get(*name))
    };
    let mut names = (0..rows.len()).flat_map(apart).collect::<AHashSet<_>>();
    let attributes = ATTRIBUTES.to_string();
    let gives_attributes = (was.iter().zip(now)).any(|(was, now)| was.attributes != now.attributes);
    if gives_attributes {
        names.insert(&attributes);
    }
    let mut touched = vec![false; structure.instances.len()];
    for row in rows {
        touched[*row] = true;
    }
    let patch = |row: usize, held: &mut SettingsBytecodeInstance| {
        let at = rows.partition_point(|held| *held < row);
        for name in apart(at) {
            match now[at].properties.get(name) {
                Some(value) => held.properties.insert(name.clone(), value.clone()),
                None => held.properties.remove(name),
            };
        }
        if gives_attributes {
            held.attributes.clone_from(&now[at].attributes);
        }
    };
    let is_named = |name: &str| names.iter().any(|held| *held == name);
    if let Some(written) = BlockStore::open(store)?.patched(&touched, &is_named, &patch)? {
        return Ok(written);
    }
    store_changed(store, structure, rows, |document| {
        for (row, now) in rows.iter().zip(now) {
            let held = &mut document.instances[*row];
            held.properties.clone_from(&now.properties);
            held.attributes.clone_from(&now.attributes);
        }
        Ok(())
    })
}

/// `rows_changed` of a store that holds the instances of `structure`.
pub(super) fn store_changed(
    store: &[u8],
    structure: &Arc<SettingsBytecode>,
    rows: &[usize],
    change: impl FnOnce(&mut SettingsBytecode) -> Result<()>,
) -> Result<Vec<u8>> {
    if !reads_in_blocks(store) {
        let mut document = decode_settings_bytecode(store)?;
        change(&mut document)?;
        return encode_settings_bytecode(&document);
    }
    let held = decode_rows_with_structure(store, &structure.instances, rows)?;
    let mut document = rows_read(structure.bare(), rows, held, false)?;
    change(&mut document)?;
    EditedStore::with_rows(store, Arc::clone(structure), rows)?.encode_restructured(&document)
}

/// The store the merge wrote, read where `previous`, Studio's document of
/// that merge, is, and as `instances_read` has it for a push.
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
    let differs = (structure.instances.iter())
        .map(|instance| !unread.contains(instance.settings_id.as_str()))
        .collect::<Vec<_>>();
    let read = instances_read(&structure.instances, (&differs, &[]), (true, false));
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
