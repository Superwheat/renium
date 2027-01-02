use std::collections::{BTreeMap, BTreeSet};
use std::sync::Weak;

use ahash::{AHashMap, AHashSet};
use anyhow::{Context, Result};
use rbx_dom_weak::types::VariantType as RbxVariantType;
use rbx_reflection::{
    DataType as RbxDataType, PropertyKind as RbxPropertyKind,
    PropertySerialization as RbxPropertySerialization, ReflectionDatabase,
    Scriptability as RbxScriptability,
};
use serde_json::{Value, json};

use super::super::captured::UNIQUE_ID;
use super::*;
use crate::editor::types::{
    BulkColumnKind, BulkPackageTarget, BulkPropertyColumn, BulkPropertyValues, BulkTreeNode,
    EditedValues, EditorBulkPropertyPatch,
};
use crate::settings::equivalence::{
    reconciliation_property_is_derived, reconciliation_property_values_equal,
};
use crate::system::LockRecover;

#[derive(Clone)]
enum ExtractedValue {
    Bool(bool),
    Int(i64),
    F64(f64),
    String(String),
    Vec3([f32; 3]),
    Color3([f32; 3]),
    CFrame([f32; 12]),
    EnumItem(String),
    Json(Value),
}

enum BulkEdit {
    Property(usize, String, ExtractedValue),
    Attribute(usize, String, Option<Value>),
    AttributesReplace(usize, serde_json::Map<String, Value>),
    Tag(usize, String, bool),
}

impl BulkEdit {
    fn row(&self) -> usize {
        match self {
            Self::Property(r, _, _) | Self::Attribute(r, _, _) | Self::Tag(r, _, _) => *r,
            Self::AttributesReplace(r, _) => *r,
        }
    }
}

pub(crate) struct BulkHybridDelta {
    pub(crate) service: String,
    pub(crate) patch: Option<EditorBulkPropertyPatch>,
    pub(crate) extra_desired_rows: Vec<usize>,
    pub(crate) extra_observed_rows: Vec<usize>,
    /// `(observed_row, property_name)` entries on rows materialized by the hybrid
    /// delta (both `extra_observed_rows` and their namesake siblings) whose plain
    /// property values `patch` already writes, so `prepare_hybrid_bulk_delta`
    /// syncs `previous` and omits duplicate delta writes or resets.
    pub(crate) bulk_handled_on_extra: Vec<(usize, String)>,
    pub(crate) obs_to_des: Vec<Option<usize>>,
    /// The instances of either store without their values: one document where
    /// both hold the same.
    pub(crate) skeletons: [Arc<SettingsBytecode>; 2],
}

pub(crate) enum BulkDiffOutcome {
    Unchanged,
    Patch(EditorBulkPropertyPatch),
    Hybrid(Box<BulkHybridDelta>),
    Fallback,
}

fn log_fallback(service: &str, detail: std::fmt::Arguments<'_>) {
    crate::app::output::log_global(
        4,
        format_args!("[renium] bulk diff fallback ({service}): {detail}"),
    );
}

/// The trees held at once, and their instances, also once nothing used them
/// for a while.
const MAX_HELD_TREES: usize = 64;
const MAX_HELD_ROWS: usize = 1_000_000;
const IDLE_HELD_ROWS: usize = 300_000;

/// How many instances a store holds, and the length and digest of its structure.
type TreeKey = (usize, usize, [u8; 16]);

/// The instances of a store without their values, which the copies of it that
/// hold the same ones share, and how they stand.
struct HeldTree {
    key: TreeKey,
    structure: Arc<SettingsBytecode>,
    topology: OnceLock<Option<SingleStoreTopology>>,
    rows: OnceLock<Arc<AHashMap<String, usize>>>,
}

/// The place of each row among its namesakes, the package it is of, and
/// whether another of its name and class stands beside it or what holds it.
type SingleStoreTopology = (Vec<u32>, Vec<Option<usize>>, Vec<bool>);

fn compute_single_store_topology(rows: &[SettingsBytecodeInstance]) -> Option<SingleStoreTopology> {
    let row_count = rows.len();
    if rows.iter().skip(1).any(|row| row.parent_index.is_none()) {
        return None;
    }
    let mut sibling_ordinals = vec![1_u32; row_count];
    let mut is_package_root = vec![false; row_count];
    let count_names = || {
        let mut counts = AHashMap::with_capacity(row_count);
        for (index, row) in rows.iter().enumerate() {
            if let Some(parent) = row.parent_index {
                let count = counts.entry((parent, row.name.as_str())).or_insert(0);
                *count += 1;
                sibling_ordinals[index] = *count;
                is_package_root[parent] |= row.class_name == "PackageLink";
            }
        }
    };
    let mut is_twin = vec![false; row_count];
    let find_twins = || {
        let mut twins = AHashMap::with_capacity(row_count);
        for (index, row) in rows.iter().enumerate() {
            let key = (row.parent_index, row.name.as_str(), row.class_name.as_str());
            if let Some(twin) = twins.insert(key, index) {
                is_twin[twin] = true;
                is_twin[index] = true;
            }
        }
    };
    rayon::join(count_names, find_twins);
    let mut package_root_of = vec![None; row_count];
    let mut visited = vec![false; row_count];
    let mut chain = Vec::with_capacity(64);
    for index in 0..row_count {
        if visited[index] {
            continue;
        }
        chain.clear();
        let mut cursor = Some(index);
        let mut parent_pkg = None;
        let mut parent_twin = false;
        while let Some(node) = cursor {
            if node >= row_count || chain.len() > row_count {
                return None;
            }
            if visited[node] {
                parent_pkg = package_root_of[node];
                parent_twin = is_twin[node];
                break;
            }
            chain.push(node);
            cursor = rows[node].parent_index;
        }
        for &node in chain.iter().rev() {
            if is_package_root[node] {
                parent_pkg = Some(node);
            }
            if is_twin[node] {
                parent_twin = true;
            }
            package_root_of[node] = parent_pkg;
            is_twin[node] = parent_twin;
            visited[node] = true;
        }
    }
    Some((sibling_ordinals, package_root_of, is_twin))
}

/// The trees read last, the newest behind the others: a command compares and
/// merges a few copies of a store, each more than once.
static HELD_TREES: Mutex<Vec<Arc<HeldTree>>> = Mutex::new(Vec::new());

/// The trees read before the last ones that have `rows` together, no longer
/// held.
fn older_trees_than(rows: usize) -> Vec<Arc<HeldTree>> {
    let mut held = HELD_TREES.lock_recover();
    let mut left = rows;
    let kept = (held.iter().rev().take(MAX_HELD_TREES))
        .take_while(|tree| {
            let fits = tree.key.0 <= left;
            left = left.saturating_sub(tree.key.0);
            fits
        })
        .count();
    let older = held.len() - kept;
    held.drain(..older).collect()
}

/// Keeps of the trees only what a command needs first.
pub(crate) fn rest_held_trees() {
    drop(older_trees_than(IDLE_HELD_ROWS));
    for tree in &mut *HELD_TREES.lock_recover() {
        *tree = Arc::new(HeldTree::new(tree.key, Arc::clone(&tree.structure)));
    }
}

impl HeldTree {
    fn new(key: TreeKey, structure: Arc<SettingsBytecode>) -> Self {
        Self {
            key,
            structure,
            topology: OnceLock::new(),
            rows: OnceLock::new(),
        }
    }

    fn key(store: &BlockStore<'_>) -> TreeKey {
        (store.rows, store.structure.decoded, store.structure.digest)
    }

    /// The tree of `store`, where it is held.
    fn held(store: &BlockStore<'_>) -> Option<Arc<Self>> {
        let key = Self::key(store);
        let mut held = HELD_TREES.lock_recover();
        let at = held.iter().position(|tree| tree.key == key)?;
        let tree = held.remove(at);
        held.push(Arc::clone(&tree));
        Some(tree)
    }

    fn of(store: &BlockStore<'_>) -> Result<Arc<Self>> {
        // Those that somebody still works with.
        static IN_USE: Mutex<Vec<(TreeKey, Weak<SettingsBytecode>)>> = Mutex::new(Vec::new());
        let in_use = || IN_USE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tree) = Self::held(store) {
            return Ok(tree);
        }
        let key = Self::key(store);
        let known = in_use().iter().find(|(of, _)| *of == key).cloned();
        let structure = match known.and_then(|(_, structure)| structure.upgrade()) {
            Some(structure) => structure,
            None => {
                let structure = Arc::new(store.structure_of(store.structure_frame()?)?);
                let mut in_use = in_use();
                in_use.retain(|(_, structure)| structure.strong_count() > 0);
                in_use.push((key, Arc::downgrade(&structure)));
                structure
            }
        };
        let read = Arc::new(Self::new(key, structure));
        HELD_TREES.lock_recover().push(Arc::clone(&read));
        // A command would wait for a large one to be freed.
        let older = older_trees_than(MAX_HELD_ROWS);
        rayon::spawn(move || drop(older));
        Ok(read)
    }

    /// Nobody waits for another here: a thread of the pool that works it out
    /// can take on the work of a command that needs the same tree meanwhile.
    fn topology(&self) -> Option<&SingleStoreTopology> {
        if self.topology.get().is_none() {
            let topology = compute_single_store_topology(&self.structure.instances);
            let _ = self.topology.set(topology);
        }
        self.topology.get()?.as_ref()
    }
}

impl BlockStore<'_> {
    /// Every instance with its id, name, class and parent, and no values.
    pub(crate) fn structure(&self) -> Result<SettingsBytecode> {
        match HeldTree::held(self) {
            Some(tree) => Ok(tree.structure.bare()),
            None => self.structure_of(self.structure_frame()?),
        }
    }

    /// `structure`, held for the next store that holds the same instances.
    pub(crate) fn held_structure(&self) -> Result<Arc<SettingsBytecode>> {
        Ok(Arc::clone(&HeldTree::of(self)?.structure))
    }

    pub(crate) fn held_rows(&self) -> Result<HeldRows> {
        let tree = HeldTree::of(self)?;
        let rows = (tree.rows).get_or_init(|| Arc::new(tree.structure.rows_of_ids()));
        Ok((Arc::clone(&tree.structure), Arc::clone(rows)))
    }
}

const MAX_EXTRA_ROWS: usize = 256;

/// What to write, the rows that differ in more, and whether one holds another
/// UniqueId.
type Found = (Vec<BulkEdit>, Vec<(usize, usize)>, bool);

struct Sides<'a> {
    desired: &'a BlockStore<'a>,
    observed: &'a BlockStore<'a>,
    desired_rows: &'a [SettingsBytecodeInstance],
    observed_rows: &'a [SettingsBytecodeInstance],
    obs_to_des: &'a [Option<usize>],
    is_twin: &'a [bool],
    /// The names of the values to give each desired row, where only those of
    /// an edit go.
    edited: Option<Vec<Option<&'a BTreeSet<String>>>>,
    database: &'a ReflectionDatabase<'a>,
    service: &'a str,
}

impl Sides<'_> {
    fn gives(&self, desired: usize) -> bool {
        (self.edited.as_ref()).is_none_or(|edited| edited[desired].is_some())
    }

    fn gives_value(&self, desired: usize, name: &str) -> bool {
        let Some(edited) = &self.edited else {
            return true;
        };
        let class = self.desired_rows[desired].class_name.as_str();
        edited[desired].is_some_and(|names| {
            names.contains(name)
                || name == UNIQUE_ID
                || name == "Attributes" && names.iter().any(|name| name.starts_with('@'))
                || crate::rbx::encode::other_content_uri_name(class, name)
                    .is_some_and(|other| names.contains(other))
        })
    }

    fn gives_attribute(&self, desired: usize, name: &str) -> bool {
        (self.edited.as_ref()).is_none_or(|edited| {
            edited[desired].is_some_and(|names| names.contains(&format!("@{name}")))
        })
    }

    fn desired_of(&self, observed: usize) -> Option<usize> {
        if self.obs_to_des.is_empty() {
            Some(observed)
        } else {
            self.obs_to_des[observed]
        }
    }

    fn remap(&self) -> Option<&[Option<usize>]> {
        (!self.obs_to_des.is_empty()).then_some(self.obs_to_des)
    }
}

#[cfg(test)]
pub(crate) fn diff_v12_bulk_plain_properties(
    desired_bytes: &[u8],
    observed_bytes: &[u8],
    service: &str,
) -> Result<BulkDiffOutcome> {
    diff_v12_bulk_paired(desired_bytes, observed_bytes, service, None, &[])
}

/// `paired` is the observed store's document whose instances have the ids of
/// their counterparts in the desired one, where a merge paired the two. Where
/// values were `edited`, the patch gives those alone, and there is none if one
/// of them needs more than a patch.
pub(crate) fn diff_v12_bulk_paired(
    desired_bytes: &[u8],
    observed_bytes: &[u8],
    service: &str,
    paired: Option<&SettingsBytecode>,
    edited: &[EditedValues],
) -> Result<BulkDiffOutcome> {
    let (Ok(desired), Ok(observed)) = (
        BlockStore::open(desired_bytes),
        BlockStore::open(observed_bytes),
    ) else {
        return Ok(BulkDiffOutcome::Fallback);
    };
    if desired.rows == 0
        || observed.rows == 0
        || desired.rows.abs_diff(observed.rows) > MAX_EXTRA_ROWS
    {
        return Ok(BulkDiffOutcome::Fallback);
    }
    let database = rbx_reflection_database::get()?;
    let is_service_root =
        |row: &SettingsBytecodeInstance| row.parent_index.is_none() && row.class_name == service;
    let edited = (!edited.is_empty()).then(|| EditedValues::names_by_id(edited));
    let edited_rows = |rows: &[SettingsBytecodeInstance]| {
        let names = edited.as_ref()?;
        Some(
            (rows
                .iter()
                .map(|row| names.get(row.settings_id.as_str()).copied()))
            .collect(),
        )
    };
    if desired.structure.decoded == observed.structure.decoded
        && desired.structure.digest == observed.structure.digest
    {
        let tree = HeldTree::of(&desired)?;
        let rows = &tree.structure.instances;
        let Some((ordinals, packages, is_twin)) = tree.topology() else {
            return Ok(BulkDiffOutcome::Fallback);
        };
        if !is_service_root(&rows[0]) {
            return Ok(BulkDiffOutcome::Fallback);
        }
        let sides = Sides {
            desired: &desired,
            observed: &observed,
            desired_rows: rows,
            observed_rows: rows,
            obs_to_des: &[],
            is_twin: if paired.is_some() { &[] } else { is_twin },
            edited: edited_rows(rows),
            database,
            service,
        };
        let outcome = diff_paired(&sides, (ordinals, packages), packages)?;
        let skeletons = || [&tree, &tree].map(|tree| Arc::clone(&tree.structure));
        return Ok(with_skeletons(outcome, skeletons));
    }
    let pairing = crate::app::profile::span("bulk diff rows paired");
    let (desired_rows, observed_rows) =
        rayon::join(|| desired.structure(), || observed.structure());
    let (mut desired_rows, mut observed_rows) = (desired_rows?.instances, observed_rows?.instances);
    if desired_rows.len() != desired.rows
        || observed_rows.len() != observed.rows
        || !is_service_root(&desired_rows[0])
        || !is_service_root(&observed_rows[0])
        || desired_rows[0].name != observed_rows[0].name
    {
        log_fallback(service, format_args!("root mismatch"));
        return Ok(BulkDiffOutcome::Fallback);
    }
    let (desired_ids, observed_ids) = if let Some(paired) = paired {
        anyhow::ensure!(
            paired.instances.len() == observed.rows,
            "A store changed while its push was being prepared; retry the sync"
        );
        let ids = |rows: &[SettingsBytecodeInstance]| {
            rows.iter()
                .map(|row| Some(row.settings_id.as_str().into()))
                .collect::<Vec<Option<Box<str>>>>()
        };
        (ids(&desired_rows), ids(&paired.instances))
    } else {
        let (desired_ids, observed_ids) = rayon::join(
            || desired.extract_unique_ids_and_root_camera(&mut desired_rows),
            || observed.extract_unique_ids_and_root_camera(&mut observed_rows),
        );
        (desired_ids?, observed_ids?)
    };
    desired_rows[0].properties.clear();
    observed_rows[0].properties.clear();
    let Some(obs_to_des) = pair_rows(
        (&desired_rows, &desired_ids),
        (&observed_rows, &observed_ids),
        true,
        service,
    ) else {
        return Ok(BulkDiffOutcome::Fallback);
    };
    let (Some((ordinals, observed_packages, _)), Some((_, desired_packages, is_twin))) =
        rayon::join(
            || compute_single_store_topology(&observed_rows),
            || compute_single_store_topology(&desired_rows),
        )
    else {
        log_fallback(service, format_args!("topology invalid"));
        return Ok(BulkDiffOutcome::Fallback);
    };
    let sides = Sides {
        desired: &desired,
        observed: &observed,
        desired_rows: &desired_rows,
        observed_rows: &observed_rows,
        obs_to_des: &obs_to_des,
        is_twin: if paired.is_some() { &[] } else { &is_twin },
        edited: edited_rows(&desired_rows),
        database,
        service,
    };
    drop(pairing);
    let outcome = diff_paired(&sides, (&ordinals, &observed_packages), &desired_packages)?;
    Ok(with_skeletons(outcome, || {
        [desired_rows, observed_rows].map(|instances| {
            Arc::new(SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances,
            })
        })
    }))
}

type IdentifiedRows<'a> = (&'a [SettingsBytecodeInstance], &'a [Option<Box<str>>]);

/// The ids `files` gives the instances of `studio`, row by row, where both
/// hold the same tree, in whatever order its siblings stand, and an id, a
/// UniqueId or a name under its parent alone tells each.
pub(crate) fn ids_in_the_same_tree(
    files: &BlockStore<'_>,
    studio: &BlockStore<'_>,
    service: &str,
) -> Result<Option<Vec<String>>> {
    if files.rows != studio.rows {
        return Ok(None);
    }
    let read = |store: &BlockStore<'_>| {
        let mut rows = store.structure()?.instances;
        let ids = store.extract_unique_ids_and_root_camera(&mut rows)?;
        anyhow::Ok((rows, ids))
    };
    let (files, studio) = rayon::join(|| read(files), || read(studio));
    let ((files, file_ids), (studio, studio_ids)) = (files?, studio?);
    let sides = ((&*files, &*file_ids), (&*studio, &*studio_ids));
    let Some(in_files) = pair_rows(sides.0, sides.1, false, service) else {
        return Ok(None);
    };
    let same = (studio.iter().zip(&in_files)).all(|(row, file)| {
        file.is_some_and(|file| {
            files[file].name == row.name
                && files[file].class_name == row.class_name
                && files[file].parent_index == row.parent_index.and_then(|parent| in_files[parent])
        })
    });
    let ids = || (in_files.iter().flatten()).map(|file| files[*file].settings_id.clone());
    Ok(same.then(|| ids().collect()))
}

fn pair_rows(
    (desired, desired_ids): IdentifiedRows<'_>,
    (observed, observed_ids): IdentifiedRows<'_>,
    by_place: bool,
    service: &str,
) -> Option<Vec<Option<usize>>> {
    let mut by_id: AHashMap<&str, usize> = AHashMap::with_capacity(desired.len());
    for (row, id) in desired_ids.iter().enumerate().skip(1) {
        if let Some(id) = id.as_deref()
            && by_id.insert(id, row).is_some()
        {
            log_fallback(service, format_args!("duplicate desired UniqueId"));
            return None;
        }
    }
    let mut obs_to_des = vec![None; observed.len()];
    let mut paired = vec![false; desired.len()];
    obs_to_des[0] = Some(0);
    paired[0] = true;
    let mut seen: AHashSet<&str> = AHashSet::with_capacity(observed.len());
    for (row, id) in observed_ids.iter().enumerate().skip(1) {
        let Some(id) = id.as_deref() else {
            continue;
        };
        if !seen.insert(id) {
            log_fallback(service, format_args!("duplicate observed UniqueId"));
            return None;
        }
        if let Some(&partner) = by_id.get(id) {
            if desired[partner].class_name != observed[row].class_name {
                log_fallback(service, format_args!("class change on matched UniqueId"));
                return None;
            }
            obs_to_des[row] = Some(partner);
            paired[partner] = true;
        }
    }
    // An id that is no number of Studio's own is one the files gave: it tells
    // the instance wherever it stands.
    let given: AHashMap<&str, usize> = (desired.iter().enumerate())
        .filter(|(row, instance)| !paired[*row] && !instance.settings_id.starts_with("debug:"))
        .map(|(row, instance)| (instance.settings_id.as_str(), row))
        .collect();
    for (row, instance) in observed.iter().enumerate().skip(1) {
        if obs_to_des[row].is_none()
            && let Some(&partner) = given.get(instance.settings_id.as_str())
            && desired[partner].class_name == instance.class_name
            && !paired[partner]
        {
            obs_to_des[row] = Some(partner);
            paired[partner] = true;
        }
    }
    let mut free: AHashMap<(usize, &str, &str), std::collections::VecDeque<usize>> =
        AHashMap::new();
    for (row, instance) in desired.iter().enumerate().skip(1) {
        if !paired[row] {
            let key = (
                instance.parent_index?,
                instance.name.as_str(),
                instance.class_name.as_str(),
            );
            free.entry(key).or_default().push_back(row);
        }
    }
    let mut children = vec![Vec::new(); observed.len()];
    for (row, instance) in observed.iter().enumerate().skip(1) {
        children.get_mut(instance.parent_index?)?.push(row);
    }
    let mut keyed = vec![false; observed.len()];
    let mut loose = false;
    let mut queue = std::collections::VecDeque::from([0_usize]);
    while let Some(parent) = queue.pop_front() {
        let desired_parent = obs_to_des[parent];
        for &row in &children[parent] {
            let instance = &observed[row];
            if obs_to_des[row].is_none()
                && let Some(desired_parent) = desired_parent
                && let Some(list) = free.get_mut(&(
                    desired_parent,
                    instance.name.as_str(),
                    instance.class_name.as_str(),
                ))
            {
                let told = |partner: &usize| {
                    observed_ids[row].is_none() || desired_ids[*partner].is_none()
                };
                if !by_place && (list.len() > 1 || !list.front().is_some_and(told)) {
                    return None;
                }
                obs_to_des[row] = list.pop_front();
                keyed[row] = true;
                loose |= keyed[parent]
                    || observed_ids[row].is_some()
                    || !list.is_empty()
                    || obs_to_des[row].is_none_or(|partner| desired_ids[partner].is_some());
            } else if obs_to_des[row].is_some() && desired_parent.is_none() {
                log_fallback(
                    service,
                    format_args!("surviving child under unmatched parent"),
                );
                return None;
            }
            queue.push_back(row);
        }
    }
    let same_tree = desired.len() == observed.len()
        && observed.iter().enumerate().skip(1).all(|(row, instance)| {
            obs_to_des[row].is_some_and(|partner| {
                desired[partner].name == instance.name
                    && desired[partner].parent_index
                        == instance.parent_index.and_then(|parent| obs_to_des[parent])
            })
        });
    if loose && !same_tree {
        log_fallback(
            service,
            format_args!("row paired by place in a changed tree"),
        );
        return None;
    }
    let unpaired: AHashSet<(usize, &str)> = free
        .iter()
        .filter(|(_, rows)| !rows.is_empty())
        .map(|((parent, name, _), _)| (*parent, *name))
        .collect();
    for (row, instance) in observed.iter().enumerate().skip(1) {
        if obs_to_des[row].is_none()
            && let Some(parent) = instance.parent_index.and_then(|parent| obs_to_des[parent])
            && unpaired.contains(&(parent, instance.name.as_str()))
        {
            log_fallback(service, format_args!("class change at one parent and name"));
            return None;
        }
    }
    Some(obs_to_des)
}

fn diff_paired<'a>(
    sides: &Sides<'a>,
    (ordinals, observed_packages): (&[u32], &[Option<usize>]),
    desired_packages: &[Option<usize>],
) -> Result<BulkDiffOutcome> {
    let (desired_rows, observed_rows, service) =
        (sides.desired_rows, sides.observed_rows, sides.service);
    let mut left_desired = Vec::new();
    let mut left_observed = vec![false; observed_rows.len()];
    if !sides.obs_to_des.is_empty() {
        let mut paired = vec![false; desired_rows.len()];
        for (o, row) in observed_rows.iter().enumerate() {
            let Some(d) = sides.obs_to_des[o] else {
                left_observed[o] = sides.edited.is_none();
                continue;
            };
            paired[d] = true;
            let parent = row.parent_index.and_then(|parent| sides.obs_to_des[parent]);
            if o > 0
                && sides.gives(d)
                && (desired_rows[d].name != row.name || desired_rows[d].parent_index != parent)
            {
                left_desired.push(d);
                left_observed[o] = true;
            }
        }
        left_desired.extend((0..desired_rows.len()).filter(|d| !paired[*d] && sides.gives(*d)));
    }
    let count = |left: &[bool]| left.iter().filter(|left| **left).count();
    let structural = !left_desired.is_empty() || left_observed.contains(&true);
    if left_desired.len().max(count(&left_observed)) > MAX_EXTRA_ROWS {
        log_fallback(service, format_args!("structural rows exceed limit"));
        return Ok(BulkDiffOutcome::Fallback);
    }

    let compared = crate::app::profile::span("bulk diff columns compared");
    let found = changed_rows(sides, &left_observed, false, |columns| {
        compare(sides, columns)
    })?;
    drop(compared);
    let (mut edits, mut other_ids) = (Vec::new(), false);
    for unit in found {
        let Some((mut unit_edits, left, others)) = unit else {
            return Ok(BulkDiffOutcome::Fallback);
        };
        edits.append(&mut unit_edits);
        other_ids |= others;
        for (d, o) in left {
            left_desired.push(d);
            left_observed[o] = true;
        }
    }
    left_desired.sort_unstable();
    left_desired.dedup();
    let build = |edits| {
        let _built = crate::app::profile::span("bulk diff patch built");
        let (mut patch, _) = build_bulk_property_patch_with_rows(
            observed_rows,
            ordinals,
            observed_packages,
            edits,
            sides.database,
            service,
        )?;
        patch.other_ids = other_ids;
        Some(patch)
    };
    if left_desired.is_empty() && !left_observed.contains(&true) {
        if edits.is_empty() {
            return Ok(BulkDiffOutcome::Unchanged);
        }
        return Ok(build(edits).map_or(BulkDiffOutcome::Fallback, BulkDiffOutcome::Patch));
    }
    if sides.edited.is_some() || left_desired.len().max(count(&left_observed)) > MAX_EXTRA_ROWS {
        log_fallback(service, format_args!("extra rows exceed limit"));
        return Ok(BulkDiffOutcome::Fallback);
    }
    // The rows left over are written later, and their MeshId changes the
    // MeshType. A joint gets another part together with the place it holds it at.
    edits.retain(|edit| {
        let goes_along = matches!(edit, BulkEdit::Property(_, name, _)
            if matches!(name.as_str(), "MeshType" | "C0" | "C1" | "Enabled"));
        !(goes_along && left_observed[edit.row()])
    });
    let name_of = |row: &'a SettingsBytecodeInstance| (row.parent_index, row.name.as_str());
    let mut names: AHashSet<(bool, Option<usize>, &str)> = AHashSet::new();
    for &d in &left_desired {
        let (parent, name) = name_of(&desired_rows[d]);
        names.insert((true, parent, name));
    }
    for (o, row) in observed_rows.iter().enumerate() {
        if left_observed[o] {
            let (parent, name) = name_of(row);
            names.insert((false, parent, name));
        }
    }
    let handled = |o: usize| {
        let (parent, name) = name_of(&observed_rows[o]);
        left_observed[o]
            || names.contains(&(false, parent, name))
            || sides.desired_of(o).is_some_and(|d| {
                let (parent, name) = name_of(&desired_rows[d]);
                names.contains(&(true, parent, name))
            })
    };
    let mut bulk_handled_on_extra = Vec::new();
    for edit in &edits {
        if let BulkEdit::Property(o, name, _) = edit
            && handled(*o)
        {
            bulk_handled_on_extra.push((*o, name.clone()));
        }
    }
    edits.retain(|edit| !left_observed[edit.row()] || matches!(edit, BulkEdit::Property(..)));
    if structural
        && edits.iter().any(|edit| {
            let o = edit.row();
            observed_packages[o].is_some()
                || (sides.desired_of(o)).is_some_and(|d| desired_packages[d].is_some())
        })
    {
        log_fallback(
            service,
            format_args!("structural edit inside linked package"),
        );
        return Ok(BulkDiffOutcome::Fallback);
    }
    let edit_obs_rows = edits.iter().map(BulkEdit::row).collect::<Vec<_>>();
    let patch = match build(edits) {
        Some(patch) => Some(patch),
        None => {
            bulk_handled_on_extra.clear();
            for o in edit_obs_rows {
                if !left_observed[o] {
                    left_observed[o] = true;
                    if let Some(d) = sides.desired_of(o) {
                        left_desired.push(d);
                    }
                }
            }
            if left_desired.len().max(count(&left_observed)) > MAX_EXTRA_ROWS {
                log_fallback(service, format_args!("hybrid delta rows exceed limit"));
                return Ok(BulkDiffOutcome::Fallback);
            }
            None
        }
    };
    let extra_observed_rows = (0..observed_rows.len())
        .filter(|o| left_observed[*o])
        .collect::<Vec<_>>();
    crate::app::output::log_global(
        4,
        format_args!(
            "[renium] bulk diff hybrid ({service}): bulk_instances={} extra_des={} extra_obs={}",
            patch.as_ref().map_or(0, |patch| patch.instance_count),
            left_desired.len(),
            extra_observed_rows.len(),
        ),
    );
    Ok(BulkDiffOutcome::Hybrid(Box::new(BulkHybridDelta {
        service: service.to_string(),
        patch,
        extra_desired_rows: left_desired,
        extra_observed_rows,
        bulk_handled_on_extra,
        obs_to_des: (0..observed_rows.len())
            .map(|o| sides.desired_of(o))
            .collect(),
        skeletons: Default::default(),
    })))
}

fn with_skeletons(
    mut outcome: BulkDiffOutcome,
    skeletons: impl FnOnce() -> [Arc<SettingsBytecode>; 2],
) -> BulkDiffOutcome {
    if let BulkDiffOutcome::Hybrid(delta) = &mut outcome {
        delta.skeletons = skeletons();
    }
    outcome
}

/// What the two stores hold for one instance under one name: its row in
/// each, and its value in each that holds one.
type Held = (usize, usize, Option<ExtractedValue>, Option<ExtractedValue>);
type Column = (String, Vec<Held>);

fn changed_rows<T: Send>(
    sides: &Sides<'_>,
    apart: &[bool],
    skip_unique_id: bool,
    unit: impl Fn(&[Column]) -> Result<T> + Sync,
) -> Result<Vec<T>> {
    let desired_block: AHashMap<(usize, usize), usize> = (sides.desired.blocks.iter().enumerate())
        .map(|(index, block)| ((block.first, block.count), index))
        .collect();
    let mut aligned = Vec::new();
    let mut pairs = Vec::new();
    for (o_block, block) in sides.observed.blocks.iter().enumerate() {
        let mut rows = block.first..block.first + block.count;
        match desired_block.get(&(block.first, block.count)) {
            Some(&d_block)
                if rows
                    .clone()
                    .all(|o| sides.desired_of(o) == Some(o) && apart.get(o) != Some(&true)) =>
            {
                aligned.push((d_block, o_block));
            }
            _ => pairs.extend(
                rows.by_ref()
                    .filter_map(|o| Some((sides.desired_of(o)?, o))),
            ),
        }
    }
    crate::app::output::log_global(
        5,
        format_args!(
            "[renium] bulk diff layout ({}): identity={} aligned_blocks={} permuted_rows={}",
            sides.service,
            sides.obs_to_des.is_empty(),
            aligned.len(),
            pairs.len()
        ),
    );
    let mut found = aligned
        .par_iter()
        .map(|&blocks| unit(&block_columns(sides, blocks, skip_unique_id)?))
        .collect::<Result<Vec<_>>>()?;
    if !pairs.is_empty() {
        found.extend(
            pairs
                .par_chunks(BLOCK_ROWS)
                .map(|pairs| unit(&pair_columns(sides, pairs, skip_unique_id)?))
                .collect::<Result<Vec<_>>>()?,
        );
    }
    Ok(found)
}

/// The columns that differ between a block and the one at its place, each
/// with the cells either block holds.
fn block_columns(
    sides: &Sides<'_>,
    (d_block, o_block): (usize, usize),
    skip_unique_id: bool,
) -> Result<Vec<Column>> {
    let (d, o) = (
        &sides.desired.blocks[d_block],
        &sides.observed.blocks[o_block],
    );
    if sides.obs_to_des.is_empty()
        && d.frame.digest == o.frame.digest
        && sides.desired.bytes[d.frame.at..d.frame.at + d.frame.len]
            == sides.observed.bytes[o.frame.at..o.frame.at + o.frame.len]
    {
        return Ok(Vec::new());
    }
    let open_d = sides.desired.open_block(d_block)?;
    let open_o = sides.observed.open_block(o_block)?;
    let mut changed = changed_columns(
        (sides.desired, &open_d),
        (sides.observed, &open_o),
        sides.remap(),
        |_, _| false,
    )?;
    if skip_unique_id {
        changed.remove(UNIQUE_ID);
    }
    if changed.is_empty() {
        return Ok(Vec::new());
    }
    let desired = held_columns(
        sides.desired,
        (&open_d, d.count),
        Some(&changed),
        skip_unique_id,
        d.count,
        |_| true,
        None,
    )?;
    let observed = held_columns(
        sides.observed,
        (&open_o, o.count),
        Some(&changed),
        skip_unique_id,
        o.count,
        |_| true,
        sides.remap(),
    )?;
    Ok(merge_columns(
        changed.into_iter().collect(),
        desired,
        observed,
        |row| (d.first + row, o.first + row),
    ))
}

fn merge_columns(
    mut names: Vec<String>,
    mut desired: AHashMap<String, Vec<(usize, ExtractedValue)>>,
    mut observed: AHashMap<String, Vec<(usize, ExtractedValue)>>,
    map_row: impl Fn(usize) -> (usize, usize),
) -> Vec<Column> {
    names.sort_unstable();
    names
        .into_iter()
        .filter_map(|name| {
            let cells = joined(
                desired.remove(&name).unwrap_or_default().into_iter(),
                observed.remove(&name).unwrap_or_default().into_iter(),
            )
            .filter_map(|(pos, d, o)| {
                if let (Some(a), Some(b)) = (&d, &o)
                    && !matches!(a, ExtractedValue::Json(_))
                    && a.same_bits(b)
                {
                    return None;
                }
                let (d_row, o_row) = map_row(pos);
                Some((d_row, o_row, d, o))
            })
            .collect::<Vec<_>>();
            (!cells.is_empty()).then_some((name, cells))
        })
        .collect()
}

/// The values a block holds under the names `changed`, by name and row: as a
/// typed column carries them where the group is of such a kind,
/// as a document holds them otherwise, a pool entry as its marker.
fn held_columns(
    store: &BlockStore<'_>,
    (open, rows): (&OpenBlock, usize),
    changed: Option<&AHashSet<String>>,
    skip_unique_id: bool,
    cap: usize,
    keep: impl Fn(usize) -> bool + Copy + Sync,
    remap: Option<&[Option<usize>]>,
) -> Result<AHashMap<String, Vec<(usize, ExtractedValue)>>> {
    let names = block_property_names(store, open)?;
    let budget = store.budget.not_holding();
    let has_pool = open.pool_entries().next().is_some();
    let key_text = |hash: [u8; 16], key: bool| match key {
        true => store.pool_text(&hash).map(Some),
        false => Ok(None),
    };
    let mut marked: Option<Vec<Cow<'_, str>>> = None;
    let mut out: AHashMap<String, Vec<(usize, ExtractedValue)>> = AHashMap::new();
    let mut groups = BytecodeReader::new(&open.content[open.rest..]);
    for (name, kind, count, body) in read_settings_property_groups(&mut groups, &names, &budget)? {
        if (skip_unique_id && name == UNIQUE_ID) || changed.is_some_and(|set| !set.contains(name)) {
            continue;
        }
        let typed = !matches!(
            name.as_str(),
            UNIQUE_ID | "CurrentCamera" | "Attributes" | "Tags" | "Source" | "LinkedSource"
        );
        if typed && let Some(values) = plain_group(open, (kind, count, body), rows, cap, keep)? {
            if let Some(existing) = out.get_mut(name) {
                existing.extend(values);
            } else {
                out.insert(name.clone(), values);
            }
            continue;
        }
        let cells = out.entry(name.clone()).or_default();
        let marked = marked.get_or_insert_with(|| {
            (open.strings.iter())
                .map(|string| match string {
                    BlockString::Own(text) => Cow::Borrowed(text.as_str()),
                    BlockString::Pool(entry) => Cow::Owned(marker(&store.hashes[*entry])),
                })
                .collect()
        });
        let strings = marked.iter().map(Cow::as_ref).collect::<Vec<_>>();
        let scope = ValueScope::from_borrowed(&strings, store.rows, &budget, None);
        let entries =
            decode_property_group_body_filtered(body, name, kind, count, scope, Some(rows), keep)?;
        for entry in entries {
            let (row, mut value) = match entry {
                DecodedGroupEntry::Property(row, value) => (row, value),
                DecodedGroupEntry::Attributes(_, attributes) if attributes.is_empty() => continue,
                DecodedGroupEntry::Attributes(row, attributes) => (row, Value::Object(attributes)),
            };
            if has_pool {
                unmark_value(&mut value, &key_text)?;
            }
            if let Some(remap) = remap {
                remap_ref_indices_in_value(&mut value, remap);
            }
            cells.push((row, ExtractedValue::Json(value)));
        }
    }
    for cells in out.values_mut() {
        if !cells.is_sorted_by(|before, after| before.0 < after.0) {
            cells.sort_by_key(|(row, _)| *row);
            cells.reverse();
            cells.dedup_by_key(|(row, _)| *row);
            cells.reverse();
        }
    }
    Ok(out)
}

/// The values of a property group as a typed column carries them, by row:
/// none where the group holds a kind or a value no typed column carries.
fn plain_group(
    open: &OpenBlock,
    (kind, count, body): (u8, usize, &[u8]),
    rows: usize,
    cap: usize,
    keep: impl Fn(usize) -> bool,
) -> Result<Option<Vec<(usize, ExtractedValue)>>> {
    if !matches!(kind, 1..=6 | 12 | 15 | 16 | 19 | 20) {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(count.min(cap));
    let mut reader = BytecodeReader::new(body);
    let rotations = decode_cframe_group_header(kind, &mut reader)?;
    let mut row = 0;
    for position in 0..count {
        row = next_group_instance(row, reader.read_len("property instance index")?, position)?;
        anyhow::ensure!(
            row < rows,
            "A value block gives a value to a row it does not hold"
        );
        let want = keep(row);
        let value = match (kind, &rotations) {
            (1 | 2, _) => ExtractedValue::Bool(kind == 2),
            (3, _) => ExtractedValue::Int(unzigzag_i64(reader.read_var_u64()?)),
            (4, _) => match i64::try_from(reader.read_var_u64()?) {
                Ok(value) => ExtractedValue::Int(value),
                Err(_) if !want => continue,
                Err(_) => return Ok(None),
            },
            (5, _) => ExtractedValue::F64(f64::from_le_bytes(reader.read_bytes(8)?.try_into()?)),
            (20, _) => ExtractedValue::F64(floats::<1>(reader.read_bytes(4)?)[0].into()),
            (12, _) => ExtractedValue::Vec3(floats(reader.read_bytes(12)?)),
            (15, _) => ExtractedValue::Color3(floats(reader.read_bytes(12)?)),
            (16, CFrameGroupDecoder::Inline) => {
                ExtractedValue::CFrame(floats(reader.read_bytes(48)?))
            }
            (16, CFrameGroupDecoder::RotationTable(table)) => {
                let position: [f32; 3] = floats(reader.read_bytes(12)?);
                let rotation = table
                    .get(reader.read_len("CFrame rotation index")?)
                    .context("Invalid CFrame rotation index")?;
                ExtractedValue::CFrame(std::array::from_fn(|at| match at {
                    0..3 => position[at],
                    _ => rotation[at - 3] as f32,
                }))
            }
            (6 | 19, _) => {
                let id = reader.read_len("string id")?;
                if !want {
                    continue;
                }
                match open.strings.get(id) {
                    Some(BlockString::Own(text)) if kind == 6 => {
                        ExtractedValue::String(text.clone())
                    }
                    Some(BlockString::Own(text)) => ExtractedValue::EnumItem(text.clone()),
                    _ => return Ok(None),
                }
            }
            _ => return Ok(None),
        };
        if !want {
            continue;
        }
        let finite = match &value {
            ExtractedValue::F64(value) => value.is_finite(),
            ExtractedValue::Vec3(value) | ExtractedValue::Color3(value) => {
                value.iter().all(|part| part.is_finite())
            }
            ExtractedValue::CFrame(value) => value.iter().all(|part| part.is_finite()),
            _ => true,
        };
        if !finite {
            return Ok(None);
        }
        out.push((row, value));
    }
    reader.finish()?;
    Ok(Some(out))
}

pub(super) fn changed_columns(
    (desired, open_d): (&BlockStore<'_>, &OpenBlock),
    (observed, open_o): (&BlockStore<'_>, &OpenBlock),
    remap: Option<&[Option<usize>]>,
    mut also: impl FnMut(&str, u8) -> bool,
) -> Result<AHashSet<String>> {
    type Groups<'a> = AHashMap<&'a str, Vec<(u8, usize, &'a [u8])>>;
    fn groups<'a>(
        store: &BlockStore<'_>,
        open: &'a OpenBlock,
        names: &'a [String],
    ) -> Result<Groups<'a>> {
        let mut reader = BytecodeReader::new(&open.content[open.rest..]);
        let mut by_name = Groups::new();
        for (name, kind, count, body) in
            read_settings_property_groups(&mut reader, names, &store.budget)?
        {
            by_name
                .entry(name.as_str())
                .or_default()
                .push((kind, count, body));
        }
        reader.finish()?;
        Ok(by_name)
    }
    fn key<'a>(store: &BlockStore<'_>, string: &'a BlockString) -> Result<&'a str, [u8; 16]> {
        match string {
            BlockString::Own(text) => Ok(text),
            BlockString::Pool(entry) => Err(store.hashes[*entry]),
        }
    }
    let same_strings = open_d.strings.len() == open_o.strings.len()
        && (open_d.strings.iter().zip(&open_o.strings))
            .all(|(d, o)| key(desired, d) == key(observed, o));
    let known = vec![std::cell::Cell::new(usize::MAX); open_d.strings.len()];
    let same = |kind: u8, d: usize, o: usize| {
        if kind == 17 {
            return remap.map_or(d == o, |remap| remap.get(o) == Some(&Some(d)));
        }
        let Some(known) = known.get(d) else {
            return false;
        };
        let moved = kind == 8
            && remap.is_some()
            && !matches!(&open_d.strings[d], BlockString::Own(key) if key != "instanceIndex");
        let same = !moved
            && (known.get() == o
                || (open_o.strings.get(o))
                    .is_some_and(|other| key(desired, &open_d.strings[d]) == key(observed, other)));
        known.set(if same { o } else { known.get() });
        same
    };
    let same_group = |d: &(u8, usize, &[u8]), o: &(u8, usize, &[u8])| {
        let (by_rows, by_strings) = (
            remap.is_some() && matches!(d.0, 7 | 8 | 17),
            matches!(d.0, 6..=8 | 19 | 22),
        );
        if d.0 == 10 && (remap.is_some() || !same_strings) || (d.0, d.1) != (o.0, o.1) {
            return Ok(false);
        }
        if !by_rows && (same_strings || !by_strings) {
            return Ok(d.2 == o.2);
        }
        let (mut d_reader, mut o_reader) = (BytecodeReader::new(d.2), BytecodeReader::new(o.2));
        let (mut d_target, mut o_target) = (0, 0);
        for _ in 0..d.1 {
            if d_reader.read_len("property instance index")?
                != o_reader.read_len("property instance index")?
            {
                return Ok(false);
            }
            let alike = if d.0 == 17 {
                same(
                    17,
                    decode_resolved_ref_target(&mut d_reader, desired.rows, &mut d_target)?,
                    decode_resolved_ref_target(&mut o_reader, observed.rows, &mut o_target)?,
                )
            } else {
                same_value((&mut d_reader, &mut o_reader), d.0, &same)?
            };
            if !alike {
                return Ok(false);
            }
        }
        anyhow::Ok(true)
    };
    let d_names = block_property_names(desired, open_d)?;
    let o_names = block_property_names(observed, open_o)?;
    let (d, o) = (
        groups(desired, open_d, &d_names)?,
        groups(observed, open_o, &o_names)?,
    );
    let mut changed = AHashSet::new();
    for name in d.keys().chain(o.keys()) {
        let mut same = d.get(name).map(Vec::len) == o.get(name).map(Vec::len);
        for (d, o) in (d.get(name).into_iter().flatten()).zip(o.get(name).into_iter().flatten()) {
            same = same && same_group(d, o)? && !also(name, d.0);
        }
        if !same {
            changed.insert(name.to_string());
        }
    }
    Ok(changed)
}

/// Whether the next value of kind `kind` is the same in both readers, where
/// `same` says whether an id of the first reader's block and one of the
/// second's mean one thing: a text for kind 6, the key of an object for kind
/// 8, a row for kind 17. False also where the two cannot be told alike this
/// way.
fn same_value(
    (d, o): (&mut BytecodeReader<'_>, &mut BytecodeReader<'_>),
    kind: u8,
    same: &impl Fn(u8, usize, usize) -> bool,
) -> Result<bool> {
    let id = |kind: u8, d: &mut BytecodeReader<'_>, o: &mut BytecodeReader<'_>| {
        anyhow::Ok(same(kind, d.read_len("id")?, o.read_len("id")?))
    };
    let fixed = match kind {
        0..=2 => Some(0),
        20 => Some(4),
        5 | 11 | 13 => Some(8),
        12 | 15 => Some(12),
        14 | 18 => Some(16),
        16 => Some(48),
        9 | 21 => {
            let len = d.read_len("numeric array length")?;
            if len != o.read_len("numeric array length")? {
                return Ok(false);
            }
            Some(len * if kind == 9 { 8 } else { 4 })
        }
        _ => None,
    };
    Ok(match (kind, fixed) {
        (_, Some(len)) => d.read_bytes(len)? == o.read_bytes(len)?,
        (3 | 4, _) => d.read_var_u64()? == o.read_var_u64()?,
        (17, _) => id(17, d, o)?,
        (6 | 19, _) => id(6, d, o)?,
        (22, _) => id(6, d, o)? && id(6, d, o)?,
        (7 | 8, _) => {
            let len = d.read_len("collection length")?;
            if len != o.read_len("collection length")? {
                return Ok(false);
            }
            for _ in 0..len {
                if kind == 8 && !id(8, d, o)? {
                    return Ok(false);
                }
                let nested = d.read_u8().context("Missing value kind")?;
                if nested != o.read_u8().context("Missing value kind")?
                    || !same_value((d, o), nested, same)?
                {
                    return Ok(false);
                }
            }
            true
        }
        _ => false,
    })
}

/// The columns of instances that stand at other rows in the two stores.
fn pair_columns(
    sides: &Sides<'_>,
    pairs: &[(usize, usize)],
    skip_unique_id: bool,
) -> Result<Vec<Column>> {
    let read = |store: &BlockStore<'_>,
                rows: Vec<(usize, usize)>,
                remap: Option<&[Option<usize>]>|
     -> Result<AHashMap<String, Vec<(usize, ExtractedValue)>>> {
        let mut by_block: AHashMap<usize, Vec<(usize, usize)>> = AHashMap::new();
        for (row, pos) in rows {
            by_block
                .entry(store.block_of(row))
                .or_default()
                .push((row, pos));
        }
        let mut merged: AHashMap<String, Vec<(usize, ExtractedValue)>> = AHashMap::new();
        for (block, entries) in by_block {
            let meta = &store.blocks[block];
            let open = store.open_block(block)?;
            let cap = entries.len();
            let mut local_to_pos = vec![usize::MAX; meta.count];
            for (row, pos) in entries {
                local_to_pos[row - meta.first] = pos;
            }
            let cols = held_columns(
                store,
                (&open, meta.count),
                None,
                skip_unique_id,
                cap,
                |local| local_to_pos[local] != usize::MAX,
                remap,
            )?;
            for (name, mut cells) in cols {
                for (row, _) in &mut cells {
                    *row = local_to_pos[*row];
                }
                if let Some(dest) = merged.get_mut(&name) {
                    dest.extend(cells);
                } else {
                    merged.insert(name, cells);
                }
            }
        }
        for cells in merged.values_mut() {
            if !cells.is_sorted_by(|a, b| a.0 < b.0) {
                cells.sort_unstable_by_key(|(pos, _)| *pos);
            }
        }
        Ok(merged)
    };
    let desired = read(
        sides.desired,
        pairs
            .iter()
            .enumerate()
            .map(|(pos, &(d, _))| (d, pos))
            .collect(),
        None,
    )?;
    let observed = read(
        sides.observed,
        pairs
            .iter()
            .enumerate()
            .map(|(pos, &(_, o))| (o, pos))
            .collect(),
        sides.remap(),
    )?;
    let names = desired
        .keys()
        .chain(observed.keys())
        .cloned()
        .collect::<AHashSet<_>>()
        .into_iter()
        .collect();
    Ok(merge_columns(names, desired, observed, |pos| pairs[pos]))
}

fn compare(sides: &Sides<'_>, columns: &[Column]) -> Result<Option<Found>> {
    use ExtractedValue::Json;
    let mut cells = Cells::new(sides.database, sides.service);
    let (mut edits, mut left, mut other_ids) = (Vec::new(), Vec::new(), false);
    let mut addresses = BTreeMap::<(usize, usize), [serde_json::Map<String, Value>; 2]>::new();
    for (name, column) in columns {
        for (d_row, o_row, desired, observed) in column {
            let (d_row, o_row) = (*d_row, *o_row);
            let instance = &sides.desired_rows[d_row];
            let class = instance.class_name.as_str();
            if class == "PackageLink" || !sides.gives_value(d_row, name) {
                continue;
            }
            if crate::rbx::encode::other_content_uri_name(class, name).is_some() {
                let held = addresses.entry((d_row, o_row)).or_default();
                for (held, value) in held.iter_mut().zip([desired, observed]) {
                    if let Some(value) = value {
                        held.insert(name.clone(), value.as_json().into_owned());
                    }
                }
                continue;
            }
            let cell = if matches!(desired, Some(Json(_))) || matches!(observed, Some(Json(_))) {
                let d = desired.as_ref().map(ExtractedValue::as_json);
                let o = observed.as_ref().map(ExtractedValue::as_json);
                let (d, o) = (d.as_deref(), o.as_deref());
                let extra_if = |extra: bool| if extra { Cell::Extra } else { Cell::Same };
                match name.as_str() {
                    UNIQUE_ID if sides.is_twin.get(d_row) == Some(&true) && d != o => {
                        log_fallback(
                            sides.service,
                            format_args!("UniqueId differs on a same-named sibling, row {d_row}"),
                        );
                        return Ok(None);
                    }
                    UNIQUE_ID => {
                        other_ids |= d != o;
                        Cell::Same
                    }
                    "Attributes" if [d, o].into_iter().flatten().all(Value::is_object) => {
                        let mut given = Vec::new();
                        let Some(extra) = attribute_edits(
                            (instance, sides.service, o_row),
                            d.and_then(Value::as_object),
                            o.and_then(Value::as_object),
                            &mut given,
                        ) else {
                            return Ok(None);
                        };
                        given.retain(|edit| match edit {
                            BulkEdit::Attribute(_, name, _) => sides.gives_attribute(d_row, name),
                            _ => true,
                        });
                        edits.append(&mut given);
                        extra_if(extra)
                    }
                    "CurrentCamera" if sides.service == "Workspace" && d_row == 0 => {
                        extra_if(d != o && d.is_some() && o.is_some())
                    }
                    "Tags" => extra_if(tag_edits(class, o_row, d, o, &mut edits)),
                    _ => cells.cell(class, name, d, o),
                }
            } else {
                cells.plain(class, name, desired.as_ref(), observed.as_ref())
            };
            match cell {
                Cell::Same => {}
                Cell::Extra => left.push((d_row, o_row)),
                Cell::Write(value) => edits.push(BulkEdit::Property(o_row, name.clone(), value)),
            }
        }
    }
    for ((d_row, o_row), held) in addresses {
        let class = sides.desired_rows[d_row].class_name.as_str();
        let [d, o] = held.map(|properties| under_one_name(class, properties));
        let names = crate::rbx::encode::modern_content_uri_alias(class);
        for name in names
            .into_iter()
            .flat_map(|(modern, legacy)| [modern, legacy])
        {
            match cells.cell(class, name, d.get(name), o.get(name)) {
                Cell::Same => {}
                Cell::Extra => left.push((d_row, o_row)),
                Cell::Write(value) => edits.push(BulkEdit::Property(o_row, name.into(), value)),
            }
        }
    }
    Ok(Some((edits, left, other_ids)))
}

/// What a row holds for a content address, under the name a document gives it.
fn under_one_name(
    class: &str,
    properties: serde_json::Map<String, Value>,
) -> serde_json::Map<String, Value> {
    let mut row = SettingsBytecodeInstance::new(String::new(), String::new(), class.into(), None);
    row.properties = properties;
    let _ = crate::settings::equivalence::canonicalize_content_uri_alias(&mut row);
    row.properties
}

/// Whether a value names an instance otherwise than by its row.
fn unsettled(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(unsettled),
        Value::Object(object) => {
            object.contains_key("settingsId")
                || object.get("_type").and_then(Value::as_str) == Some("Ref")
                    && !object.contains_key("instanceIndex")
                || object.values().any(unsettled)
        }
        _ => false,
    }
}

/// How paired instances of two stores differ, by the rows of the observed.
#[derive(Default)]
pub(crate) struct Unlike {
    /// Those that may hold another value under a name the desired hold.
    pub(crate) rows: Vec<usize>,
    /// The names only the observed hold, each with the rows that do.
    pub(crate) more: Vec<(String, Vec<usize>)>,
    /// The names only the desired hold, each with the rows that lack them.
    pub(crate) less: Vec<(String, Vec<usize>)>,
}

/// How the instances that `obs_to_des` pairs differ, of those `wanted` does
/// not take only which may name another instance.
pub(crate) fn unlike_pairs(
    (desired, observed): (&BlockStore<'_>, &BlockStore<'_>),
    (desired_rows, observed_rows): (&[SettingsBytecodeInstance], &[SettingsBytecodeInstance]),
    obs_to_des: &[Option<usize>],
    wanted: &[bool],
) -> Result<Unlike> {
    let sides = Sides {
        desired,
        observed,
        desired_rows,
        observed_rows,
        obs_to_des,
        is_twin: &[],
        edited: None,
        database: rbx_reflection_database::get()?,
        service: "",
    };
    let names_one = |value: &Option<ExtractedValue>| match value {
        Some(ExtractedValue::Json(value)) => {
            !crate::settings::bytecode::positions_named(std::iter::once(value)).is_empty()
                || unsettled(value)
        }
        _ => false,
    };
    let apart = |name: &str, (row, d, o): (usize, &Option<_>, &Option<_>)| {
        let json = |value: &Option<ExtractedValue>, is: fn(&Value) -> bool| match value {
            Some(ExtractedValue::Json(value)) => is(value),
            _ => false,
        };
        if let (Some(held), Some(other)) = (d, o)
            && ExtractedValue::same_bits(held, other)
        {
            return json(d, unsettled);
        }
        let read = |value: &Value| holds_marker(value) || unsettled(value);
        if json(d, read) || json(o, read) {
            return true;
        }
        let class = observed_rows[row].class_name.as_str();
        let [d, o] = [d, o].map(|value| value.as_ref().map(ExtractedValue::as_json));
        matches!(name, "Attributes" | "Tags")
            || class == "Terrain"
            || !reconciliation_property_values_equal(class, name, d.as_deref(), o.as_deref())
    };
    let left_out = |name: &str, (row, d, o): (usize, &Option<_>, &Option<_>)| {
        wanted[row]
            && name != "Attributes"
            && o.is_none()
            && !names_one(d)
            && crate::rbx::encode::other_content_uri_name(&observed_rows[row].class_name, name)
                .is_none()
    };
    let units = changed_rows(&sides, &[], true, |columns| {
        let mut unlike = Unlike::default();
        for (name, cells) in columns {
            let (mut more, mut less) = (Vec::new(), Vec::new());
            for (_, row, d, o) in cells {
                if !wanted[*row] && !names_one(d) && !names_one(o) {
                    continue;
                }
                if d.is_none() && wanted[*row] && name != "Attributes" {
                    more.push(*row);
                } else if apart(name, (*row, d, o)) {
                    match left_out(name, (*row, d, o)) {
                        true => less.push(*row),
                        false => unlike.rows.push(*row),
                    }
                }
            }
            for (rows, all) in [(more, &mut unlike.more), (less, &mut unlike.less)] {
                if !rows.is_empty() {
                    all.push((name.clone(), rows));
                }
            }
        }
        Ok(unlike)
    })?;
    let mut unlike = Unlike::default();
    for unit in units {
        unlike.rows.extend(unit.rows);
        unlike.more.extend(unit.more);
        unlike.less.extend(unit.less);
    }
    unlike.rows.sort_unstable();
    unlike.rows.dedup();
    Ok(unlike)
}

/// The instances that `obs_to_des` pairs, or those at one place where it is
/// empty, that hold another value: their rows in both stores, each pair with
/// the names of those values.
pub(crate) fn rows_unlike(
    (desired, observed): (&BlockStore<'_>, &BlockStore<'_>),
    obs_to_des: &[Option<usize>],
) -> Result<BTreeMap<(usize, usize), BTreeSet<String>>> {
    let sides = Sides {
        desired,
        observed,
        desired_rows: &[],
        observed_rows: &[],
        obs_to_des,
        is_twin: &[],
        edited: None,
        database: rbx_reflection_database::get()?,
        service: "",
    };
    let settled = |value: &ExtractedValue| match value {
        ExtractedValue::Json(value) => !unsettled(value),
        _ => true,
    };
    let units = changed_rows(&sides, &[], false, |columns| {
        let cells = (columns.iter()).flat_map(|(name, cells)| cells.iter().map(move |c| (name, c)));
        let apart = cells.filter(|(_, (_, _, d, o))| {
            !matches!((d, o), (Some(d), Some(o)) if settled(d) && d.same_bits(o))
        });
        Ok(apart
            .map(|(name, (d_row, o_row, ..))| ((*d_row, *o_row), name.clone()))
            .collect::<Vec<_>>())
    })?;
    let mut unlike = BTreeMap::<_, BTreeSet<_>>::new();
    for (rows, name) in units.into_iter().flatten() {
        unlike.entry(rows).or_default().insert(name);
    }
    Ok(unlike)
}

pub(crate) fn matching_rows_by_column_hash_stores(
    (desired, observed): (&BlockStore<'_>, &BlockStore<'_>),
    (desired_rows, observed_rows): (&[SettingsBytecodeInstance], &[SettingsBytecodeInstance]),
    (places, origins, _by_order): (&[usize], &[usize], &[bool]),
    protected: Option<usize>,
    pending_rows: &[usize],
) -> Result<Option<Vec<bool>>> {
    let count = desired.rows;
    if count == 0 || count != observed.rows || count != desired_rows.len() {
        return Ok(None);
    }
    let obs_to_des = if places.iter().enumerate().all(|(d, o)| d == *o) {
        Vec::new()
    } else {
        origins.iter().map(|d| Some(*d)).collect()
    };
    let sides = Sides {
        desired,
        observed,
        desired_rows,
        observed_rows,
        obs_to_des: &obs_to_des,
        is_twin: &[],
        edited: None,
        database: rbx_reflection_database::get()?,
        service: "",
    };
    let unequal = changed_rows(&sides, &[], true, |columns| {
        let mut rows = Vec::new();
        let mut absent_cache: AHashMap<(&str, &str), Option<Option<ExtractedValue>>> =
            AHashMap::new();
        for (name, cells) in columns {
            let is_special = matches!(name.as_str(), "Attributes" | "Tags");
            for (d_row, _, d, o) in cells {
                let differs = match (d, o) {
                    (Some(a), Some(b)) if a.same_bits(b) => match a {
                        ExtractedValue::Json(v) if name == "Attributes" => {
                            v.as_object().is_some_and(|h| h.values().any(unsettled))
                        }
                        ExtractedValue::Json(v) => unsettled(v),
                        _ => false,
                    },
                    _ if is_special => true,
                    _ => {
                        let class = desired_rows[*d_row].class_name.as_str();
                        let flagged = |v: &Option<ExtractedValue>| matches!(v, Some(ExtractedValue::Json(j)) if holds_marker(j) || unsettled(j));
                        if class == "Terrain" || flagged(d) || flagged(o) {
                            true
                        } else if let (None, Some(o_val)) = (d, o)
                            && match absent_cache.entry((class, name.as_str())).or_insert_with(
                                || {
                                    if let Some(def) =
                                        reflection_default_json(sides.database, class, name)
                                        && reconciliation_property_values_equal(
                                            class,
                                            name,
                                            None,
                                            Some(&def),
                                        )
                                    {
                                        Some(Some(ExtractedValue::from_json(def)))
                                    } else if crate::settings::equivalence::reconciliation_property_is_unknown_when_absent(
                                        Some(sides.database),
                                        class,
                                        name,
                                    ) {
                                        None
                                    } else {
                                        Some(None)
                                    }
                                },
                            ) {
                                None => true,
                                Some(Some(def)) => {
                                    !matches!(o_val, ExtractedValue::Json(_))
                                        && o_val.same_bits(def)
                                }
                                Some(None) => false,
                            }
                        {
                            false
                        } else {
                            let (d_j, o_j) = (
                                d.as_ref().map(ExtractedValue::as_json),
                                o.as_ref().map(ExtractedValue::as_json),
                            );
                            !reconciliation_property_values_equal(
                                class,
                                name,
                                d_j.as_deref(),
                                o_j.as_deref(),
                            )
                        }
                    }
                };
                if differs {
                    rows.push(*d_row);
                }
            }
        }
        Ok(rows)
    })?;
    let mut matched = (0..count)
        .map(|d| {
            let (d_row, o_row) = (&desired_rows[d], &observed_rows[places[d]]);
            d_row.parent_index.is_some()
                && protected != Some(places[d])
                && d_row.name == o_row.name
                && d_row.class_name == o_row.class_name
                && d_row.parent_index == o_row.parent_index.map(|parent| origins[parent])
        })
        .collect::<Vec<_>>();
    for row in (unequal.into_iter().flatten()).chain(pending_rows.iter().copied()) {
        if let Some(matched) = matched.get_mut(row) {
            *matched = false;
        }
    }
    Ok(matched.contains(&true).then_some(matched))
}

fn is_engine_managed_attribute(name: &str) -> bool {
    name.starts_with("RBX_")
}

enum Cell {
    Same,
    Extra,
    Write(ExtractedValue),
}

enum Absent {
    Unknown,
    Unresolved,
    Default(Value, ExtractedValue),
}

struct Cells<'d, 'k> {
    database: &'d ReflectionDatabase<'d>,
    service: &'k str,
    kinds: AHashMap<(&'k str, &'k str), (Option<RbxVariantType>, bool)>,
    absent: AHashMap<(&'k str, &'k str), Absent>,
    eligible: AHashMap<(&'k str, &'k str), bool>,
}

impl<'d, 'k> Cells<'d, 'k> {
    fn new(database: &'d ReflectionDatabase<'d>, service: &'k str) -> Self {
        Self {
            database,
            service,
            kinds: AHashMap::new(),
            absent: AHashMap::new(),
            eligible: AHashMap::new(),
        }
    }

    fn cell(
        &mut self,
        class: &'k str,
        prop: &'k str,
        d: Option<&Value>,
        o: Option<&Value>,
    ) -> Cell {
        if d == o || reconciliation_property_is_derived(prop) {
            return Cell::Same;
        }
        if d.is_some_and(holds_marker) || o.is_some_and(holds_marker) {
            return Cell::Extra;
        }
        if reconciliation_property_values_equal(class, prop, d, o) || class == "PackageLink" {
            return Cell::Same;
        }
        let target = match d {
            Some(d) => is_bulk_plain_value_eligible(d).then(|| d.clone()),
            None => match self.absent(class, prop) {
                Absent::Unknown => return Cell::Same,
                Absent::Unresolved => None,
                Absent::Default(default, _) => {
                    if reconciliation_property_values_equal(class, prop, Some(default), o) {
                        return Cell::Same;
                    }
                    Some(default.clone())
                }
            },
        };
        self.write(class, prop, target.map(ExtractedValue::from_json))
    }

    /// `cell` of two plain values, compared as the values they are.
    fn plain(
        &mut self,
        class: &'k str,
        prop: &'k str,
        d: Option<&ExtractedValue>,
        o: Option<&ExtractedValue>,
    ) -> Cell {
        if reconciliation_property_is_derived(prop) || class == "PackageLink" {
            return Cell::Same;
        }
        let database = self.database;
        let (kind, byte_color) = *self.kinds.entry((class, prop)).or_insert_with(|| {
            match crate::rbx::encode::rbx_model_property_descriptor(database, class, prop)
                .map(|descriptor| &descriptor.data_type)
            {
                Some(RbxDataType::Value(kind)) => {
                    (Some(*kind), *kind == RbxVariantType::Color3uint8)
                }
                _ => (None, false),
            }
        });
        let same = |a: &ExtractedValue, b: &ExtractedValue| a.matches(b, kind, byte_color);
        if let (Some(d), Some(o)) = (d, o) {
            let json = || {
                let (d, o) = (d.clone().into_json(), o.clone().into_json());
                reconciliation_property_values_equal(class, prop, Some(&d), Some(&o))
            };
            if same(d, o).unwrap_or_else(json) {
                return Cell::Same;
            }
        }
        let target = match (d, self.absent(class, prop)) {
            (Some(d), Absent::Default(_, default))
                if o.is_none() && same(d, default) == Some(true) =>
            {
                return Cell::Same;
            }
            (Some(d), _) => Some(d.clone()),
            (None, Absent::Unknown) => return Cell::Same,
            (None, Absent::Unresolved) => None,
            (None, Absent::Default(_, default)) => {
                if o.is_none_or(|o| same(default, o) == Some(true)) {
                    return Cell::Same;
                }
                Some(default.clone())
            }
        };
        self.write(class, prop, target)
    }

    fn write(&mut self, class: &'k str, prop: &'k str, target: Option<ExtractedValue>) -> Cell {
        let (database, service) = (self.database, self.service);
        let eligible = *self.eligible.entry((class, prop)).or_insert_with(|| {
            is_bulk_plain_property_class_eligible(database, service, class, prop)
        });
        match target {
            Some(target) if class != "Camera" && eligible => Cell::Write(target),
            _ => Cell::Extra,
        }
    }

    fn absent(&mut self, class: &'k str, prop: &'k str) -> &Absent {
        let database = self.database;
        self.absent.entry((class, prop)).or_insert_with(|| {
            if crate::settings::equivalence::reconciliation_property_is_unknown_when_absent(
                Some(database),
                class,
                prop,
            ) {
                return Absent::Unknown;
            }
            match reflection_default_json(database, class, prop) {
                Some(default)
                    if reconciliation_property_values_equal(class, prop, None, Some(&default)) =>
                {
                    let plain = ExtractedValue::from_json(default.clone());
                    Absent::Default(default, plain)
                }
                _ => Absent::Unresolved,
            }
        })
    }
}

fn joined<K: Ord + Copy, T>(
    d: impl Iterator<Item = (K, T)>,
    o: impl Iterator<Item = (K, T)>,
) -> impl Iterator<Item = (K, Option<T>, Option<T>)> {
    use std::cmp::Ordering::{Greater, Less};
    let (mut d, mut o) = (d.peekable(), o.peekable());
    std::iter::from_fn(move || {
        let order = match (d.peek(), o.peek()) {
            (None, None) => return None,
            (Some(_), None) => Less,
            (None, Some(_)) => Greater,
            (Some(d), Some(o)) => d.0.cmp(&o.0),
        };
        let d = if order == Greater { None } else { d.next() };
        let o = if order == Less { None } else { o.next() };
        let key = d.as_ref().or(o.as_ref())?.0;
        Some((key, d.map(|(_, value)| value), o.map(|(_, value)| value)))
    })
}

fn is_bulk_attribute_value_eligible(value: &Value) -> bool {
    !holds_marker(value) && is_bulk_plain_value_eligible(value)
}

fn attribute_edits(
    (instance, service, edit_row): (&SettingsBytecodeInstance, &str, usize),
    d_map: Option<&serde_json::Map<String, Value>>,
    o_map: Option<&serde_json::Map<String, Value>>,
    edits: &mut Vec<BulkEdit>,
) -> Option<bool> {
    if d_map == o_map || instance.class_name == "PackageLink" {
        return Some(false);
    }
    if instance.name == "__Renium_SessionLock" {
        log_fallback(service, format_args!("session lock attribute"));
        return None;
    }
    Some(
        instance.class_name == "Camera"
            || !append_attribute_map_diffs(edit_row, d_map, o_map, edits),
    )
}

fn append_attribute_map_diffs(
    global_row: usize,
    d_map: Option<&serde_json::Map<String, Value>>,
    o_map: Option<&serde_json::Map<String, Value>>,
    edits: &mut Vec<BulkEdit>,
) -> bool {
    if let Some(dm) = d_map {
        for (key, dv) in dm {
            if is_engine_managed_attribute(key) {
                continue;
            }
            let ov = o_map.and_then(|om| om.get(key));
            if ov == Some(dv) {
                continue;
            }
            if !is_bulk_attribute_value_eligible(dv) {
                return false;
            }
            edits.push(BulkEdit::Attribute(
                global_row,
                key.clone(),
                Some(dv.clone()),
            ));
        }
    }
    if let Some(om) = o_map {
        for (key, ov) in om {
            if is_engine_managed_attribute(key) {
                continue;
            }
            if d_map.is_none_or(|dm| !dm.contains_key(key)) {
                if holds_marker(ov) {
                    return false;
                }
                edits.push(BulkEdit::Attribute(global_row, key.clone(), None));
            }
        }
    }
    true
}

fn extract_tag_slice(value: Option<&Value>) -> Option<Vec<&str>> {
    let Some(val) = value else {
        return Some(Vec::new());
    };
    let arr = val.as_array()?;
    let mut tags = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str()?;
        if holds_marker(item) || s.is_empty() {
            return None;
        }
        tags.push(s);
    }
    tags.sort_unstable();
    tags.dedup();
    Some(tags)
}

fn append_tag_diffs(
    global_row: usize,
    d_val: Option<&Value>,
    o_val: Option<&Value>,
    edits: &mut Vec<BulkEdit>,
) -> bool {
    let (Some(d_tags), Some(o_tags)) = (extract_tag_slice(d_val), extract_tag_slice(o_val)) else {
        return false;
    };
    if d_tags == o_tags {
        return true;
    }
    let (mut di, mut oi) = (0_usize, 0_usize);
    while di < d_tags.len() || oi < o_tags.len() {
        if di < d_tags.len() && (oi >= o_tags.len() || d_tags[di] < o_tags[oi]) {
            edits.push(BulkEdit::Tag(global_row, d_tags[di].to_string(), true));
            di += 1;
        } else if oi < o_tags.len() && (di >= d_tags.len() || o_tags[oi] < d_tags[di]) {
            edits.push(BulkEdit::Tag(global_row, o_tags[oi].to_string(), false));
            oi += 1;
        } else {
            di += 1;
            oi += 1;
        }
    }
    true
}

fn tag_edits(
    class_name: &str,
    edit_row: usize,
    d_val: Option<&Value>,
    o_val: Option<&Value>,
    edits: &mut Vec<BulkEdit>,
) -> bool {
    d_val != o_val
        && class_name != "PackageLink"
        && (class_name == "Camera" || !append_tag_diffs(edit_row, d_val, o_val, edits))
}

fn build_bulk_package_target(
    desired_rows: &[SettingsBytecodeInstance],
    sibling_ordinals: &[u32],
    service: &str,
    pkg_root: usize,
) -> Option<BulkPackageTarget> {
    if pkg_root == 0 || pkg_root >= desired_rows.len() {
        return None;
    }
    let mut chain = Vec::new();
    let mut cursor = Some(pkg_root);
    while let Some(idx) = cursor {
        if idx == 0 {
            break;
        }
        chain.push(idx);
        cursor = desired_rows[idx].parent_index;
    }
    if chain.is_empty() {
        return None;
    }
    let mut path_segments = Vec::with_capacity(chain.len() + 1);
    let mut path_ordinals = Vec::with_capacity(chain.len() + 1);
    path_segments.push(service.to_string());
    path_ordinals.push(1);
    for &idx in chain.iter().rev() {
        path_segments.push(desired_rows[idx].name.clone());
        path_ordinals.push(sibling_ordinals[idx] as usize);
    }
    Some(BulkPackageTarget {
        path_segments,
        path_ordinals,
    })
}

fn build_bulk_property_patch_with_rows<'a>(
    desired_rows: &'a [SettingsBytecodeInstance],
    sibling_ordinals: &[u32],
    package_root_of: &[Option<usize>],
    all_edits: Vec<BulkEdit>,
    database: &'a ReflectionDatabase<'_>,
    service: &str,
) -> Option<(EditorBulkPropertyPatch, Vec<usize>)> {
    let row_count = desired_rows.len();
    let mut needed = vec![false; row_count];
    let mut touched_seen = vec![false; row_count];
    let mut touched_package_roots = BTreeSet::new();
    let mut instance_count = 0_usize;
    for edit in &all_edits {
        let row = edit.row();
        if !touched_seen[row] {
            touched_seen[row] = true;
            instance_count += 1;
            if let Some(pkg_root) = package_root_of[row] {
                if pkg_root == 0 {
                    return None;
                }
                touched_package_roots.insert(pkg_root);
            }
            let mut cursor = Some(row);
            while let Some(idx) = cursor {
                if idx == 0 || needed[idx] {
                    break;
                }
                needed[idx] = true;
                cursor = desired_rows[idx].parent_index;
            }
        }
    }
    if instance_count == 0 {
        return None;
    }
    let mut package_targets = Vec::with_capacity(touched_package_roots.len());
    for pkg_root in touched_package_roots {
        package_targets.push(build_bulk_package_target(
            desired_rows,
            sibling_ordinals,
            service,
            pkg_root,
        )?);
    }

    let mut child_counts = vec![0_u32; row_count];
    let mut needed_count = 0_usize;
    for idx in 1..row_count {
        if needed[idx] {
            needed_count += 1;
            let parent = desired_rows[idx].parent_index.unwrap_or(0);
            child_counts[parent] += 1;
        }
    }
    let mut child_offsets = vec![0_usize; row_count + 1];
    for idx in 0..row_count {
        child_offsets[idx + 1] = child_offsets[idx] + child_counts[idx] as usize;
    }
    let mut flat_children = vec![0_usize; needed_count];
    let mut write_pos = child_offsets[..row_count].to_vec();
    for idx in 1..row_count {
        if needed[idx] {
            let parent = desired_rows[idx].parent_index.unwrap_or(0);
            let slot = write_pos[parent];
            flat_children[slot] = idx;
            write_pos[parent] = slot + 1;
        }
    }

    let mut strings: Vec<String> = Vec::new();
    let mut string_ids: AHashMap<&'a str, u32> = AHashMap::new();
    let mut intern = |text: &'a str| -> u32 {
        if let Some(&id) = string_ids.get(text) {
            id
        } else {
            let id = strings.len() as u32;
            strings.push(text.to_string());
            string_ids.insert(text, id);
            id
        }
    };

    let mut row_to_node = vec![0_u32; row_count];
    let mut node_to_row = Vec::with_capacity(needed_count);
    let mut nodes: Vec<BulkTreeNode> = Vec::with_capacity(needed_count);
    let mut queue = std::collections::VecDeque::with_capacity(needed_count);
    for &child in &flat_children[child_offsets[0]..child_offsets[1]] {
        queue.push_back((child, 0_u32));
    }
    while let Some((row_idx, parent_node)) = queue.pop_front() {
        let node_id = (nodes.len() + 1) as u32;
        row_to_node[row_idx] = node_id;
        node_to_row.push(row_idx);
        let row = &desired_rows[row_idx];
        let name_idx = intern(row.name.as_str());
        let class_idx = intern(row.class_name.as_str());
        nodes.push(BulkTreeNode {
            parent: parent_node,
            ordinal: sibling_ordinals[row_idx],
            name_idx,
            class_idx,
        });
        for &kid in &flat_children[child_offsets[row_idx]..child_offsets[row_idx + 1]] {
            queue.push_back((kid, node_id));
        }
    }
    if nodes.len() != needed_count {
        return None;
    }

    let field_count = all_edits.len();
    let mut by_property: BTreeMap<String, Vec<(u32, &'a str, ExtractedValue)>> = BTreeMap::new();
    let mut by_attribute: BTreeMap<String, Vec<(u32, Value)>> = BTreeMap::new();
    let mut attr_replaces: Vec<(u32, Value)> = Vec::new();
    let mut by_tag: BTreeMap<String, Vec<(u32, u8)>> = BTreeMap::new();
    for edit in all_edits {
        let global_row = edit.row();
        let node_id = row_to_node[global_row];
        if global_row != 0 && node_id == 0 {
            return None;
        }
        match edit {
            BulkEdit::Property(_, prop_name, value) => {
                by_property.entry(prop_name).or_default().push((
                    node_id,
                    desired_rows[global_row].class_name.as_str(),
                    value,
                ));
            }
            BulkEdit::Attribute(_, attr_name, value) => {
                by_attribute.entry(attr_name).or_default().push((
                    node_id,
                    value.unwrap_or_else(|| json!({"_type": "AttributeDelete"})),
                ));
            }
            BulkEdit::AttributesReplace(_, map) => {
                attr_replaces.push((node_id, Value::Object(map)));
            }
            BulkEdit::Tag(_, tag_name, has_tag) => {
                by_tag
                    .entry(tag_name)
                    .or_default()
                    .push((node_id, u8::from(has_tag)));
            }
        }
    }

    let mut columns = Vec::with_capacity(by_property.len() + by_attribute.len() + by_tag.len() + 1);
    for (property_name, mut entries) in by_property {
        entries.sort_unstable_by_key(|(node_id, _, _)| *node_id);
        encode_extracted_columns(database, property_name, entries, &mut columns);
    }
    for (attr_name, mut entries) in by_attribute {
        entries.sort_unstable_by_key(|(node_id, _)| *node_id);
        let (rows, vals): (Vec<u32>, Vec<Value>) = entries.into_iter().unzip();
        columns.push(build_indexed_column(
            BulkColumnKind::Attribute,
            attr_name,
            rows,
            vals,
        ));
    }
    if !attr_replaces.is_empty() {
        attr_replaces.sort_unstable_by_key(|(node_id, _)| *node_id);
        let (rows, vals): (Vec<u32>, Vec<Value>) = attr_replaces.into_iter().unzip();
        columns.push(build_indexed_column(
            BulkColumnKind::AttributesReplace,
            "@attributes".to_string(),
            rows,
            vals,
        ));
    }
    for (tag_name, mut entries) in by_tag {
        entries.sort_unstable_by_key(|(node_id, _)| *node_id);
        let (rows, vals): (Vec<u32>, Vec<u8>) = entries.into_iter().unzip();
        let first = vals[0];
        let values = if vals.iter().all(|&v| v == first) {
            BulkPropertyValues::BoolConst(first != 0)
        } else {
            BulkPropertyValues::Bool(vals)
        };
        columns.push(BulkPropertyColumn {
            kind: BulkColumnKind::Tag,
            property_name: tag_name,
            rows,
            values,
        });
    }
    columns.sort_by_key(|col| match (col.kind, col.property_name.as_str()) {
        (BulkColumnKind::AssertModelScale | BulkColumnKind::AssertModelPivot, _) => {
            (0_u8, col.property_name.clone())
        }
        (BulkColumnKind::Property, "Anchored") => (1_u8, col.property_name.clone()),
        (BulkColumnKind::Property, "Size") => (2_u8, col.property_name.clone()),
        (BulkColumnKind::Property, "CFrame") => (3_u8, col.property_name.clone()),
        (BulkColumnKind::Property, name) => {
            let rank = changed_along(name).map_or(5_u8, |_| 4);
            (rank, col.property_name.clone())
        }
        (BulkColumnKind::Attribute | BulkColumnKind::AttributesReplace, _) => {
            (6_u8, col.property_name.clone())
        }
        (BulkColumnKind::Tag, _) => (7_u8, col.property_name.clone()),
    });

    Some((
        EditorBulkPropertyPatch {
            service: service.to_string(),
            strings,
            nodes,
            columns,
            field_count,
            instance_count,
            expected_terrain_digest: None,
            return_old_values: false,
            package_targets,
            other_ids: false,
        },
        node_to_row,
    ))
}

pub(super) fn block_property_names<'a>(
    store: &'a BlockStore<'_>,
    open: &'a OpenBlock,
) -> Result<Vec<String>> {
    let pooled = open
        .properties
        .iter()
        .filter_map(|id| match open.strings[*id] {
            BlockString::Pool(entry) => Some(entry),
            BlockString::Own(_) => None,
        });
    let read = store.pool_read(pooled)?;
    open.properties
        .iter()
        .map(|id| match &open.strings[*id] {
            BlockString::Own(text) => Ok(text.clone()),
            BlockString::Pool(entry) => Ok(store.entry(&read, *entry)?.to_string()),
        })
        .collect()
}

/// The values that go ahead of the one each can change (`BESIDE` in the plugin's
/// BridgeFollowers).
const LEADING: [(&str, &str); 23] = [
    ("AcousticSimulationEnabled", "SimulationFidelity"),
    ("BinType", "TextureContent"),
    ("LimitEnabled", "LimitsEnabled"),
    ("LimitsEnabled", "LimitEnabled"),
    ("MaxHealth", "Health"),
    ("MaxValue", "Value"),
    ("MeshContent", "MeshType"),
    ("MeshId", "MeshType"),
    ("MinValue", "Value"),
    ("OverlayTextureContent", "OverlayTextureId"),
    ("OverlayTextureId", "OverlayTextureContent"),
    ("PressedThreshold", "ReleasedThreshold"),
    ("PrimaryAxisOnly", "AlignType"),
    ("PrimaryTangentAxis", "SecondaryTangentAxis"),
    ("SimulationFidelity", "AcousticSimulationEnabled"),
    ("Steer", "SteerFloat"),
    ("SteerFloat", "Steer"),
    ("TextureContent", "MeshType"),
    ("TextureId", "MeshType"),
    ("Throttle", "ThrottleFloat"),
    ("ThrottleFloat", "Throttle"),
    ("VRTiltAndRollEnabled", "CFrame"),
    ("VelocityConstraintMode", "ForceLimitMode"),
];

/// The value that one of that `name` can change along with it, of the classes
/// that have both.
pub(crate) fn changed_along(name: &str) -> Option<&'static str> {
    let row = LEADING
        .binary_search_by_key(&name, |(lead, _)| *lead)
        .ok()?;
    Some(LEADING[row].1)
}

fn is_bulk_plain_property_class_eligible(
    database: &ReflectionDatabase<'_>,
    service: &str,
    class_name: &str,
    property_name: &str,
) -> bool {
    if matches!(
        property_name,
        "Name"
            | "Parent"
            | "ClassName"
            | "Archivable"
            | "Attributes"
            | "Tags"
            | "Source"
            | "LinkedSource"
            | "UniqueId"
            | "CurrentCamera"
            | "ScriptGuid"
            | "SourceAssetId"
            | "WorldPivot"
            | "WorldPivotData"
            | "Origin"
            | "PivotOffset"
            | "TextScaled"
            | "TextWrapped"
            | "BrickColor"
            | "Color3uint8"
            | "Disabled"
            | "ScreenInsets"
            | "IgnoreGuiInset"
            | "Use2022Materials"
            | "LightingStyle"
            | "PrioritizeLightingQuality"
            | "SmoothGrid"
            | "PhysicsGrid"
            | "CollisionGroupData"
            | "MaterialColors"
            | "MeshId"
            | "MeshContent"
            | "MeshSize"
            | "CollisionFidelity"
            | "RenderFidelity"
            | "FluidFidelity"
            | "Font"
            | "FontFace"
    ) {
        return false;
    }
    if matches!(property_name, "Position" | "Orientation" | "Rotation")
        && (crate::rbx::decode::rbx_reflection_class_is_a(database, class_name, "BasePart")
            || crate::rbx::decode::rbx_reflection_class_is_a(database, class_name, "Attachment"))
    {
        return false;
    }
    if property_name == "Enabled"
        && crate::rbx::decode::rbx_reflection_class_is_a(database, class_name, "BaseScript")
    {
        return false;
    }
    if property_name == "CFrame"
        && !crate::rbx::decode::rbx_reflection_class_is_a(database, class_name, "BasePart")
        && !crate::rbx::decode::rbx_reflection_class_is_a(database, class_name, "Attachment")
        && !crate::rbx::decode::rbx_reflection_class_is_a(database, class_name, "Bone")
    {
        return false;
    }
    if crate::editor::native_roots::is_property(class_name, property_name)
        || crate::editor::native_geometry::is_mesh_geometry_property(class_name, property_name)
        || crate::editor::review::is_engine_managed_editor_property(
            class_name,
            property_name,
            database,
        )
    {
        return false;
    }
    if crate::editor::review::is_externally_managed_editor_property(
        service,
        class_name,
        &[service.to_string()],
        property_name,
    ) {
        return false;
    }

    let Some(descriptor) =
        crate::rbx::encode::rbx_property_descriptor(database, class_name, property_name)
    else {
        return false;
    };
    if descriptor.name != property_name {
        return false;
    }
    if !matches!(descriptor.scriptability, RbxScriptability::ReadWrite) {
        return false;
    }
    if !matches!(
        descriptor.kind,
        RbxPropertyKind::Canonical {
            serialization: RbxPropertySerialization::Serializes
                | RbxPropertySerialization::SerializesAs(_)
                | RbxPropertySerialization::Migrate(_)
        }
    ) {
        return false;
    }

    match &descriptor.data_type {
        RbxDataType::Enum(_) => true,
        RbxDataType::Value(variant_type) => matches!(
            variant_type,
            RbxVariantType::Bool
                | RbxVariantType::Int32
                | RbxVariantType::Int64
                | RbxVariantType::Float32
                | RbxVariantType::Float64
                | RbxVariantType::String
                | RbxVariantType::Vector2
                | RbxVariantType::Vector3
                | RbxVariantType::Color3
                | RbxVariantType::CFrame
                | RbxVariantType::UDim
                | RbxVariantType::UDim2
                | RbxVariantType::Rect
                | RbxVariantType::NumberRange
                | RbxVariantType::NumberSequence
                | RbxVariantType::ColorSequence
                | RbxVariantType::BrickColor
                | RbxVariantType::ContentId
                | RbxVariantType::Vector2int16
                | RbxVariantType::Vector3int16
                | RbxVariantType::Axes
                | RbxVariantType::Faces
                | RbxVariantType::Region3
                | RbxVariantType::Region3int16
                | RbxVariantType::Ray
        ),
        _ => false,
    }
}

fn is_bulk_plain_value_eligible(value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return true;
    };
    match obj.get("_type").and_then(Value::as_str) {
        Some(
            "Ref" | "Number" | "BinaryString" | "SharedString" | "Content" | "Font" | "UniqueId",
        ) => false,
        Some("ContentId") => obj.get("value").is_some_and(Value::is_string),
        _ => true,
    }
}

fn reflection_default_json(
    database: &ReflectionDatabase<'_>,
    class_name: &str,
    property_name: &str,
) -> Option<Value> {
    let val = crate::settings::equivalence::reflection_default_settings_value(
        database,
        class_name,
        property_name,
    )?;
    (!holds_marker(&val) && is_bulk_plain_value_eligible(&val)).then_some(val)
}

fn enrich_enum_item_type(data_type: Option<&RbxDataType<'_>>, value: &mut Value) {
    if let (Some(RbxDataType::Enum(enum_name)), Value::Object(obj)) = (data_type, value)
        && obj.get("_type").and_then(Value::as_str) == Some("EnumItem")
        && obj
            .get("enumType")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
    {
        obj.insert(
            "enumType".to_string(),
            Value::String(format!("Enum.{enum_name}")),
        );
    }
}

fn build_indexed_column(
    kind: BulkColumnKind,
    property_name: String,
    rows: Vec<u32>,
    values: Vec<Value>,
) -> BulkPropertyColumn {
    let mut palette: Vec<Value> = Vec::new();
    let mut by_key: AHashMap<String, u32> = AHashMap::new();
    let mut indices = Vec::with_capacity(values.len());
    for value in values {
        let key = if let Some(obj) = value.as_object()
            && obj.get("_type").and_then(Value::as_str) == Some("EnumItem")
            && let Some(name) = obj.get("name").and_then(Value::as_str)
        {
            let enum_type = obj.get("enumType").and_then(Value::as_str).unwrap_or("");
            format!("E:{enum_type}:{name}")
        } else {
            serde_json::to_string(&value).unwrap_or_default()
        };
        let idx = if let Some(&idx) = by_key.get(&key) {
            idx
        } else {
            let idx = palette.len() as u32;
            palette.push(value);
            by_key.insert(key, idx);
            idx
        };
        indices.push(idx);
    }
    BulkPropertyColumn {
        kind,
        property_name,
        rows,
        values: BulkPropertyValues::Indexed { palette, indices },
    }
}

pub(crate) struct BulkExtractedPatch {
    pub(crate) patch: EditorBulkPropertyPatch,
    pub(crate) node_to_row: Vec<usize>,
}

pub(crate) enum BulkExtractOutcome {
    Patch(BulkExtractedPatch),
    Fallback,
}

impl ExtractedValue {
    fn same_bits(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::F64(a), Self::F64(b)) => a.to_bits() == b.to_bits(),
            (Self::String(a), Self::String(b)) | (Self::EnumItem(a), Self::EnumItem(b)) => a == b,
            (Self::Vec3(a), Self::Vec3(b)) | (Self::Color3(a), Self::Color3(b)) => {
                a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
            }
            (Self::CFrame(a), Self::CFrame(b)) => {
                a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
            }
            (Self::Json(a), Self::Json(b)) => a == b,
            _ => false,
        }
    }

    fn as_json(&self) -> Cow<'_, Value> {
        match self {
            ExtractedValue::Json(value) => Cow::Borrowed(value),
            other => Cow::Owned(other.clone().into_json()),
        }
    }

    /// Whether a push holds the two for one value of a property of type
    /// `kind`; none where they are of two kinds.
    fn matches(
        &self,
        other: &Self,
        kind: Option<RbxVariantType>,
        byte_color: bool,
    ) -> Option<bool> {
        use crate::settings::equivalence::{cframes_match_reconciliation, f32_values_match};
        let single = kind == Some(RbxVariantType::Float32);
        let floats = |x: &[f32], y: &[f32]| {
            (x.iter().zip(y)).all(|(x, y)| f32_values_match((*x).into(), (*y).into()))
        };
        let whole = |int: i64, float: f64| {
            float.fract() == 0.0
                && (-(2f64.powi(63))..2f64.powi(63)).contains(&float)
                && float as i64 == int
        };
        Some(match (self, other) {
            (Self::Bool(x), Self::Bool(y)) => x == y,
            (Self::Int(x), Self::Int(y)) => x == y,
            (Self::F64(x), Self::F64(y)) if single => f32_values_match(*x, *y),
            (Self::F64(x), Self::F64(y)) => x == y,
            (Self::Int(x), Self::F64(y)) | (Self::F64(y), Self::Int(x)) if single => {
                f32_values_match(*x as f64, *y)
            }
            (Self::Int(x), Self::F64(y)) | (Self::F64(y), Self::Int(x)) => whole(*x, *y),
            (Self::String(x), Self::String(y)) | (Self::EnumItem(x), Self::EnumItem(y)) => {
                return (x == y).then_some(true);
            }
            (Self::Vec3(x), Self::Vec3(y)) => floats(x, y),
            (Self::Color3(x), Self::Color3(y)) if byte_color => {
                let byte = |part: &f32| (part.clamp(0.0, 1.0) * 255.0).round() as u8;
                x.iter().map(byte).eq(y.iter().map(byte))
            }
            (Self::Color3(x), Self::Color3(y)) => floats(x, y),
            (Self::CFrame(x), Self::CFrame(y)) => {
                cframes_match_reconciliation(&x.map(f64::from), &y.map(f64::from))
            }
            _ => return None,
        })
    }

    fn from_json(val: Value) -> Self {
        match &val {
            Value::Bool(b) => Self::Bool(*b),
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    Self::Int(i)
                } else {
                    match n.as_f64() {
                        Some(f) if f.is_finite() => Self::F64(f),
                        _ => Self::Json(val),
                    }
                }
            }
            Value::String(s) => Self::String(s.clone()),
            Value::Object(obj) => match obj.get("_type").and_then(Value::as_str) {
                Some("Vector3") => {
                    if let (Some(x), Some(y), Some(z)) = (
                        obj.get("x").and_then(Value::as_f64),
                        obj.get("y").and_then(Value::as_f64),
                        obj.get("z").and_then(Value::as_f64),
                    ) {
                        return Self::Vec3([x as f32, y as f32, z as f32]);
                    }
                    Self::Json(val)
                }
                Some("Color3") => {
                    if let (Some(r), Some(g), Some(b)) = (
                        obj.get("r").and_then(Value::as_f64),
                        obj.get("g").and_then(Value::as_f64),
                        obj.get("b").and_then(Value::as_f64),
                    ) {
                        return Self::Color3([r as f32, g as f32, b as f32]);
                    }
                    Self::Json(val)
                }
                Some("CFrame") => {
                    if let Some(arr) = obj.get("components").and_then(Value::as_array)
                        && arr.len() == 12
                        && let Some(vals) = arr
                            .iter()
                            .map(|v| v.as_f64().filter(|f| f.is_finite()).map(|f| f as f32))
                            .collect::<Option<Vec<_>>>()
                    {
                        return Self::CFrame(vals.try_into().unwrap());
                    }
                    Self::Json(val)
                }
                Some("EnumItem") => {
                    if let Some(name) = obj.get("name").and_then(Value::as_str) {
                        return Self::EnumItem(name.to_string());
                    }
                    Self::Json(val)
                }
                _ => Self::Json(val),
            },
            _ => Self::Json(val),
        }
    }

    fn into_json(self) -> Value {
        match self {
            Self::Bool(b) => Value::Bool(b),
            Self::Int(i) => json!(i),
            Self::F64(f) => json_number_f64(f),
            Self::String(s) => Value::String(s),
            Self::Vec3(v) | Self::Color3(v) => {
                let [x, y, z] = v.map(|part| json_number_f64(part.into()));
                match self {
                    Self::Vec3(_) => json!({"_type": "Vector3", "x": x, "y": y, "z": z}),
                    _ => json!({"_type": "Color3", "r": x, "g": y, "b": z}),
                }
            }
            Self::CFrame(c) => {
                let comps: Vec<Value> = c.iter().map(|&v| json_number_f64(f64::from(v))).collect();
                json!({"_type": "CFrame", "components": comps})
            }
            Self::EnumItem(name) => json!({"_type": "EnumItem", "name": name}),
            Self::Json(v) => v,
        }
    }
}

impl BulkPropertyValues {
    /// The value of one row of the column.
    pub(crate) fn json_at(&self, row: usize) -> Value {
        match self {
            Self::F32Const(value) => ExtractedValue::F64(f64::from(*value)),
            Self::F64Const(value) => ExtractedValue::F64(*value),
            Self::BoolConst(value) => ExtractedValue::Bool(*value),
            Self::F32(values) => ExtractedValue::F64(f64::from(values[row])),
            Self::F64(values) => ExtractedValue::F64(values[row]),
            Self::Bool(values) => ExtractedValue::Bool(values[row] != 0),
            Self::I32(values) => ExtractedValue::Int(i64::from(values[row])),
            Self::Vector3(values) => ExtractedValue::Vec3(values[row]),
            Self::Color3(values) => ExtractedValue::Color3(values[row]),
            Self::CFrame(values) => ExtractedValue::CFrame(values[row]),
            Self::Indexed { palette, indices } => return palette[indices[row] as usize].clone(),
        }
        .into_json()
    }
}

pub(crate) struct ExtractedTerrainVoxels {
    pub(crate) row_index: usize,
    pub(crate) settings_id: Option<String>,
    pub(crate) path_segments: Vec<String>,
    pub(crate) path_ordinals: Vec<usize>,
    pub(crate) smooth_grid: Value,
    pub(crate) physics_grid: Value,
}

pub(crate) fn extract_v12_workspace_terrain_voxels(
    desired_bytes: &[u8],
) -> Result<Option<ExtractedTerrainVoxels>> {
    let Ok(store) = BlockStore::open(desired_bytes) else {
        return Ok(None);
    };
    if store.rows == 0 {
        return Ok(None);
    }
    let tree = HeldTree::of(&store)?;
    let rows = &tree.structure.instances;
    let Some((ordinals, _, _)) = tree.topology() else {
        return Ok(None);
    };
    if rows[0].parent_index.is_some() || rows[0].class_name != "Workspace" {
        return Ok(None);
    }
    let mut terrain_row = None;
    for (idx, row) in rows.iter().enumerate() {
        if row.parent_index == Some(0) && row.class_name == "Terrain" {
            if terrain_row.is_some() {
                return Ok(None);
            }
            terrain_row = Some(idx);
        }
    }
    let Some(row_index) = terrain_row else {
        return Ok(None);
    };
    let decoded = store.rows(&[row_index])?;
    let Some((_, values)) = decoded.into_iter().next() else {
        return Ok(None);
    };
    let smooth_grid = match values.properties.get("SmoothGrid") {
        Some(value) => value.clone(),
        None => crate::editor::native_roots::terrain_default_grid("SmoothGrid")?,
    };
    let physics_grid = match values.properties.get("PhysicsGrid") {
        Some(value) => value.clone(),
        None => crate::editor::native_roots::terrain_default_grid("PhysicsGrid")?,
    };
    let row = &rows[row_index];
    Ok(Some(ExtractedTerrainVoxels {
        row_index,
        settings_id: (!row.settings_id.is_empty()).then(|| row.settings_id.clone()),
        path_segments: vec!["Workspace".to_string(), row.name.clone()],
        path_ordinals: vec![1, ordinals[row_index] as usize],
        smooth_grid,
        physics_grid,
    }))
}

pub(crate) fn patch_v12_terrain_voxels(
    base_bytes: &[u8],
    terrain_row: usize,
    smooth_grid: Option<Value>,
    physics_grid: Option<Value>,
) -> Result<Vec<u8>> {
    if smooth_grid.is_none() && physics_grid.is_none() {
        return Ok(base_bytes.to_vec());
    }
    let (mut document, mut edited) = EditedStore::decode(base_bytes)?;
    anyhow::ensure!(
        terrain_row < document.instances.len(),
        "Terrain row out of range"
    );
    edited.materialize(&mut document, &[terrain_row])?;
    let props = &mut document.instances[terrain_row].properties;
    if let Some(smooth) = smooth_grid {
        props.insert("SmoothGrid".to_string(), smooth);
    }
    if let Some(physics) = physics_grid {
        props.insert("PhysicsGrid".to_string(), physics);
    }
    edited.encode(&document)
}

fn encode_extracted_columns<'a>(
    database: &'a ReflectionDatabase<'_>,
    property_name: String,
    entries: Vec<(u32, &'a str, ExtractedValue)>,
    out: &mut Vec<BulkPropertyColumn>,
) {
    let mut f32_rows = Vec::new();
    let mut f32_vals = Vec::new();
    let mut f64_rows = Vec::new();
    let mut f64_vals = Vec::new();
    let mut i32_rows = Vec::new();
    let mut i32_vals = Vec::new();
    let mut bool_rows = Vec::new();
    let mut bool_vals = Vec::new();
    let mut vec3_rows = Vec::new();
    let mut vec3_vals = Vec::new();
    let mut color3_rows = Vec::new();
    let mut color3_vals = Vec::new();
    let mut cframe_rows = Vec::new();
    let mut cframe_vals = Vec::new();
    let mut enum_rows = Vec::new();
    let mut enum_vals: Vec<(Option<&str>, String)> = Vec::new();
    let mut other_rows = Vec::new();
    let mut other_vals = Vec::new();
    let mut dtype_cache: AHashMap<&'a str, Option<&'a RbxDataType<'_>>> = AHashMap::new();

    for (node_id, class_name, value) in entries {
        let data_type = *dtype_cache.entry(class_name).or_insert_with(|| {
            crate::rbx::encode::rbx_property_descriptor(database, class_name, &property_name)
                .map(|d| &d.data_type)
        });
        let variant_type = match data_type {
            Some(RbxDataType::Value(v)) => Some(*v),
            _ => None,
        };
        match (value, variant_type) {
            (ExtractedValue::Bool(b), Some(RbxVariantType::Bool)) => {
                bool_rows.push(node_id);
                bool_vals.push(u8::from(b));
            }
            (ExtractedValue::Int(i), Some(RbxVariantType::Int32)) => {
                if let Ok(v) = i32::try_from(i) {
                    i32_rows.push(node_id);
                    i32_vals.push(v);
                } else {
                    other_rows.push(node_id);
                    other_vals.push(json!(i));
                }
            }
            (ExtractedValue::Int(i), Some(RbxVariantType::Float32)) => {
                f32_rows.push(node_id);
                f32_vals.push(i as f32);
            }
            (ExtractedValue::Int(i), Some(RbxVariantType::Float64)) => {
                f64_rows.push(node_id);
                f64_vals.push(i as f64);
            }
            (ExtractedValue::F64(f), Some(RbxVariantType::Float32)) => {
                f32_rows.push(node_id);
                f32_vals.push(f as f32);
            }
            (ExtractedValue::F64(f), Some(RbxVariantType::Float64)) => {
                f64_rows.push(node_id);
                f64_vals.push(f);
            }
            (ExtractedValue::Vec3(v), Some(RbxVariantType::Vector3)) => {
                vec3_rows.push(node_id);
                vec3_vals.push(v);
            }
            (ExtractedValue::Color3(c), Some(RbxVariantType::Color3)) => {
                color3_rows.push(node_id);
                color3_vals.push(c);
            }
            (ExtractedValue::CFrame(cf), Some(RbxVariantType::CFrame)) => {
                cframe_rows.push(node_id);
                cframe_vals.push(cf);
            }
            (ExtractedValue::EnumItem(name), _) => {
                let enum_name = match data_type {
                    Some(RbxDataType::Enum(e)) => Some(*e),
                    _ => None,
                };
                enum_rows.push(node_id);
                enum_vals.push((enum_name, name));
            }
            (other, _) => {
                let mut json_val = other.into_json();
                enrich_enum_item_type(data_type, &mut json_val);
                other_rows.push(node_id);
                other_vals.push(json_val);
            }
        }
    }

    if !f32_rows.is_empty() {
        let first = f32_vals[0];
        let values = if f32_vals.iter().all(|v| v.to_bits() == first.to_bits()) {
            BulkPropertyValues::F32Const(first)
        } else {
            BulkPropertyValues::F32(f32_vals)
        };
        out.push(BulkPropertyColumn {
            kind: BulkColumnKind::Property,
            property_name: property_name.clone(),
            rows: f32_rows,
            values,
        });
    }
    if !f64_rows.is_empty() {
        let first = f64_vals[0];
        let values = if f64_vals.iter().all(|v| v.to_bits() == first.to_bits()) {
            BulkPropertyValues::F64Const(first)
        } else {
            BulkPropertyValues::F64(f64_vals)
        };
        out.push(BulkPropertyColumn {
            kind: BulkColumnKind::Property,
            property_name: property_name.clone(),
            rows: f64_rows,
            values,
        });
    }
    if !i32_rows.is_empty() {
        out.push(BulkPropertyColumn {
            kind: BulkColumnKind::Property,
            property_name: property_name.clone(),
            rows: i32_rows,
            values: BulkPropertyValues::I32(i32_vals),
        });
    }
    if !bool_rows.is_empty() {
        let first = bool_vals[0];
        let values = if bool_vals.iter().all(|&v| v == first) {
            BulkPropertyValues::BoolConst(first != 0)
        } else {
            BulkPropertyValues::Bool(bool_vals)
        };
        out.push(BulkPropertyColumn {
            kind: BulkColumnKind::Property,
            property_name: property_name.clone(),
            rows: bool_rows,
            values,
        });
    }
    if !vec3_rows.is_empty() {
        out.push(BulkPropertyColumn {
            kind: BulkColumnKind::Property,
            property_name: property_name.clone(),
            rows: vec3_rows,
            values: BulkPropertyValues::Vector3(vec3_vals),
        });
    }
    if !color3_rows.is_empty() {
        out.push(BulkPropertyColumn {
            kind: BulkColumnKind::Property,
            property_name: property_name.clone(),
            rows: color3_rows,
            values: BulkPropertyValues::Color3(color3_vals),
        });
    }
    if !cframe_rows.is_empty() {
        out.push(BulkPropertyColumn {
            kind: BulkColumnKind::Property,
            property_name: property_name.clone(),
            rows: cframe_rows,
            values: BulkPropertyValues::CFrame(cframe_vals),
        });
    }
    if !enum_rows.is_empty() {
        let mut palette: Vec<Value> = Vec::new();
        let mut by_key: AHashMap<(Option<&str>, String), u32> = AHashMap::new();
        let mut indices = Vec::with_capacity(enum_vals.len());
        for (enum_name, item_name) in enum_vals {
            let key = (enum_name, item_name);
            let idx = if let Some(&idx) = by_key.get(&key) {
                idx
            } else {
                let idx = palette.len() as u32;
                let entry = match key.0 {
                    Some(en) => json!({
                        "_type": "EnumItem",
                        "enumType": format!("Enum.{en}"),
                        "name": key.1,
                    }),
                    None => json!({ "_type": "EnumItem", "name": key.1 }),
                };
                palette.push(entry);
                by_key.insert(key, idx);
                idx
            };
            indices.push(idx);
        }
        out.push(BulkPropertyColumn {
            kind: BulkColumnKind::Property,
            property_name: property_name.clone(),
            rows: enum_rows,
            values: BulkPropertyValues::Indexed { palette, indices },
        });
    }
    if !other_rows.is_empty() {
        out.push(build_indexed_column(
            BulkColumnKind::Property,
            property_name,
            other_rows,
            other_vals,
        ));
    }
}

/// The names a zero-capture restore of `class_props` writes, each a bit, and
/// the bits of each class. Studio reports a part's color and placement under
/// several names; a placement change may move every part of the service.
fn zero_capture_props(
    rows: &[SettingsBytecodeInstance],
    class_props: &[(String, String)],
    database: &ReflectionDatabase<'_>,
    service: &str,
) -> Option<(Vec<String>, AHashMap<String, u32>)> {
    let is_a = |class: &str, base: &str| {
        crate::rbx::decode::rbx_reflection_class_is_a(database, class, base)
    };
    let rigid = |class: &str| {
        (["JointInstance", "WeldConstraint", "RigidConstraint"].iter())
            .any(|base| is_a(class, base))
    };
    let eligible = |class: &str, name: &str| {
        is_bulk_plain_property_class_eligible(database, service, class, name)
    };
    let classes = (rows.iter().map(|row| row.class_name.as_str())).collect::<AHashSet<_>>();
    let mut names = Vec::<String>::new();
    let mut masks = AHashMap::<String, u32>::new();
    let mut add = |class: &str, name: &str| {
        let bit = match names.iter().position(|held| held == name) {
            Some(bit) => bit,
            None if names.len() < 32 => {
                names.push(name.to_string());
                names.len() - 1
            }
            None => return None,
        };
        *masks.entry(class.to_string()).or_default() |= 1 << bit;
        Some(())
    };
    let mut moves_parts = false;
    for (class, prop) in class_props {
        if prop == "@attributes" || (prop.len() > 5 && prop.starts_with("@tag:")) {
            add(class, prop)?;
            continue;
        }
        let (part, attachment) = (is_a(class, "BasePart"), is_a(class, "Attachment"));
        let placed = matches!(
            prop.as_str(),
            "Position" | "Orientation" | "Rotation" | "CFrame"
        );
        let name = match prop.as_str() {
            "BrickColor" | "Color3uint8" if part => "Color",
            _ if placed && (part || attachment) => "CFrame",
            other => other,
        };
        moves_parts |= part && placed
            || attachment
                && (placed || matches!(name, "Axis" | "SecondaryAxis"))
                && classes.iter().any(|class| rigid(class));
        if rigid(class) || !eligible(class, name) {
            return None;
        }
        add(class, name)?;
    }
    if moves_parts {
        for class in classes {
            if class != "Terrain" && is_a(class, "BasePart") {
                eligible(class, "CFrame").then_some(())?;
                add(class, "CFrame")?;
            }
        }
    }
    Some((names, masks))
}

/// The patch that gives every instance of the classes of `class_props` the
/// values `desired_bytes` holds for those properties, without a capture.
pub(crate) fn extract_v12_bulk_properties_for_classes(
    desired_bytes: &[u8],
    service: &str,
    class_props: &[(String, String)],
) -> Result<BulkExtractOutcome> {
    let Some(store) = (BlockStore::open(desired_bytes).ok()).filter(|store| store.rows > 0) else {
        return Ok(BulkExtractOutcome::Fallback);
    };
    let tree = HeldTree::of(&store)?;
    let rows = &tree.structure.instances;
    let Some((ordinals, packages, _)) = tree.topology() else {
        return Ok(BulkExtractOutcome::Fallback);
    };
    let database = rbx_reflection_database::get()?;
    let Some((names, masks)) = (rows[0].parent_index.is_none() && rows[0].class_name == service)
        .then(|| zero_capture_props(rows, class_props, database, service))
        .flatten()
    else {
        return Ok(BulkExtractOutcome::Fallback);
    };
    let bit = |name: &str| names.iter().position(|held| held == name);
    let masks = (rows.iter())
        .map(|row| masks.get(row.class_name.as_str()).copied().unwrap_or(0))
        .collect::<Vec<_>>();
    let locked = |(row, mask): (&SettingsBytecodeInstance, &u32)| {
        *mask != 0
            && (matches!(row.class_name.as_str(), "Camera" | "PackageLink")
                || row.name == "__Renium_SessionLock" && bit("@attributes").is_some())
    };
    if masks.iter().all(|mask| *mask == 0) || rows.iter().zip(&masks).any(locked) {
        return Ok(BulkExtractOutcome::Fallback);
    }
    let wanted = |name: &str| match name {
        "Attributes" => bit("@attributes").is_some(),
        "Tags" => names.iter().any(|held| held.starts_with("@tag:")),
        name => bit(name).is_some(),
    };
    let edits = (store.blocks.par_iter().enumerate())
        .map(|(index, block)| -> Result<Option<Vec<BulkEdit>>> {
            if masks[block.rows()].iter().all(|mask| *mask == 0) {
                return Ok(Some(Vec::new()));
            }
            let open = store.open_block(index)?;
            let mut held = (0..block.count)
                .map(|_| DecodedRowValues::default())
                .collect::<Vec<_>>();
            let keep = |row: usize| masks[block.first + row] != 0;
            store.values(
                &open,
                &mut held,
                keep,
                |name, _| wanted(name),
                Texts::Marked,
            )?;
            let mut cells = Cells::new(database, service);
            let mut edits = Vec::new();
            for (row, mut values) in block.rows().zip(held) {
                let class = rows[row].class_name.as_str();
                for (_, name) in
                    (names.iter().enumerate()).filter(|(bit, _)| masks[row] >> bit & 1 == 1)
                {
                    let edit = if name == "@attributes" {
                        let kept = (values.attributes.iter())
                            .filter(|(key, _)| !is_engine_managed_attribute(key));
                        (kept
                            .clone()
                            .all(|(_, value)| is_bulk_attribute_value_eligible(value)))
                        .then(|| {
                            let kept = kept.map(|(key, value)| (key.clone(), value.clone()));
                            BulkEdit::AttributesReplace(row, kept.collect())
                        })
                    } else if let Some(tag) = name.strip_prefix("@tag:") {
                        extract_tag_slice(values.properties.get("Tags"))
                            .map(|tags| BulkEdit::Tag(row, tag.to_string(), tags.contains(&tag)))
                    } else {
                        let value = match values.properties.remove(name) {
                            Some(value) => (!holds_marker(&value)
                                && is_bulk_plain_value_eligible(&value))
                            .then(|| ExtractedValue::from_json(value)),
                            None => match cells.absent(class, name) {
                                Absent::Default(_, value) => Some(value.clone()),
                                _ => None,
                            },
                        };
                        value.map(|value| BulkEdit::Property(row, name.clone(), value))
                    };
                    match edit {
                        Some(edit) => edits.push(edit),
                        None => return Ok(None),
                    }
                }
            }
            Ok(Some(edits))
        })
        .collect::<Result<Option<Vec<_>>>>()?;
    let Some((mut patch, node_to_row)) = edits.and_then(|edits| {
        build_bulk_property_patch_with_rows(
            rows,
            ordinals,
            packages,
            edits.into_iter().flatten().collect(),
            database,
            service,
        )
    }) else {
        return Ok(BulkExtractOutcome::Fallback);
    };
    let Some(mut columns) = model_assertions(&store, rows, &node_to_row, database)? else {
        return Ok(BulkExtractOutcome::Fallback);
    };
    columns.append(&mut patch.columns);
    patch.columns = columns;
    Ok(BulkExtractOutcome::Patch(BulkExtractedPatch {
        patch,
        node_to_row,
    }))
}

/// The scale and pivot the store holds for each model among the nodes of a
/// patch, as columns the plugin checks before it writes: a model that stands
/// otherwise in Studio moved its parts, and the push captures after all.
fn model_assertions(
    store: &BlockStore<'_>,
    rows: &[SettingsBytecodeInstance],
    node_to_row: &[usize],
    database: &ReflectionDatabase<'_>,
) -> Result<Option<Vec<BulkPropertyColumn>>> {
    let mut models = (node_to_row.iter().zip(1_u32..))
        .filter(|(row, _)| {
            let class = rows[**row].class_name.as_str();
            crate::rbx::decode::rbx_reflection_class_is_a(database, class, "Model")
        })
        .map(|(row, node)| (*row, node))
        .collect::<Vec<_>>();
    models.sort_unstable();
    let (mut scales, mut pivots, mut unset) = (Vec::new(), Vec::new(), Vec::new());
    let mut whole = true;
    let model_rows = models.iter().map(|(row, _)| *row).collect::<Vec<_>>();
    let wanted = |name: &str| matches!(name, "Scale" | "WorldPivot" | "WorldPivotData");
    store.read(
        &model_rows,
        rayon::current_num_threads(),
        wanted,
        |row, mut values| {
            let node = models[models.partition_point(|(held, _)| *held < row)].1;
            let scale = values
                .properties
                .get("Scale")
                .map_or(Some(1.0), Value::as_f64);
            let pivot = (values.properties.remove("WorldPivot"))
                .or_else(|| values.properties.remove("WorldPivotData"))
                .filter(|pivot| !pivot.is_null())
                .map(ExtractedValue::from_json);
            match (scale, pivot) {
                (Some(_), None) => unset.push(node),
                (Some(_), Some(ExtractedValue::CFrame(pivot))) => pivots.push((node, pivot)),
                _ => whole = false,
            }
            scales.extend(scale.map(|scale| (node, scale as f32)));
            Ok(whole)
        },
    )?;
    if !whole {
        return Ok(None);
    }
    scales.sort_unstable_by_key(|(node, _)| *node);
    pivots.sort_unstable_by_key(|(node, _)| *node);
    unset.sort_unstable();
    let column = |kind, name: &str, rows: Vec<u32>, values| BulkPropertyColumn {
        kind,
        property_name: name.to_string(),
        rows,
        values,
    };
    let mut columns = Vec::new();
    if let Some((_, first)) = scales.first().copied() {
        let (rows, scales): (Vec<_>, Vec<f32>) = scales.into_iter().unzip();
        let values = match scales
            .iter()
            .all(|scale| scale.to_bits() == first.to_bits())
        {
            true => BulkPropertyValues::F32Const(first),
            false => BulkPropertyValues::F32(scales),
        };
        columns.push(column(
            BulkColumnKind::AssertModelScale,
            "Scale",
            rows,
            values,
        ));
    }
    if !pivots.is_empty() {
        let (rows, pivots) = pivots.into_iter().unzip();
        let values = BulkPropertyValues::CFrame(pivots);
        columns.push(column(
            BulkColumnKind::AssertModelPivot,
            "WorldPivot",
            rows,
            values,
        ));
    }
    if !unset.is_empty() {
        let values = BulkPropertyValues::BoolConst(true);
        columns.push(column(
            BulkColumnKind::AssertModelPivot,
            "WorldPivotUnset",
            unset,
            values,
        ));
    }
    Ok(Some(columns))
}

/// One value a bulk patch found in Studio before it wrote.
enum Old<'c> {
    Typed(ExtractedValue),
    Json(&'c Value),
    Tag(bool),
    Attributes(&'c Value),
}

/// The store `base_bytes` with the old values a bulk patch returned in
/// `columns` in place of the values it wrote: the state before the push.
pub(crate) fn patch_v12_bulk_old_value_columns(
    base_bytes: &[u8],
    columns: &[Value],
    node_to_row: &[usize],
) -> Result<Vec<u8>> {
    let store = BlockStore::open(base_bytes)?;
    let mut touched = vec![false; store.rows];
    let mut names = AHashSet::new();
    let mut old = Vec::<(usize, &str, Old<'_>)>::new();
    for column in columns {
        let text = |key: &str| {
            let text = column[key].as_str();
            text.with_context(|| format!("A bulk old value column lacks its {key}"))
        };
        let bytes = |key: &str| base64::decode(text(key)?).context("Invalid bulk old value data");
        let name = text("propertyName")?;
        let mut rows = Vec::new();
        for node in bytes("rows")?.chunks_exact(4) {
            let row = match u32::from_le_bytes(node.try_into().unwrap()) as usize {
                0 => Some(0),
                node => node_to_row.get(node - 1).copied(),
            };
            let row = row.filter(|row| *row < touched.len());
            rows.push(row.context("A bulk old value names an instance the store lacks")?);
            touched[rows[rows.len() - 1]] = true;
        }
        let kind = column.get("kind").and_then(Value::as_str);
        let values: Vec<Old<'_>> = match (kind.unwrap_or("property"), text("encoding")?) {
            ("tag", _) => (bytes("values")?.iter().map(|has| Old::Tag(*has != 0))).collect(),
            (kind @ ("property" | "attributes_replace"), "indexed") => {
                let palette = column["palette"].as_array();
                let palette = palette.context("A bulk old value column lacks its palette")?;
                (bytes("indices")?.chunks_exact(4))
                    .map(|index| {
                        let index = u32::from_le_bytes(index.try_into().unwrap()) as usize;
                        let value = palette
                            .get(index)
                            .context("A bulk old value lacks its palette entry")?;
                        Ok(match kind {
                            "property" => Old::Json(value),
                            _ => Old::Attributes(value),
                        })
                    })
                    .collect::<Result<_>>()?
            }
            ("property", encoding) => {
                let (width, typed): (usize, fn(&[u8]) -> ExtractedValue) = match encoding {
                    "f32" => (4, |v| ExtractedValue::F64(floats::<1>(v)[0].into())),
                    "f64" => (8, |v| {
                        ExtractedValue::F64(f64::from_le_bytes(v.try_into().unwrap()))
                    }),
                    "i32" => (4, |v| {
                        ExtractedValue::Int(i32::from_le_bytes(v.try_into().unwrap()).into())
                    }),
                    "bool" => (1, |v| ExtractedValue::Bool(v[0] != 0)),
                    "vector3" => (12, |v| ExtractedValue::Vec3(floats(v))),
                    "color3" => (12, |v| ExtractedValue::Color3(floats(v))),
                    "cframe" => (48, |v| ExtractedValue::CFrame(floats(v))),
                    other => bail!("Unsupported bulk old value encoding {other}"),
                };
                let values = bytes("values")?;
                anyhow::ensure!(
                    values.len() == rows.len() * width,
                    "A bulk old value column holds another count of values than of rows"
                );
                (values.chunks_exact(width))
                    .map(|value| Old::Typed(typed(value)))
                    .collect()
            }
            (kind, _) => bail!("Unsupported bulk old value column kind {kind}"),
        };
        anyhow::ensure!(
            values.len() == rows.len(),
            "A bulk old value column holds another count of values than of rows"
        );
        names.insert(match values.first() {
            Some(Old::Tag(_)) => "Tags",
            Some(Old::Attributes(_)) => "Attributes",
            _ => name,
        });
        old.extend(
            rows.into_iter()
                .zip(values)
                .map(|(row, value)| (row, name, value)),
        );
    }
    old.sort_by_key(|(row, ..)| *row);
    let patch = |row: usize, instance: &mut SettingsBytecodeInstance| {
        let first = old.partition_point(|(held, ..)| *held < row);
        for (_, name, value) in old[first..].iter().take_while(|(held, ..)| *held == row) {
            let name = name.to_string();
            match value {
                Old::Typed(value) => {
                    drop(instance.properties.insert(name, value.clone().into_json()))
                }
                Old::Json(value) => drop(instance.properties.insert(name, (*value).clone())),
                Old::Attributes(held) => {
                    let held = held.as_object().into_iter().flatten();
                    instance.attributes = held
                        .filter(|(key, _)| !is_engine_managed_attribute(key))
                        .map(|(key, value)| (key.clone(), value.clone()))
                        .collect();
                }
                Old::Tag(has) => {
                    let mut tags = match instance.properties.remove("Tags") {
                        Some(Value::Array(tags)) => tags,
                        _ => Vec::new(),
                    };
                    let held = tags.iter().position(|tag| tag.as_str() == Some(&name));
                    match (held, has) {
                        (Some(held), false) => drop(tags.remove(held)),
                        (None, true) => {
                            tags.push(Value::String(name));
                            tags.sort_by(|left, right| left.as_str().cmp(&right.as_str()));
                        }
                        _ => {}
                    }
                    if !tags.is_empty() {
                        instance
                            .properties
                            .insert("Tags".to_string(), Value::Array(tags));
                    }
                }
            }
        }
    };
    if let Some(written) = store.patched(&touched, &|name| names.contains(name), &patch)? {
        return Ok(written);
    }
    let (document, edited) = EditedStore::decode(base_bytes)?;
    edited.encode_patched(&document, Some((&touched, &patch)))
}

fn floats<const N: usize>(bytes: &[u8]) -> [f32; N] {
    std::array::from_fn(|at| f32::from_le_bytes(bytes[at * 4..at * 4 + 4].try_into().unwrap()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::bytecode::{SettingsBytecode, SettingsBytecodeInstance};
    use serde_json::Map;

    /// A command that compares a few stores again reads none of them twice.
    #[test]
    fn the_trees_of_the_stores_read_last_are_held() {
        let name = "settings::bytecode::blocks::bulk_diff::tests::the_trees_of_the_stores_read_last_are_held";
        if !crate::tests::support::runs_in_its_own_process(name) {
            return;
        }
        let stores = ["A", "B"].map(|part| {
            let root =
                crate::tests::support::settings_instance("root", "Workspace", "Workspace", None);
            let part = crate::tests::support::settings_instance(part, part, "Part", Some(0));
            let document = crate::tests::support::settings_document(vec![root, part]);
            crate::settings::bytecode::encode_settings_bytecode(&document).unwrap()
        });
        let stores = stores
            .each_ref()
            .map(|store| BlockStore::open(&store[..]).unwrap());
        for store in &stores {
            assert!(HeldTree::held(store).is_none());
            HeldTree::of(store).unwrap();
        }
        assert!(stores.iter().all(|store| HeldTree::held(store).is_some()));
    }

    #[test]
    fn a_store_without_instances_has_no_patch() {
        let none = crate::tests::support::settings_document(Vec::new());
        let bytes = crate::settings::bytecode::encode_settings_bytecode(&none).unwrap();
        let asked = [("Part".to_string(), "Transparency".to_string())];
        let told = extract_v12_bulk_properties_for_classes(&bytes, "Workspace", &asked);
        assert!(matches!(told.unwrap(), BulkExtractOutcome::Fallback));
    }

    /// Only an id tells which of two with one name is which.
    #[test]
    fn values_of_namesakes_are_compared_in_place_while_their_ids_stand() {
        use crate::tests::support::{settings_document, settings_instance};
        let store = |transparency: f64, ids: [u32; 2]| {
            let mut rows = vec![settings_instance("w", "Workspace", "Workspace", None)];
            rows.extend(ids.iter().enumerate().map(|(at, id)| {
                let mut row = settings_instance(format!("p{at}"), "Twin", "Part", Some(0));
                let id = json!({ "_type": "UniqueId", "value": format!("{id:032x}") });
                row.properties.insert("UniqueId".into(), id);
                (row.properties).insert("Transparency".into(), json!(transparency));
                row
            }));
            let camera = json!({ "_type": "Ref", "settingsId": "p0" });
            (rows[0].properties).insert("CurrentCamera".into(), camera);
            (rows[0].properties).insert("Gravity".into(), json!(transparency));
            let document = settings_document(rows);
            crate::settings::bytecode::encode_settings_bytecode(&document).unwrap()
        };
        let studio = store(0.0, [1, 2]);
        let told = |files: Vec<u8>| {
            let told = diff_v12_bulk_plain_properties(&files, &studio, "Workspace");
            matches!(told.unwrap(), BulkDiffOutcome::Patch(_))
        };
        assert!(told(store(0.5, [1, 2])));
        assert!(!told(store(0.5, [2, 1])));
    }

    fn patch_bulk_old_values_via_columns(
        base_bytes: &[u8],
        updates: &BTreeMap<String, Vec<(usize, Value)>>,
    ) -> Result<Vec<u8>> {
        let mut max_row = 0usize;
        let mut columns = Vec::with_capacity(updates.len());
        for (prop_name, rows) in updates {
            let mut row_bytes = Vec::with_capacity(rows.len() * 4);
            let mut indices = Vec::with_capacity(rows.len() * 4);
            let mut palette = Vec::with_capacity(rows.len());
            for (index, (row, value)) in rows.iter().enumerate() {
                max_row = max_row.max(*row);
                row_bytes.extend_from_slice(&(*row as u32).to_le_bytes());
                indices.extend_from_slice(&(index as u32).to_le_bytes());
                palette.push(value.clone());
            }
            columns.push(json!({
                "propertyName": prop_name,
                "encoding": "indexed",
                "count": rows.len(),
                "rows": base64::encode(row_bytes),
                "indices": base64::encode(indices),
                "palette": palette,
            }));
        }
        let node_to_row: Vec<usize> = (1..=max_row).collect();
        patch_v12_bulk_old_value_columns(base_bytes, &columns, &node_to_row)
    }

    fn part_instance(
        id: &str,
        name: &str,
        class_name: &str,
        parent: Option<usize>,
        props: Map<String, Value>,
    ) -> SettingsBytecodeInstance {
        SettingsBytecodeInstance {
            settings_id: id.to_string(),
            name: name.to_string(),
            class_name: class_name.to_string(),
            parent_index: parent,
            properties: props,
            attributes: Map::new(),
        }
    }

    fn csg_blob(seed: usize, len: usize) -> Value {
        let mut raw = vec![0u8; len];
        let mut state = (seed as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xD1B5_4A32_D192_ED03;
        if state == 0 {
            state = 1;
        }
        for chunk in raw.as_chunks_mut::<8>().0 {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            let val = state.wrapping_mul(0x2545_F491_4F6C_DD1D);
            chunk.copy_from_slice(&val.to_le_bytes());
        }
        json!({
            "_type": "BinaryString",
            "base64": base64::encode(&raw),
        })
    }

    fn corrupt_pool_frames(bytes: &[u8]) -> Vec<u8> {
        let store = BlockStore::open(bytes).unwrap();
        assert!(!store.pool.is_empty(), "expected non-empty pool frames");
        let structure = store.raw(store.structure).unwrap();
        let entries = (0..store.hashes.len())
            .map(|idx| (store.hashes[idx], store.counts[idx], store.alone[idx]))
            .collect::<Vec<_>>();
        let pool = store
            .pool
            .iter()
            .map(|pf| {
                let bad = vec![0xA5_u8; pf.frame.len.max(8)];
                Section {
                    decoded: pf.frame.decoded,
                    digest: digest(&[&bad]),
                    bytes: std::borrow::Cow::Owned(bad),
                }
            })
            .collect::<Vec<_>>();
        let blocks = store
            .blocks
            .iter()
            .map(|block| Ok((block.count, store.raw(block.frame)?)))
            .collect::<Result<Vec<_>>>()
            .unwrap();
        let corrupted = assemble(structure, &entries, &pool, &blocks).unwrap();
        assert!(
            decode_settings_bytecode(&corrupted).is_err(),
            "corrupted pool frames should fail full decode"
        );
        corrupted
    }

    #[test]
    fn columnar_diff_handles_plain_properties_unions_defaults_and_safety_fallbacks() {
        let mut base_instances = vec![part_instance(
            "ws",
            "Workspace",
            "Workspace",
            None,
            Map::new(),
        )];
        let mut desired_instances = base_instances.clone();
        base_instances.push(part_instance("fld", "Build", "Folder", Some(0), Map::new()));
        desired_instances.push(part_instance("fld", "Build", "Folder", Some(0), Map::new()));

        for i in 0..120 {
            let is_union = i % 5 == 0;
            let class_name = if is_union { "UnionOperation" } else { "Part" };
            let mut obs_props = Map::new();
            let mut des_props = Map::new();
            if is_union {
                let mesh = csg_blob(i, 1024);
                let phys = csg_blob(i + 1000, 1024);
                obs_props.insert("MeshData".into(), mesh.clone());
                obs_props.insert("PhysicsData".into(), phys.clone());
                let asset = format!("rbxassetid://{i}");
                obs_props.insert(
                    "Content".into(),
                    json!({"_type": "Content", "value": asset}),
                );
                des_props.insert("AssetId".into(), json!(asset));
                des_props.insert("MeshData".into(), mesh);
                des_props.insert("PhysicsData".into(), phys);
            }
            if i < 80 {
                obs_props.insert("Transparency".into(), json!(0.25));
                if i < 40 {
                    des_props.insert("Transparency".into(), json!(0.5));
                }
            }
            base_instances.push(part_instance(
                &format!("p{i}"),
                "Block",
                class_name,
                Some(1),
                obs_props,
            ));
            desired_instances.push(part_instance(
                &format!("p{i}"),
                "Block",
                class_name,
                Some(1),
                des_props,
            ));
        }

        let obs_bytes = encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: base_instances.clone(),
        })
        .unwrap();
        let des_bytes = encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: desired_instances.clone(),
        })
        .unwrap();

        assert!(matches!(
            diff_v12_bulk_plain_properties(&obs_bytes, &obs_bytes, "Workspace").unwrap(),
            BulkDiffOutcome::Unchanged
        ));

        let corrupted_des = corrupt_pool_frames(&des_bytes);
        let corrupted_obs = corrupt_pool_frames(&obs_bytes);
        let outcome =
            diff_v12_bulk_plain_properties(&corrupted_des, &corrupted_obs, "Workspace").unwrap();
        let BulkDiffOutcome::Patch(patch) = outcome else {
            panic!("expected bulk patch");
        };
        assert_eq!(patch.service, "Workspace");
        assert_eq!(patch.instance_count, 80);
        assert_eq!(patch.field_count, 80);
        assert_eq!(patch.nodes.len(), 81);
        assert_eq!(patch.columns.len(), 1);
        assert_eq!(patch.columns[0].property_name, "Transparency");

        let mut pkg_obs = base_instances.clone();
        let mut pkg_des = desired_instances.clone();
        pkg_obs.push(part_instance(
            "pl",
            "PackageLink",
            "PackageLink",
            Some(1),
            Map::new(),
        ));
        pkg_des.push(part_instance(
            "pl",
            "PackageLink",
            "PackageLink",
            Some(1),
            Map::new(),
        ));
        let pkg_obs_bytes = encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: pkg_obs.clone(),
        })
        .unwrap();
        let pkg_des_bytes = encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: pkg_des.clone(),
        })
        .unwrap();
        let BulkDiffOutcome::Patch(pkg_patch) =
            diff_v12_bulk_plain_properties(&pkg_des_bytes, &pkg_obs_bytes, "Workspace").unwrap()
        else {
            panic!("expected editable package descendants to produce bulk patch");
        };
        assert_eq!(pkg_patch.package_targets.len(), 1);
        assert_eq!(pkg_patch.package_targets[0].path_segments[0], "Workspace");

        let mut pkg_mod_obs = pkg_obs.clone();
        pkg_mod_obs
            .last_mut()
            .unwrap()
            .properties
            .insert("ModifiedState".into(), json!(true));
        let mut pkg_mod_des = pkg_obs.clone();
        pkg_mod_des
            .last_mut()
            .unwrap()
            .properties
            .insert("ModifiedState".into(), json!(false));
        let pkg_mod_obs_bytes = encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: pkg_mod_obs,
        })
        .unwrap();
        let pkg_mod_des_only_bytes = encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: pkg_mod_des,
        })
        .unwrap();
        assert!(matches!(
            diff_v12_bulk_plain_properties(
                &pkg_mod_des_only_bytes,
                &pkg_mod_obs_bytes,
                "Workspace",
            )
            .unwrap(),
            BulkDiffOutcome::Unchanged
        ));
        let mut pkg_mod_and_part_des = pkg_des.clone();
        pkg_mod_and_part_des
            .last_mut()
            .unwrap()
            .properties
            .insert("ModifiedState".into(), json!(false));
        let pkg_mod_and_part_des_bytes = encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: pkg_mod_and_part_des,
        })
        .unwrap();
        let BulkDiffOutcome::Patch(pkg_mod_patch) = diff_v12_bulk_plain_properties(
            &pkg_mod_and_part_des_bytes,
            &pkg_mod_obs_bytes,
            "Workspace",
        )
        .unwrap() else {
            panic!("expected PackageLink.ModifiedState diff to be skipped during bulk patch");
        };
        assert_eq!(pkg_mod_patch.package_targets.len(), 1);
        assert_eq!(pkg_mod_patch.instance_count, pkg_patch.instance_count);
        assert_eq!(pkg_mod_patch.columns.len(), 1);
        assert_eq!(pkg_mod_patch.columns[0].property_name, "Transparency");

        let mut attr_des = desired_instances.clone();
        attr_des[2]
            .attributes
            .insert("Custom".into(), json!("value"));
        let attr_des_bytes = encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: attr_des,
        })
        .unwrap();
        let BulkDiffOutcome::Patch(attr_patch) =
            diff_v12_bulk_plain_properties(&attr_des_bytes, &obs_bytes, "Workspace").unwrap()
        else {
            panic!("expected bulk patch for attribute edit");
        };
        assert!(
            attr_patch
                .columns
                .iter()
                .any(|c| c.kind == BulkColumnKind::Attribute && c.property_name == "Custom")
        );

        let mut uid_obs = base_instances.clone();
        let mut uid_des = desired_instances.clone();
        uid_obs[2].properties.insert(
            UNIQUE_ID.into(),
            json!({"_type": "UniqueId", "value": "u1"}),
        );
        uid_obs[3].properties.insert(
            UNIQUE_ID.into(),
            json!({"_type": "UniqueId", "value": "u2"}),
        );
        uid_des[2].properties.insert(
            UNIQUE_ID.into(),
            json!({"_type": "UniqueId", "value": "u2"}),
        );
        uid_des[3].properties.insert(
            UNIQUE_ID.into(),
            json!({"_type": "UniqueId", "value": "u1"}),
        );
        let uid_obs_bytes = encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: uid_obs,
        })
        .unwrap();
        let uid_des_bytes = encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: uid_des,
        })
        .unwrap();
        assert!(matches!(
            diff_v12_bulk_plain_properties(&uid_des_bytes, &uid_obs_bytes, "Workspace").unwrap(),
            BulkDiffOutcome::Fallback
        ));
    }

    #[test]
    fn extract_and_patch_v12_bulk_old_values_round_trip() {
        let mut desired = vec![part_instance(
            "ws",
            "Workspace",
            "Workspace",
            None,
            Map::new(),
        )];
        desired.push(part_instance(
            "terrain",
            "Terrain",
            "Terrain",
            Some(0),
            Map::new(),
        ));
        desired.push(part_instance(
            "fld",
            "Folder",
            "Folder",
            Some(0),
            Map::new(),
        ));
        for i in 0..80 {
            let mut props = Map::new();
            if i % 4 == 0 {
                props.insert("MeshData".into(), csg_blob(i + 50, 4096));
            }
            if i < 40 {
                props.insert("Transparency".into(), json!(0.25));
            }
            desired.push(part_instance(
                &format!("p{i}"),
                "Part",
                if i % 4 == 0 { "UnionOperation" } else { "Part" },
                Some(2),
                props,
            ));
        }
        desired.push(part_instance(
            "pe",
            "Sparks",
            "ParticleEmitter",
            Some(2),
            Map::new(),
        ));

        let desired_bytes = encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: desired.clone(),
        })
        .unwrap();

        let corrupted_desired = corrupt_pool_frames(&desired_bytes);
        let outcome = extract_v12_bulk_properties_for_classes(
            &corrupted_desired,
            "Workspace",
            &[
                ("Part".into(), "Transparency".into()),
                ("UnionOperation".into(), "Transparency".into()),
                ("Terrain".into(), "Transparency".into()),
                ("Workspace".into(), "Gravity".into()),
            ],
        )
        .unwrap();
        let BulkExtractOutcome::Patch(extracted) = outcome else {
            panic!("expected zero-capture bulk extract patch");
        };
        assert_eq!(extracted.patch.instance_count, 82);
        assert_eq!(extracted.patch.field_count, 82);

        let mut updates: BTreeMap<String, Vec<(usize, Value)>> = BTreeMap::new();
        let mut expected = desired.clone();
        let mut prop_updates = Vec::new();
        let mut cframe_updates = Vec::new();
        let mut material_updates = Vec::new();
        for (row, inst) in expected.iter_mut().enumerate().skip(1) {
            if inst.class_name == "Part"
                || inst.class_name == "UnionOperation"
                || inst.class_name == "Terrain"
            {
                let old = json_number_f64(0.75);
                inst.properties.insert("Transparency".into(), old.clone());
                prop_updates.push((row, old));
            }
            if inst.class_name == "Part" {
                let cf = json!({
                    "_type": "CFrame",
                    "components": [1.0, 2.0, 3.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]
                });
                inst.properties.insert("CFrame".into(), cf.clone());
                cframe_updates.push((row, cf));
                let mat_wire = json!({
                    "_type": "EnumItem",
                    "enumType": "Material",
                    "name": "Neon",
                    "value": 288
                });
                let mat_canon = json!({
                    "_type": "EnumItem",
                    "name": "Neon"
                });
                inst.properties.insert("Material".into(), mat_canon);
                material_updates.push((row, mat_wire));
            }
        }
        updates.insert("Transparency".into(), prop_updates);
        updates.insert("CFrame".into(), cframe_updates);
        updates.insert("Material".into(), material_updates);

        let _ = patch_bulk_old_values_via_columns(&corrupted_desired, &updates).unwrap();
        let patched_bytes = patch_bulk_old_values_via_columns(&desired_bytes, &updates).unwrap();
        let decoded = decode_settings_bytecode(&patched_bytes).unwrap();
        assert_eq!(decoded.instances.len(), expected.len());
        for (got, want) in decoded.instances.iter().zip(&expected) {
            assert_eq!(got.properties, want.properties);
        }
    }

    #[test]
    fn bulk_attributes_tags_and_general_classes_round_trip() {
        let mut base = vec![part_instance(
            "ws",
            "Workspace",
            "Workspace",
            None,
            Map::new(),
        )];
        let mut desired = base.clone();

        for i in 0..40 {
            let mut obs_props = Map::new();
            let mut des_props = Map::new();
            obs_props.insert("StudsPerTileU".into(), json!(2.0));
            des_props.insert("StudsPerTileU".into(), json!(4.0));
            obs_props.insert("Tags".into(), json!(["KeepTag", "OldTag"]));
            des_props.insert("Tags".into(), json!(["KeepTag", "NewTag"]));
            let mut obs_inst = part_instance(
                &format!("t{i}"),
                &format!("Tex{i}"),
                "Texture",
                Some(0),
                obs_props,
            );
            obs_inst.attributes.insert("Mark".into(), json!(1));
            obs_inst.attributes.insert("DropMe".into(), json!("gone"));
            let mut des_inst = part_instance(
                &format!("t{i}"),
                &format!("Tex{i}"),
                "Texture",
                Some(0),
                des_props,
            );
            des_inst.attributes.insert("Mark".into(), json!(2));
            base.push(obs_inst);
            desired.push(des_inst);
        }
        for i in 0..30 {
            let mut obs_props = Map::new();
            let mut des_props = Map::new();
            obs_props.insert("Text".into(), json!("before"));
            des_props.insert("Text".into(), json!("after"));
            obs_props.insert(
                "Position".into(),
                json!({"_type": "UDim2", "xScale": 0.0, "xOffset": 10, "yScale": 0.0, "yOffset": 20}),
            );
            des_props.insert(
                "Position".into(),
                json!({"_type": "UDim2", "xScale": 0.5, "xOffset": 0, "yScale": 0.5, "yOffset": 0}),
            );
            base.push(part_instance(
                &format!("l{i}"),
                &format!("Lbl{i}"),
                "TextLabel",
                Some(0),
                obs_props,
            ));
            desired.push(part_instance(
                &format!("l{i}"),
                &format!("Lbl{i}"),
                "TextLabel",
                Some(0),
                des_props,
            ));
        }
        for i in 0..10 {
            let mut obs_props = Map::new();
            let mut des_props = Map::new();
            obs_props.insert(
                "CFrame".into(),
                json!({"_type": "CFrame", "components": [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]}),
            );
            des_props.insert(
                "CFrame".into(),
                json!({"_type": "CFrame", "components": [1.0, 2.0, 3.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]}),
            );
            base.push(part_instance(
                &format!("a{i}"),
                &format!("Att{i}"),
                "Attachment",
                Some(0),
                obs_props,
            ));
            desired.push(part_instance(
                &format!("a{i}"),
                &format!("Att{i}"),
                "Attachment",
                Some(0),
                des_props,
            ));
        }

        let obs_bytes = encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: base.clone(),
        })
        .unwrap();
        let des_bytes = encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: desired.clone(),
        })
        .unwrap();

        let BulkDiffOutcome::Patch(patch) =
            diff_v12_bulk_plain_properties(&des_bytes, &obs_bytes, "Workspace").unwrap()
        else {
            panic!(
                "expected bulk patch for textures, text labels, attachments, attributes, and tags"
            );
        };
        assert_eq!(patch.instance_count, 80);
        assert!(
            patch
                .columns
                .iter()
                .any(|c| c.kind == BulkColumnKind::Property && c.property_name == "StudsPerTileU")
        );
        assert!(
            patch
                .columns
                .iter()
                .any(|c| c.kind == BulkColumnKind::Property && c.property_name == "Text")
        );
        assert!(
            patch
                .columns
                .iter()
                .any(|c| c.kind == BulkColumnKind::Property && c.property_name == "Position")
        );
        assert!(
            patch
                .columns
                .iter()
                .any(|c| c.kind == BulkColumnKind::Property && c.property_name == "CFrame")
        );
        assert!(
            patch
                .columns
                .iter()
                .any(|c| c.kind == BulkColumnKind::Attribute && c.property_name == "Mark")
        );
        assert!(
            patch
                .columns
                .iter()
                .any(|c| c.kind == BulkColumnKind::Attribute && c.property_name == "DropMe")
        );
        assert!(
            patch
                .columns
                .iter()
                .any(|c| c.kind == BulkColumnKind::Tag && c.property_name == "NewTag")
        );
        assert!(
            patch
                .columns
                .iter()
                .any(|c| c.kind == BulkColumnKind::Tag && c.property_name == "OldTag")
        );

        let edited = [EditedValues {
            names: ["Text".into(), "@Mark".into()].into(),
            ids: (0..10)
                .flat_map(|i| [format!("t{i}"), format!("l{i}")])
                .collect(),
        }];
        for (elsewhere, renamed) in [(false, false), (true, false), (true, true)] {
            let mut studio = base.clone();
            if elsewhere {
                studio.insert(1, part_instance("new", "New", "Part", Some(0), Map::new()));
                studio[80].name = "Moved".into();
            }
            if renamed {
                studio[2].name = "Moved".into();
            }
            let studio = encode_settings_bytecode(&SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances: studio,
            })
            .unwrap();
            let given =
                diff_v12_bulk_paired(&des_bytes, &studio, "Workspace", None, &edited).unwrap();
            match given {
                BulkDiffOutcome::Patch(patch) => {
                    let columns = (patch.columns.iter())
                        .map(|column| (column.property_name.as_str(), column.rows.len()))
                        .collect::<Vec<_>>();
                    assert_eq!(columns, [("Text", 10), ("Mark", 10)]);
                    assert!(!renamed);
                }
                BulkDiffOutcome::Fallback => assert!(renamed),
                _ => panic!("an edit goes as a patch or not at all"),
            }
        }

        let BulkExtractOutcome::Patch(extracted) = extract_v12_bulk_properties_for_classes(
            &des_bytes,
            "Workspace",
            &[
                ("Texture".into(), "@attributes".into()),
                ("Texture".into(), "@tag:NewTag".into()),
                ("TextLabel".into(), "Text".into()),
                ("TextLabel".into(), "Position".into()),
                ("Attachment".into(), "CFrame".into()),
            ],
        )
        .unwrap() else {
            panic!("expected zero-capture extract for attributes, tags, TextLabel, Attachment");
        };
        assert_eq!(extracted.patch.instance_count, 80);
        assert!(
            extracted
                .patch
                .columns
                .iter()
                .any(|c| c.kind == BulkColumnKind::AttributesReplace)
        );
        assert!(
            extracted
                .patch
                .columns
                .iter()
                .any(|c| c.kind == BulkColumnKind::Tag && c.property_name == "NewTag")
        );
        assert!(
            extracted
                .patch
                .columns
                .iter()
                .any(|c| c.kind == BulkColumnKind::Property && c.property_name == "Text")
        );
    }

    #[test]
    fn bulk_raw_equality_respects_f32_byte_color_and_rotation_rules() {
        let mut obs = vec![part_instance(
            "ws",
            "Workspace",
            "Workspace",
            None,
            Map::new(),
        )];
        let mut des = obs.clone();
        let angle = 5e-5_f64;
        let (c, s) = (angle.cos(), angle.sin());
        for i in 0..20 {
            let mut op = Map::new();
            let mut dp = Map::new();
            op.insert(
                "Size".into(),
                json!({"_type": "Vector3", "x": 4.0, "y": 1.0, "z": 2.0}),
            );
            dp.insert(
                "Size".into(),
                json!({"_type": "Vector3", "x": 4.00005, "y": 1.0, "z": 2.0}),
            );
            op.insert(
                "CFrame".into(),
                json!({"_type": "CFrame", "components": [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]}),
            );
            dp.insert(
                "CFrame".into(),
                json!({"_type": "CFrame", "components": [0.0, 0.0, 0.0, c, -s, 0.0, s, c, 0.0, 0.0, 0.0, 1.0]}),
            );
            op.insert(
                "Color".into(),
                json!({"_type": "Color3", "r": 77.0 / 255.0, "g": 0.0, "b": 0.0}),
            );
            dp.insert(
                "Color".into(),
                json!({"_type": "Color3", "r": 0.3, "g": 0.0, "b": 0.0}),
            );
            obs.push(part_instance(
                &format!("p{i}"),
                &format!("P{i}"),
                "Part",
                Some(0),
                op,
            ));
            des.push(part_instance(
                &format!("p{i}"),
                &format!("P{i}"),
                "Part",
                Some(0),
                dp,
            ));

            let mut ol = Map::new();
            let mut dl = Map::new();
            ol.insert(
                "Color".into(),
                json!({"_type": "Color3", "r": 0.5, "g": 0.5, "b": 0.5}),
            );
            dl.insert(
                "Color".into(),
                json!({"_type": "Color3", "r": 0.50005, "g": 0.5, "b": 0.5}),
            );
            obs.push(part_instance(
                &format!("l{i}"),
                &format!("L{i}"),
                "PointLight",
                Some(0),
                ol,
            ));
            des.push(part_instance(
                &format!("l{i}"),
                &format!("L{i}"),
                "PointLight",
                Some(0),
                dl,
            ));
        }
        let obs_bytes = encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: obs,
        })
        .unwrap();
        let des_bytes = encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: des,
        })
        .unwrap();
        let BulkDiffOutcome::Patch(patch) =
            diff_v12_bulk_plain_properties(&des_bytes, &obs_bytes, "Workspace").unwrap()
        else {
            panic!("expected sub-1e-4 edits to produce bulk patch");
        };
        assert_eq!(patch.instance_count, 40);
        let size_col = patch
            .columns
            .iter()
            .find(|c| c.property_name == "Size")
            .expect("Size column");
        assert_eq!(size_col.rows.len(), 20);
        let cf_col = patch
            .columns
            .iter()
            .find(|c| c.property_name == "CFrame")
            .expect("CFrame column");
        assert_eq!(cf_col.rows.len(), 20);
        let color_col = patch
            .columns
            .iter()
            .find(|c| c.property_name == "Color")
            .expect("PointLight float Color column");
        assert_eq!(color_col.rows.len(), 20);
    }

    #[test]
    fn zero_capture_emits_model_assertions_and_rejects_joints() {
        let mut instances = vec![
            part_instance("ws", "Workspace", "Workspace", None, Map::new()),
            part_instance("m1", "M1", "Model", Some(0), {
                let mut m = Map::new();
                m.insert("Scale".into(), json!(1.5));
                m.insert(
                    "WorldPivot".into(),
                    json!({"_type": "CFrame", "components": [1.0, 2.0, 3.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]}),
                );
                m
            }),
        ];
        for i in 0..10 {
            let mut p = Map::new();
            p.insert(
                "Size".into(),
                json!({"_type": "Vector3", "x": 4.0, "y": 1.0, "z": 2.0}),
            );
            instances.push(part_instance(
                &format!("p{i}"),
                &format!("P{i}"),
                "Part",
                Some(1),
                p,
            ));
        }
        let bytes = encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances,
        })
        .unwrap();
        let BulkExtractOutcome::Patch(extracted) = extract_v12_bulk_properties_for_classes(
            &bytes,
            "Workspace",
            &[("Part".into(), "Size".into())],
        )
        .unwrap() else {
            panic!("expected extract patch with model assertions");
        };
        assert_eq!(extracted.patch.field_count, 10);
        assert!(matches!(
            extracted.patch.columns[0].kind,
            BulkColumnKind::AssertModelScale | BulkColumnKind::AssertModelPivot
        ));
        assert!(
            extracted
                .patch
                .columns
                .iter()
                .any(|c| c.kind == BulkColumnKind::AssertModelScale && c.property_name == "Scale")
        );
        assert!(
            extracted
                .patch
                .columns
                .iter()
                .any(|c| c.kind == BulkColumnKind::AssertModelPivot
                    && c.property_name == "WorldPivot")
        );

        let outcome = extract_v12_bulk_properties_for_classes(
            &bytes,
            "Workspace",
            &[("WeldConstraint".into(), "Enabled".into())],
        )
        .unwrap();
        assert!(matches!(outcome, BulkExtractOutcome::Fallback));
    }

    #[test]
    fn matching_rows_by_column_hash_handles_cframes_refs_and_permutations() {
        let mut desired = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: Vec::new(),
        };
        desired.instances.push(SettingsBytecodeInstance::new(
            "ws".to_string(),
            "Workspace".to_string(),
            "Workspace".to_string(),
            None,
        ));
        let mut part_a = SettingsBytecodeInstance::new(
            "a".to_string(),
            "A".to_string(),
            "Part".to_string(),
            Some(0),
        );
        part_a.properties.insert(
            "CFrame".to_string(),
            json!({"_type": "CFrame", "components": [1.0, 2.0, 3.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]}),
        );
        let mut part_b = SettingsBytecodeInstance::new(
            "b".to_string(),
            "B".to_string(),
            "Part".to_string(),
            Some(0),
        );
        part_b
            .properties
            .insert("Transparency".to_string(), json!(0.25));
        let mut weld = SettingsBytecodeInstance::new(
            "w".to_string(),
            "W".to_string(),
            "WeldConstraint".to_string(),
            Some(1),
        );
        weld.properties.insert(
            "Part0".to_string(),
            json!({"_type": "Ref", "settingsId": "a"}),
        );
        weld.properties.insert(
            "Part1".to_string(),
            json!({"_type": "Ref", "settingsId": "b"}),
        );
        desired.instances.push(part_a.clone());
        desired.instances.push(part_b.clone());
        desired.instances.push(weld.clone());

        let mut observed = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: Vec::new(),
        };
        observed.instances.push(desired.instances[0].clone());
        let mut obs_b = part_b.clone();
        obs_b
            .properties
            .insert("Transparency".to_string(), json!(0.75));
        observed.instances.push(obs_b);
        observed.instances.push(part_a.clone());
        let mut obs_w = weld.clone();
        obs_w.parent_index = Some(2);
        observed.instances.push(obs_w);

        let d_bytes = crate::settings::bytecode::encode_settings_bytecode(&desired).unwrap();
        let o_bytes = crate::settings::bytecode::encode_settings_bytecode(&observed).unwrap();
        let places = [0, 2, 1, 3];
        let origins = [0, 2, 1, 3];
        let by_order = [false; 4];
        let d_store = BlockStore::open(&d_bytes).unwrap();
        let o_store = BlockStore::open(&o_bytes).unwrap();
        let matched = matching_rows_by_column_hash_stores(
            (&d_store, &o_store),
            (&desired.instances, &observed.instances),
            (&places, &origins, &by_order),
            None,
            &[],
        )
        .unwrap()
        .expect("column hash matches");
        assert!(!matched[0], "root is always materialized");
        assert!(matched[1], "permuted Part A with CFrame matches");
        assert!(!matched[2], "edited Part B does not match");
        assert!(
            matched[3],
            "permuted WeldConstraint with remapped refs matches"
        );
    }

    #[test]
    fn a_given_id_tells_an_instance_that_moved_or_has_another_name() {
        let row = |id: &str, name: &str, class: &str, parent| {
            SettingsBytecodeInstance::new(id.into(), name.into(), class.into(), parent)
        };
        let store = |instances: Vec<_>| {
            let version = SETTINGS_BINARY_VERSION;
            encode_settings_bytecode(&SettingsBytecode { version, instances }).unwrap()
        };
        let set = |of: usize| {
            vec![
                row("root", "Workspace", "Workspace", None),
                row("set", "Set", "Folder", Some(0)),
                row("other", "Other", "Folder", Some(0)),
                row("1", "Item", "Model", Some(1)),
                row("2", "Item", "Model", Some(of)),
            ]
        };
        let mut renamed = set(1);
        renamed[4].name = "Second".into();
        for files in [set(2), renamed] {
            let [files, studio] = [store(files), store(set(1))];
            let given = diff_v12_bulk_paired(&files, &studio, "Workspace", None, &[]).unwrap();
            let BulkDiffOutcome::Hybrid(delta) = given else {
                panic!("both hold the same instances");
            };
            let all = [0, 1, 2, 3, 4].map(Some);
            assert_eq!(delta.obs_to_des, all);
        }
    }

    #[test]
    fn bulk_diff_allows_editable_package_descendants_and_records_package_targets() {
        let mut desired = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![
                SettingsBytecodeInstance::new(
                    "ws".into(),
                    "Workspace".into(),
                    "Workspace".into(),
                    None,
                ),
                SettingsBytecodeInstance::new(
                    "pkg".into(),
                    "PkgModel".into(),
                    "Model".into(),
                    Some(0),
                ),
                SettingsBytecodeInstance::new(
                    "link".into(),
                    "PackageLink".into(),
                    "PackageLink".into(),
                    Some(1),
                ),
                SettingsBytecodeInstance::new(
                    "part".into(),
                    "Inside".into(),
                    "Part".into(),
                    Some(1),
                ),
            ],
        };
        desired.instances[3]
            .properties
            .insert("Transparency".into(), json!(0.5));
        let mut observed = desired.clone();
        observed.instances[3]
            .properties
            .insert("Transparency".into(), json!(0.0));

        let d_bytes = encode_settings_bytecode(&desired).unwrap();
        let o_bytes = encode_settings_bytecode(&observed).unwrap();
        match diff_v12_bulk_plain_properties(&d_bytes, &o_bytes, "Workspace").unwrap() {
            BulkDiffOutcome::Patch(patch) => {
                assert_eq!(patch.instance_count, 1);
                assert_eq!(
                    patch.package_targets,
                    vec![BulkPackageTarget {
                        path_segments: vec!["Workspace".into(), "PkgModel".into()],
                        path_ordinals: vec![1, 1],
                    }]
                );
            }
            _ => panic!("expected editable package descendant to produce bulk patch"),
        }

        let mut link_only_desired = desired.clone();
        link_only_desired.instances[2]
            .properties
            .insert("AutoUpdate".into(), json!(true));
        let mut link_only_observed = desired;
        link_only_observed.instances[2]
            .properties
            .insert("AutoUpdate".into(), json!(false));
        let bd = encode_settings_bytecode(&link_only_desired).unwrap();
        let bo = encode_settings_bytecode(&link_only_observed).unwrap();
        assert!(matches!(
            diff_v12_bulk_plain_properties(&bd, &bo, "Workspace").unwrap(),
            BulkDiffOutcome::Unchanged
        ));
    }

    #[test]
    fn a_value_goes_ahead_of_those_it_changes() {
        let row = |class: &str, parent, values: &[(&str, Value)]| {
            let mut row =
                SettingsBytecodeInstance::new(class.into(), class.into(), class.into(), parent);
            let values = values
                .iter()
                .map(|(name, value)| (name.to_string(), value.clone()));
            row.properties.extend(values);
            row
        };
        let kind = |name: &str| json!({"_type": "EnumItem", "enumType": "MeshType", "name": name});
        let place = |health: f64, id: &str, shape: &str| SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![
                row("Workspace", None, &[]),
                row(
                    "Humanoid",
                    Some(0),
                    &[("Health", json!(health)), ("MaxHealth", json!(health))],
                ),
                row(
                    "SpecialMesh",
                    Some(0),
                    &[("MeshId", json!(id)), ("MeshType", kind(shape))],
                ),
            ],
        };
        let store = |place: SettingsBytecode| encode_settings_bytecode(&place).unwrap();
        let observed = store(place(100.0, "rbxassetid://1", "Head"));
        // Each row: what the files hold, the columns, and whether the mesh is left.
        for (id, shape, columns, is_left) in [
            (
                "rbxassetid://1",
                "Brick",
                &["MaxHealth", "Health", "MeshType"][..],
                false,
            ),
            ("rbxassetid://2", "Brick", &["MaxHealth", "Health"], true),
        ] {
            let desired = store(place(500.0, id, shape));
            let outcome = diff_v12_bulk_plain_properties(&desired, &observed, "Workspace").unwrap();
            let (patch, left) = match outcome {
                BulkDiffOutcome::Patch(patch) => (patch, Vec::new()),
                BulkDiffOutcome::Hybrid(hybrid) => {
                    assert!(hybrid.bulk_handled_on_extra.is_empty());
                    (hybrid.patch.unwrap(), hybrid.extra_desired_rows)
                }
                _ => panic!("no patch"),
            };
            let named = patch.columns.iter().map(|column| &column.property_name);
            assert_eq!(named.collect::<Vec<_>>(), columns);
            assert_eq!(left == [2], is_left);
        }
    }

    /// What a joint holds and where go to Studio together: a column would turn
    /// the joint while it still holds the part it had before.
    #[test]
    fn a_joint_that_gets_another_part_keeps_its_place_beside_it() {
        let row = |id: &str, class: &str, values: &[(&str, Value)]| {
            let parent = (id != "ws").then_some(0);
            let mut row = SettingsBytecodeInstance::new(id.into(), id.into(), class.into(), parent);
            let values = values.iter().cloned();
            row.properties
                .extend(values.map(|(name, value)| (name.to_string(), value)));
            row
        };
        let part = |id: &str| json!({"_type": "Ref", "settingsId": id});
        let at = |x: f64| json!({"_type": "CFrame", "components": [x, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]});
        let store = |held: &str, x: f64| {
            let parts = ["torso", "left", "right"].map(|id| row(id, "Part", &[("CFrame", at(x))]));
            let joint = [
                ("Part0", part("torso")),
                ("Part1", part(held)),
                ("C0", at(x)),
                ("C1", at(x)),
                ("Enabled", json!(x == 0.0)),
            ];
            let mut instances = vec![row("ws", "Workspace", &[])];
            instances.extend(parts);
            instances.push(row("waist", "Motor6D", &joint));
            encode_settings_bytecode(&SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances,
            })
            .unwrap()
        };
        for (held, columns, left) in [
            ("left", &["C0", "C1", "CFrame", "Enabled"][..], &[][..]),
            ("right", &["CFrame"], &[4]),
        ] {
            let outcome =
                diff_v12_bulk_plain_properties(&store(held, 2.0), &store("left", 0.0), "Workspace");
            let (patch, rows) = match outcome.unwrap() {
                BulkDiffOutcome::Patch(patch) => (patch, Vec::new()),
                BulkDiffOutcome::Hybrid(hybrid) => {
                    assert!(hybrid.bulk_handled_on_extra.is_empty(), "{held}");
                    (hybrid.patch.unwrap(), hybrid.extra_desired_rows)
                }
                _ => panic!("no patch"),
            };
            let named = patch.columns.iter().map(|column| &column.property_name);
            let mut named = named.collect::<Vec<_>>();
            named.sort();
            assert_eq!(named, columns, "{held}");
            assert_eq!(rows, left, "{held}");
        }
    }

    #[test]
    fn hybrid_diff_routes_session_lock_to_fallback_and_camera_source_unresolved_to_extra() {
        let mut d_doc = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![SettingsBytecodeInstance::new(
                "ws".into(),
                "Workspace".into(),
                "Workspace".into(),
                None,
            )],
        };
        for i in 1..=4 {
            let mut p = SettingsBytecodeInstance::new(
                format!("p{i}"),
                format!("P{i}"),
                "Part".into(),
                Some(0),
            );
            p.properties.insert("Transparency".into(), json!(0.0));
            d_doc.instances.push(p);
        }
        d_doc.instances.push(SettingsBytecodeInstance::new(
            "cam".into(),
            "Camera".into(),
            "Camera".into(),
            Some(0),
        ));
        d_doc.instances.push(SettingsBytecodeInstance::new(
            "lock".into(),
            "__Renium_SessionLock".into(),
            "Folder".into(),
            Some(0),
        ));
        d_doc.instances.push(SettingsBytecodeInstance::new(
            "scr".into(),
            "S".into(),
            "Script".into(),
            Some(0),
        ));
        let mut o_doc = d_doc.clone();
        for i in 1..=4 {
            o_doc.instances[i]
                .properties
                .insert("Transparency".into(), json!(0.5));
        }
        // SessionLock attribute diff must always force full Fallback.
        o_doc.instances[6]
            .attributes
            .insert("Holder".into(), json!("other"));
        let d_bytes = encode_settings_bytecode(&d_doc).unwrap();
        let o_bytes = encode_settings_bytecode(&o_doc).unwrap();
        assert!(matches!(
            diff_v12_bulk_plain_properties(&d_bytes, &o_bytes, "Workspace").unwrap(),
            BulkDiffOutcome::Fallback
        ));

        // Camera, Script.Source, and Archivable route to Hybrid extra.
        o_doc.instances[6].attributes.clear();
        o_doc.instances[5]
            .properties
            .insert("FieldOfView".into(), json!(90.0));
        o_doc.instances[7]
            .properties
            .insert("Source".into(), json!("print(1)"));
        o_doc.instances[1]
            .properties
            .insert("Archivable".into(), json!(false));
        let o_bytes = encode_settings_bytecode(&o_doc).unwrap();
        let BulkDiffOutcome::Hybrid(hybrid) =
            diff_v12_bulk_plain_properties(&d_bytes, &o_bytes, "Workspace").unwrap()
        else {
            panic!("expected Hybrid outcome for Camera, Source, and Archivable");
        };
        assert!(hybrid.extra_desired_rows.contains(&1));
        assert!(hybrid.extra_desired_rows.contains(&5));
        assert!(hybrid.extra_desired_rows.contains(&7));

        // Differing pooled markers and unresolved defaults route to Hybrid extra.
        let mut marker_d = d_doc.clone();
        let big_a = "A".repeat(4096);
        let big_b = "B".repeat(4096);
        marker_d.instances[7]
            .properties
            .insert("Source".into(), json!(big_a));
        marker_d.instances.push(SettingsBytecodeInstance::new(
            "mdl".into(),
            "M".into(),
            "Model".into(),
            Some(0),
        ));
        let mut marker_o = marker_d.clone();
        for i in 1..=4 {
            marker_o.instances[i]
                .properties
                .insert("Transparency".into(), json!(0.5));
        }
        marker_o.instances[7]
            .properties
            .insert("Source".into(), json!(big_b));
        marker_o.instances[8]
            .properties
            .insert("Scale".into(), json!(1.5));
        let md_bytes = encode_settings_bytecode(&marker_d).unwrap();
        let mo_bytes = encode_settings_bytecode(&marker_o).unwrap();
        let BulkDiffOutcome::Hybrid(marker_hybrid) =
            diff_v12_bulk_plain_properties(&md_bytes, &mo_bytes, "Workspace").unwrap()
        else {
            panic!("expected Hybrid outcome for pooled marker and unresolved default");
        };
        assert!(marker_hybrid.extra_desired_rows.contains(&7));
        assert!(marker_hybrid.extra_desired_rows.contains(&8));

        // Class change on a matched UniqueId must fall back to full reconciliation.
        let mut class_d = d_doc.clone();
        for i in 1..=4 {
            class_d.instances[i].properties.insert(
                "UniqueId".into(),
                json!({"_type": "UniqueId", "value": format!("{:032x}", i + 500)}),
            );
        }
        let mut class_o = class_d.clone();
        for i in 1..=4 {
            class_o.instances[i]
                .properties
                .insert("Transparency".into(), json!(0.5));
        }
        class_o.instances[1].class_name = "WedgePart".into();
        let cd_bytes = encode_settings_bytecode(&class_d).unwrap();
        let co_bytes = encode_settings_bytecode(&class_o).unwrap();
        assert!(matches!(
            diff_v12_bulk_plain_properties(&cd_bytes, &co_bytes, "Workspace").unwrap(),
            BulkDiffOutcome::Fallback
        ));

        // Class change without UniqueId at the same parent and name must also fall back.
        let mut no_uid_o = d_doc.clone();
        for i in 1..=4 {
            no_uid_o.instances[i]
                .properties
                .insert("Transparency".into(), json!(0.5));
        }
        no_uid_o.instances[1].class_name = "WedgePart".into();
        let nu_bytes = encode_settings_bytecode(&no_uid_o).unwrap();
        assert!(matches!(
            diff_v12_bulk_plain_properties(&d_bytes, &nu_bytes, "Workspace").unwrap(),
            BulkDiffOutcome::Fallback
        ));

        let mut terrain_d = d_doc.clone();
        let mut terrain = SettingsBytecodeInstance::new(
            "ter".into(),
            "Terrain".into(),
            "Terrain".into(),
            Some(0),
        );
        terrain.properties.insert(
            "SmoothGrid".into(),
            json!({"_type": "BinaryString", "base64": "AQV4"}),
        );
        terrain_d.instances.push(terrain);
        let mut terrain_o = terrain_d.clone();
        let last = terrain_o.instances.len() - 1;
        terrain_o.instances[last].properties.insert(
            "SmoothGrid".into(),
            json!({"_type": "BinaryString", "base64": "AQV5"}),
        );
        let td_bytes = encode_settings_bytecode(&terrain_d).unwrap();
        let to_bytes = encode_settings_bytecode(&terrain_o).unwrap();
        let BulkDiffOutcome::Hybrid(terrain_hybrid) =
            diff_v12_bulk_plain_properties(&td_bytes, &to_bytes, "Workspace").unwrap()
        else {
            panic!("expected delta-only Hybrid outcome for Terrain-only edit");
        };
        assert!(terrain_hybrid.patch.is_none());
        assert_eq!(terrain_hybrid.extra_desired_rows, vec![last]);
        assert_eq!(terrain_hybrid.extra_observed_rows, vec![last]);
    }

    #[test]
    fn bulk_diff_supports_content_id_strings_and_rejects_ref_content_id() {
        assert!(is_bulk_plain_value_eligible(
            &json!({"_type": "ContentId", "value": "rbxassetid://12345"})
        ));
        assert!(!is_bulk_plain_value_eligible(
            &json!({"_type": "ContentId", "value": {"_type": "Ref", "settingsId": "1"}})
        ));
        let db = rbx_reflection_database::get().unwrap();
        assert!(is_bulk_plain_property_class_eligible(
            db,
            "Workspace",
            "Sound",
            "SoundId"
        ));
        // Both sides know the same ones that go ahead of others.
        let plugin = include_str!("../../../plugin_ws_bridge/BridgeFollowers.module.luau");
        let table = plugin.split_once("local BESIDE").unwrap().1;
        let table = table
            .split_once("= {")
            .unwrap()
            .1
            .split_once("\n}")
            .unwrap()
            .0;
        let pairs = (table.trim().lines()).flat_map(|row| {
            let (name, classes) = row.trim().split_once(" = ").unwrap();
            let along = classes.split('"').skip(1).step_by(2);
            along.map(move |along| (name, along))
        });
        let pairs = pairs.collect::<std::collections::BTreeSet<_>>();
        assert_eq!(pairs.into_iter().collect::<Vec<_>>(), LEADING);
    }

    #[test]
    fn scalar_string_block_patch_does_not_leak_pool_markers_for_long_untouched_strings() {
        let long_text = "L".repeat(320);
        let mut doc = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![
                SettingsBytecodeInstance::new(
                    "rs".into(),
                    "ReplicatedStorage".into(),
                    "ReplicatedStorage".into(),
                    None,
                ),
                SettingsBytecodeInstance::new(
                    "s1".into(),
                    "Long".into(),
                    "StringValue".into(),
                    Some(0),
                ),
                SettingsBytecodeInstance::new(
                    "s2".into(),
                    "Short".into(),
                    "StringValue".into(),
                    Some(0),
                ),
            ],
        };
        doc.instances[1]
            .properties
            .insert("Value".into(), json!(long_text));
        doc.instances[2]
            .properties
            .insert("Value".into(), json!("new"));
        let base_bytes = encode_settings_bytecode(&doc).unwrap();
        let mut updates = BTreeMap::new();
        updates.insert("Value".to_string(), vec![(2, json!("old"))]);
        let patched = patch_bulk_old_values_via_columns(&base_bytes, &updates).unwrap();
        let decoded = crate::settings::bytecode::decode_settings_bytecode(&patched).unwrap();
        assert_eq!(decoded.instances[1].properties["Value"], json!(long_text));
        assert_eq!(decoded.instances[2].properties["Value"], json!("old"));
        let store = BlockStore::open(&patched).unwrap();
        for b in 0..store.blocks.len() {
            let open = store.open_block(b).unwrap();
            for s in &open.strings {
                if let BlockString::Own(text) = s {
                    assert!(
                        !holds_marker(&Value::String(text.clone())),
                        "own string leaked pool marker: {text}"
                    );
                }
            }
        }
    }

    #[test]
    fn old_value_patch_writes_a_long_string_through_the_whole_store() {
        let long_text = "x".repeat(400);
        let mut doc = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![
                SettingsBytecodeInstance::new(
                    "sg".into(),
                    "StarterGui".into(),
                    "StarterGui".into(),
                    None,
                ),
                SettingsBytecodeInstance::new(
                    "l1".into(),
                    "LongLabel".into(),
                    "TextLabel".into(),
                    Some(0),
                ),
                SettingsBytecodeInstance::new(
                    "l2".into(),
                    "ShortLabel".into(),
                    "TextLabel".into(),
                    Some(0),
                ),
            ],
        };
        doc.instances[1]
            .properties
            .insert("Text".into(), json!(long_text));
        doc.instances[2]
            .properties
            .insert("Text".into(), json!("before"));
        let bytes = encode_settings_bytecode(&doc).unwrap();
        let older = "y".repeat(500);
        let mut updates = BTreeMap::new();
        updates.insert("Text".to_string(), vec![(2, json!(older))]);
        let patched = patch_bulk_old_values_via_columns(&bytes, &updates).unwrap();
        let decoded = decode_settings_bytecode(&patched).unwrap();
        assert_eq!(decoded.instances[1].properties["Text"], json!(long_text));
        assert_eq!(decoded.instances[2].properties["Text"], json!(older));
        assert_eq!(BlockStore::open(&patched).unwrap().pool.len(), 2);
    }

    #[test]
    fn history_patch_preserves_enum_item_inside_attributes_replace() {
        let mut instances = vec![
            part_instance("ws", "Workspace", "Workspace", None, Map::new()),
            part_instance("p1", "P1", "Part", Some(0), Map::new()),
        ];
        instances[1].attributes.insert("Kind".into(), json!("new"));
        let base_bytes = encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances,
        })
        .unwrap();
        let rows_b64 = base64::encode(1_u32.to_le_bytes());
        let indices_b64 = base64::encode(0_u32.to_le_bytes());
        let old_cols = vec![json!({
            "kind": "attributes_replace",
            "propertyName": "@attributes",
            "encoding": "indexed",
            "count": 1,
            "rows": rows_b64,
            "palette": [{
                "Mat": {
                    "_type": "EnumItem",
                    "enumType": "Enum.Material",
                    "name": "Plastic"
                },
                "RBX_Ignore": 1
            }],
            "indices": indices_b64,
        })];
        let patched = patch_v12_bulk_old_value_columns(&base_bytes, &old_cols, &[1]).unwrap();
        let decoded = decode_settings_bytecode(&patched).unwrap();
        let mat = decoded.instances[1]
            .attributes
            .get("Mat")
            .expect("EnumItem attribute preserved");
        assert_eq!(mat.get("enumType"), Some(&json!("Enum.Material")));
        assert_eq!(mat.get("name"), Some(&json!("Plastic")));
        assert!(!decoded.instances[1].attributes.contains_key("RBX_Ignore"));
    }

    /// Commands of several projects ask for the same tree at once where their
    /// stores hold the same instances, each on a thread of the shared pool.
    #[test]
    fn projects_with_the_same_instances_never_wait_for_each_other() {
        let instances = (0..2_000).map(|row| {
            let parent = (row > 0).then_some(0);
            part_instance(&row.to_string(), "Part", "Part", parent, Map::new())
        });
        let structure = Arc::new(SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: instances.collect(),
        });
        let (told, done) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build();
            let pool = pool.unwrap();
            for round in 0..200 {
                let tree = HeldTree::new((round, 0, [0; 16]), Arc::clone(&structure));
                std::thread::scope(|projects| {
                    for _ in 0..8 {
                        projects.spawn(|| pool.install(|| assert!(tree.topology().is_some())));
                    }
                });
            }
            told.send(()).unwrap();
        });
        let done = done.recv_timeout(std::time::Duration::from_secs(60));
        done.expect("the commands wait for each other");
    }
}
