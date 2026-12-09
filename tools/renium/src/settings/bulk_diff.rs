use std::collections::{BTreeMap, BTreeSet};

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
    EditorBulkPropertyPatch,
};
use crate::settings::equivalence::{
    reconciliation_property_is_derived, reconciliation_property_values_equal,
};

type PropertyGroupSlice<'a> = (u8, usize, &'a [u8]);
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
    #[cfg(any(windows, target_os = "macos", test))]
    AttributesReplace(usize, serde_json::Map<String, Value>),
    Tag(usize, String, bool),
}

impl BulkEdit {
    fn row(&self) -> usize {
        match self {
            Self::Property(r, _, _) | Self::Attribute(r, _, _) | Self::Tag(r, _, _) => *r,
            #[cfg(any(windows, target_os = "macos", test))]
            Self::AttributesReplace(r, _) => *r,
        }
    }
}

const MAX_HYBRID_EXTRA_ROWS: usize = 256;

enum BlockResult {
    Fallback,
    Edits(Vec<BulkEdit>, Vec<(usize, usize)>),
}

struct BulkDiffContext<'a> {
    desired: &'a BlockStore<'a>,
    observed: &'a BlockStore<'a>,
    desired_rows: &'a [SettingsBytecodeInstance],
    obs_to_des_opt: Vec<Option<usize>>,
    is_twin: &'a [bool],
    database: &'a ReflectionDatabase<'a>,
    service: &'a str,
}

pub(crate) struct BulkHybridDelta {
    pub(crate) patch: EditorBulkPropertyPatch,
    pub(crate) extra_desired_rows: Vec<usize>,
    pub(crate) extra_observed_rows: Vec<usize>,
    /// `(observed_row, property_name)` entries on rows materialized by the hybrid
    /// delta (both `extra_observed_rows` and their namesake siblings) whose plain
    /// property values `patch` already writes, so `prepare_hybrid_bulk_delta`
    /// syncs `previous` and omits duplicate delta writes or resets.
    pub(crate) bulk_handled_on_extra: Vec<(usize, String)>,
    pub(crate) obs_to_des: Vec<Option<usize>>,
    pub(crate) desired_skeleton: Vec<SettingsBytecodeInstance>,
    pub(crate) observed_skeleton: Vec<SettingsBytecodeInstance>,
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

fn push_hybrid_extra(extra: &mut Vec<(usize, usize)>, pair: (usize, usize)) -> bool {
    if !extra.contains(&pair) {
        if extra.len() >= MAX_HYBRID_EXTRA_ROWS {
            return false;
        }
        extra.push(pair);
    }
    true
}

struct CachedStoreTopology {
    key: (usize, usize, [u8; 16]),
    rows: Vec<SettingsBytecodeInstance>,
    sibling_ordinals: Vec<u32>,
    package_root_of: Vec<Option<usize>>,
    is_twin: Vec<bool>,
}

type SingleStoreTopology = (Vec<u32>, Vec<Option<usize>>, Vec<bool>);

fn compute_single_store_topology(rows: &[SettingsBytecodeInstance]) -> Option<SingleStoreTopology> {
    let row_count = rows.len();
    let mut sibling_ordinals = vec![1_u32; row_count];
    let mut name_counts: AHashMap<(Option<usize>, &str), u32> = AHashMap::with_capacity(row_count);
    let mut twin_first: AHashMap<(Option<usize>, &str, &str), usize> =
        AHashMap::with_capacity(row_count);
    let mut is_twin = vec![false; row_count];
    let mut is_package_root = vec![false; row_count];
    for (index, row) in rows.iter().enumerate() {
        if index > 0 && row.parent_index.is_none() {
            return None;
        }
        if let Some(parent) = row.parent_index {
            let entry = name_counts
                .entry((Some(parent), row.name.as_str()))
                .or_insert(0);
            *entry += 1;
            sibling_ordinals[index] = *entry;
            if row.class_name == "PackageLink" {
                is_package_root[parent] = true;
            }
        }
        if let Some(first) = twin_first.insert(
            (row.parent_index, row.name.as_str(), row.class_name.as_str()),
            index,
        ) {
            is_twin[first] = true;
            is_twin[index] = true;
        }
    }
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

fn cached_store_topology(store: &BlockStore<'_>) -> Result<Option<Arc<CachedStoreTopology>>> {
    const MAX_CACHED_TOPOLOGY_ROWS: usize = 300_000;
    static CACHE: std::sync::OnceLock<Mutex<Option<Arc<CachedStoreTopology>>>> =
        std::sync::OnceLock::new();
    let key = (store.rows, store.structure.decoded, store.structure.digest);
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if store.rows <= MAX_CACHED_TOPOLOGY_ROWS {
        let entry = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = entry.as_ref().filter(|e| e.key == key) {
            return Ok(Some(Arc::clone(hit)));
        }
    }
    let rows = store.structure()?.instances;
    if rows.len() != store.rows {
        return Ok(None);
    }
    let Some((sibling_ordinals, package_root_of, is_twin)) = compute_single_store_topology(&rows)
    else {
        return Ok(None);
    };
    let built = Arc::new(CachedStoreTopology {
        key,
        rows,
        sibling_ordinals,
        package_root_of,
        is_twin,
    });
    if store.rows <= MAX_CACHED_TOPOLOGY_ROWS {
        let mut entry = cache.lock().unwrap_or_else(|e| e.into_inner());
        *entry = Some(Arc::clone(&built));
    }
    Ok(Some(built))
}

pub(crate) fn diff_v12_bulk_plain_properties(
    desired_bytes: &[u8],
    observed_bytes: &[u8],
    service: &str,
) -> Result<BulkDiffOutcome> {
    if !is_block_store(desired_bytes) || !is_block_store(observed_bytes) {
        return Ok(BulkDiffOutcome::Fallback);
    }
    let (Ok(desired), Ok(observed)) = (
        BlockStore::open(desired_bytes),
        BlockStore::open(observed_bytes),
    ) else {
        return Ok(BulkDiffOutcome::Fallback);
    };
    if desired.rows == 0 || observed.rows == 0 {
        return Ok(BulkDiffOutcome::Fallback);
    }
    if desired.rows != observed.rows {
        if desired.rows.abs_diff(observed.rows) <= MAX_HYBRID_EXTRA_ROWS {
            return diff_v12_bulk_hybrid_structural(&desired, &observed, None, service);
        }
        return Ok(BulkDiffOutcome::Fallback);
    }
    let is_service_root =
        |row: &SettingsBytecodeInstance| row.parent_index.is_none() && row.class_name == service;
    if desired.structure.decoded == observed.structure.decoded
        && desired.structure.digest == observed.structure.digest
    {
        let Some(topo) = cached_store_topology(&desired)? else {
            return Ok(BulkDiffOutcome::Fallback);
        };
        if !is_service_root(&topo.rows[0]) {
            return Ok(BulkDiffOutcome::Fallback);
        }
        return diff_v12_bulk_with_topology(
            &desired,
            &observed,
            (&topo.rows, None),
            (&topo.sibling_ordinals, &topo.package_root_of, &topo.is_twin),
            Vec::new(),
            service,
        );
    }
    let (desired_struct, observed_struct) =
        rayon::join(|| desired.structure(), || observed.structure());
    let desired_rows = desired_struct?.instances;
    let observed_rows = observed_struct?.instances;
    if desired_rows.len() != desired.rows
        || observed_rows.len() != desired.rows
        || !is_service_root(&desired_rows[0])
        || !is_service_root(&observed_rows[0])
    {
        return Ok(BulkDiffOutcome::Fallback);
    }
    let Some(((sibling_ordinals, package_root_of, is_twin), obs_to_des)) =
        build_bulk_topology(&desired_rows, &observed_rows, service)
    else {
        return diff_v12_bulk_hybrid_structural(
            &desired,
            &observed,
            Some((desired_rows, observed_rows)),
            service,
        );
    };
    diff_v12_bulk_with_topology(
        &desired,
        &observed,
        (&desired_rows, Some(&observed_rows)),
        (&sibling_ordinals, &package_root_of, &is_twin),
        obs_to_des,
        service,
    )
}

fn diff_v12_bulk_with_topology(
    desired: &BlockStore<'_>,
    observed: &BlockStore<'_>,
    (desired_rows, observed_rows): (
        &[SettingsBytecodeInstance],
        Option<&[SettingsBytecodeInstance]>,
    ),
    (sibling_ordinals, package_root_of, is_twin): (&[u32], &[Option<usize>], &[bool]),
    obs_to_des: Vec<Option<usize>>,
    service: &str,
) -> Result<BulkDiffOutcome> {
    let database = rbx_reflection_database::get()?;
    let ctx = BulkDiffContext {
        desired,
        observed,
        desired_rows,
        obs_to_des_opt: obs_to_des,
        is_twin,
        database,
        service,
    };
    let Some((mut all_edits, mut extra_pairs)) = diff_paired_rows(&ctx, &[], false)? else {
        return Ok(BulkDiffOutcome::Fallback);
    };
    let build = |edits| {
        build_bulk_property_patch_with_rows(
            desired_rows,
            sibling_ordinals,
            package_root_of,
            edits,
            database,
            service,
        )
    };
    if extra_pairs.is_empty() {
        if all_edits.is_empty() {
            return Ok(BulkDiffOutcome::Unchanged);
        }
        return Ok(
            build(all_edits).map_or(BulkDiffOutcome::Fallback, |(patch, _)| {
                BulkDiffOutcome::Patch(patch)
            }),
        );
    }
    extra_pairs.sort_unstable();
    extra_pairs.dedup();
    if extra_pairs.len() > MAX_HYBRID_EXTRA_ROWS {
        log_fallback(
            service,
            format_args!("hybrid extra rows {} exceeds limit", extra_pairs.len()),
        );
        return Ok(BulkDiffOutcome::Fallback);
    }
    let extra_des_to_obs: AHashMap<usize, usize> = extra_pairs.iter().copied().collect();
    let mut bulk_handled_on_extra = Vec::new();
    for edit in &all_edits {
        if let BulkEdit::Property(row, prop_name, _) = edit
            && let Some(&o_row) = extra_des_to_obs.get(row)
        {
            bulk_handled_on_extra.push((o_row, prop_name.clone()));
        }
    }
    all_edits.retain(|edit| {
        !extra_des_to_obs.contains_key(&edit.row()) || matches!(edit, BulkEdit::Property(..))
    });
    let Some((patch, _)) = build(all_edits) else {
        log_fallback(service, format_args!("hybrid patch below threshold"));
        return Ok(BulkDiffOutcome::Fallback);
    };
    crate::app::output::log_global(
        4,
        format_args!(
            "[renium] bulk diff hybrid ({service}): aligned bulk_instances={} extra_rows={}",
            patch.instance_count,
            extra_pairs.len()
        ),
    );
    let obs_to_des = if ctx.obs_to_des_opt.is_empty() {
        (0..desired_rows.len()).map(Some).collect()
    } else {
        ctx.obs_to_des_opt
    };
    Ok(BulkDiffOutcome::Hybrid(Box::new(BulkHybridDelta {
        patch,
        extra_desired_rows: extra_pairs.iter().map(|&(d, _)| d).collect(),
        extra_observed_rows: extra_pairs.iter().map(|&(_, o)| o).collect(),
        bulk_handled_on_extra,
        obs_to_des,
        desired_skeleton: desired_rows.to_vec(),
        observed_skeleton: observed_rows.unwrap_or(desired_rows).to_vec(),
    })))
}

struct RowColumnHashes {
    h1: Vec<u64>,
    h2: Vec<u64>,
    hx: Vec<u64>,
    count: Vec<u32>,
    has_unique_id: Vec<bool>,
    ambiguous: Vec<bool>,
}

struct RawHashCtx<'a> {
    string_hashes: &'a [(u64, u64)],
    is_settings_id: &'a [bool],
    remap: Option<&'a [usize]>,
}

fn mix64(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn hash_bytes_128(tag: u64, bytes: &[u8]) -> (u64, u64) {
    let s1 = ahash::RandomState::with_seeds(
        0x9e37_79b9_7f4a_7c15,
        0xbf58_476d_1ce4_e5b9,
        0x94d0_49bb_1331_11eb,
        0x517c_c1b7_2722_0a95,
    );
    let s2 = ahash::RandomState::with_seeds(
        0xd6e8_feb8_6659_fd93,
        0xa076_1d64_78bd_642f,
        0xe703_7ed1_a0b4_28db,
        0x8ebc_6af0_9c88_c6e3,
    );
    (s1.hash_one((tag, bytes)), s2.hash_one((tag, bytes)))
}

fn combine_128(a: (u64, u64), b: (u64, u64)) -> (u64, u64) {
    (
        mix64(a.0 ^ mix64(b.0.wrapping_add(0x9e37_79b9_7f4a_7c15))),
        mix64(a.1 ^ mix64(b.1.wrapping_add(0xd6e8_feb8_6659_fd93))),
    )
}

fn block_string_hashes(store: &BlockStore<'_>, open: &OpenBlock) -> (Vec<(u64, u64)>, Vec<bool>) {
    let mut hashes = Vec::with_capacity(open.strings.len());
    let mut is_settings_id = Vec::with_capacity(open.strings.len());
    for entry in &open.strings {
        match entry {
            BlockString::Own(text) => {
                hashes.push(hash_bytes_128(0, text.as_bytes()));
                is_settings_id.push(text == "settingsId");
            }
            BlockString::Pool(idx) => {
                hashes.push(hash_bytes_128(1, &store.hashes[*idx]));
                is_settings_id.push(false);
            }
        }
    }
    (hashes, is_settings_id)
}

fn hash_ref_fallback(
    r: &mut BytecodeReader<'_>,
    ambiguous: &mut bool,
) -> Result<Option<(u64, u64)>> {
    let flags = r.read_var_u64().context("Missing ref flags")?;
    if flags & !63 != 0 {
        return Ok(None);
    }
    if flags == 0 {
        return Ok(Some((mix64(10), mix64(0x10_u64))));
    }
    if flags & 1 != 0 {
        let _ = r.read_len("ref instance id")?;
    }
    if flags & 2 != 0 {
        let _ = r.read_len("ref debug id")?;
    }
    if flags & 4 != 0 {
        let len = r.read_collection_len("ref path segment count")?;
        for _ in 0..len {
            let _ = r.read_len("ref path segment")?;
        }
    }
    if flags & 8 != 0 {
        let _ = r.read_len("ref path")?;
    }
    if flags & 16 != 0 {
        let _ = r.read_len("ref settings id")?;
    }
    if flags & 32 != 0 {
        let len = r.read_collection_len("ref path ordinal count")?;
        for _ in 0..len {
            let _ = r.read_var_u64().context("Missing ref path ordinal")?;
        }
    }
    *ambiguous = true;
    Ok(Some((0, 0)))
}

fn hash_raw_value(
    ctx: &RawHashCtx<'_>,
    kind: u8,
    r: &mut BytecodeReader<'_>,
    depth: usize,
    ambiguous: &mut bool,
) -> Result<Option<(u64, u64)>> {
    if depth > 64 {
        return Ok(None);
    }
    let k = u64::from(kind);
    let value = match kind {
        0..=2 => (mix64(k), mix64(k.wrapping_add(1))),
        3 | 4 => {
            let v = r.read_var_u64()?;
            (mix64(k ^ v), mix64(v.rotate_left(13) ^ k))
        }
        5 => {
            let v = u64::from_le_bytes(r.read_bytes(8)?.try_into().unwrap());
            (mix64(k ^ v), mix64(v.rotate_left(19) ^ k))
        }
        20 => {
            let v = u64::from(u32::from_le_bytes(r.read_bytes(4)?.try_into().unwrap()));
            (mix64(k ^ v), mix64(v.rotate_left(11) ^ k))
        }
        6 | 19 => {
            let id = r.read_len("string id")?;
            let Some(&sh) = ctx.string_hashes.get(id) else {
                return Ok(None);
            };
            combine_128((k, k.rotate_left(7)), sh)
        }
        NESTED_ENUM_ITEM_KIND => {
            let ta = r.read_len("enum type string id")?;
            let na = r.read_len("enum name string id")?;
            let (Some(&th), Some(&nh)) = (ctx.string_hashes.get(ta), ctx.string_hashes.get(na))
            else {
                return Ok(None);
            };
            combine_128(combine_128((k, 0), th), nh)
        }
        7 => {
            let len = r.read_collection_len("array length")?;
            let mut acc = (mix64(k ^ len as u64), mix64(len as u64));
            for _ in 0..len {
                let item_kind = r.read_u8().context("Missing array item kind")?;
                let Some(item_hash) = hash_raw_value(ctx, item_kind, r, depth + 1, ambiguous)?
                else {
                    return Ok(None);
                };
                acc = combine_128(acc, item_hash);
            }
            acc
        }
        8 => {
            let len = r.read_collection_len("object length")?;
            let mut h1 = mix64(k ^ len as u64);
            let mut h2 = mix64(len as u64 ^ 0x517c_c1b7_2722_0a95);
            for _ in 0..len {
                let key_id = r.read_len("object key string id")?;
                let Some(&kh) = ctx.string_hashes.get(key_id) else {
                    return Ok(None);
                };
                if ctx.is_settings_id.get(key_id).copied().unwrap_or(false) {
                    *ambiguous = true;
                }
                let val_kind = r.read_u8().context("Missing object value kind")?;
                let Some(vh) = hash_raw_value(ctx, val_kind, r, depth + 1, ambiguous)? else {
                    return Ok(None);
                };
                let entry = combine_128(kh, vh);
                h1 = h1.wrapping_add(entry.0);
                h2 = h2.wrapping_add(entry.1);
            }
            (mix64(h1), mix64(h2))
        }
        9 => {
            let len = r.read_len("numeric array length")?;
            hash_bytes_128(k, r.read_bytes(len.saturating_mul(8))?)
        }
        10 => {
            let Some(vh) = hash_ref_fallback(r, ambiguous)? else {
                return Ok(None);
            };
            vh
        }
        21 => {
            let len = r.read_len("f32 numeric array length")?;
            hash_bytes_128(k, r.read_bytes(len.saturating_mul(4))?)
        }
        11 | 13 => hash_bytes_128(k, r.read_bytes(8)?),
        12 | 15 => hash_bytes_128(k, r.read_bytes(12)?),
        14 | 18 => hash_bytes_128(k, r.read_bytes(16)?),
        16 => hash_bytes_128(k, r.read_bytes(48)?),
        17 => {
            let ref_idx = r.read_len("resolved ref index")?;
            let mapped = match ctx.remap {
                Some(map) => match map.get(ref_idx).copied() {
                    Some(v) => v,
                    None => {
                        *ambiguous = true;
                        ref_idx
                    }
                },
                None => ref_idx,
            };
            (
                mix64(k ^ mapped as u64),
                mix64((mapped as u64).rotate_left(23) ^ k),
            )
        }
        _ => return Ok(None),
    };
    Ok(Some(value))
}

fn read_cframe_group_rotations(
    kind: u8,
    gr: &mut BytecodeReader<'_>,
) -> Result<Option<Vec<[u8; 36]>>> {
    if kind != 16 {
        return Ok(None);
    }
    let mode = gr.read_u8().context("Missing CFrame group codec")?;
    match mode {
        0 => Ok(None),
        1 => {
            let rotation_count =
                checked_cframe_rotation_count(gr.read_len("CFrame rotation table count")?)?;
            let mut rotations = Vec::with_capacity(gr.capacity(rotation_count, 36));
            for _ in 0..rotation_count {
                let bytes = gr.read_bytes(36)?;
                rotations.push(bytes.try_into().unwrap());
            }
            Ok(Some(rotations))
        }
        _ => bail!("Unknown CFrame group codec {mode}"),
    }
}

fn hash_block_columns(
    store: &BlockStore<'_>,
    block_index: usize,
    remap: Option<&[usize]>,
) -> Result<RowColumnHashes> {
    let block = &store.blocks[block_index];
    let count = block.count;
    let mut out = RowColumnHashes {
        h1: vec![0; count],
        h2: vec![0; count],
        hx: vec![0; count],
        count: vec![0; count],
        has_unique_id: vec![false; count],
        ambiguous: vec![false; count],
    };
    let open = store.open_block(block_index)?;
    let prop_names = block_property_names(store, &open)?;
    let (string_hashes, is_settings_id) = block_string_hashes(store, &open);
    let ctx = RawHashCtx {
        string_hashes: &string_hashes,
        is_settings_id: &is_settings_id,
        remap,
    };
    let mut reader = BytecodeReader::new(&open.content[open.rest..]);
    let specs = read_settings_property_groups(&mut reader, &prop_names)?;
    reader.finish()?;

    for (prop_name, kind, group_count, body) in specs {
        let is_unique_id = prop_name == UNIQUE_ID;
        let prop_hash = if is_unique_id {
            (0, 0)
        } else {
            hash_bytes_128(0x7072_6f70, prop_name.as_bytes())
        };
        let mut gr = BytecodeReader::new(body);
        let cframe_rotations = read_cframe_group_rotations(kind, &mut gr)?;
        let mut local = 0_usize;
        let mut prev_ref = 0_usize;
        let mut group_failed = false;
        for pos in 0..group_count {
            local = next_group_instance(local, gr.read_len("property instance index")?, pos)?;
            anyhow::ensure!(
                local < count,
                "A value block gives a value to a row it does not hold"
            );
            let mut row_ambiguous = false;
            let val_hash = if kind == 17 {
                let ref_idx = decode_resolved_ref_target(&mut gr, store.rows, &mut prev_ref)?;
                let mapped = match remap {
                    Some(map) => match map.get(ref_idx).copied() {
                        Some(v) => v,
                        None => {
                            row_ambiguous = true;
                            ref_idx
                        }
                    },
                    None => ref_idx,
                };
                Some((
                    mix64(17 ^ mapped as u64),
                    mix64((mapped as u64).rotate_left(23) ^ 17),
                ))
            } else if let Some(rotations) = cframe_rotations.as_deref() {
                let pos_bytes = gr.read_bytes(12)?;
                let rot_index = gr.read_len("CFrame rotation index")?;
                let rot_bytes = rotations
                    .get(rot_index)
                    .with_context(|| format!("Invalid CFrame rotation index {rot_index}"))?;
                let mut full = [0u8; 48];
                full[..12].copy_from_slice(pos_bytes);
                full[12..].copy_from_slice(rot_bytes);
                Some(hash_bytes_128(16, &full))
            } else {
                hash_raw_value(&ctx, kind, &mut gr, 0, &mut row_ambiguous)?
            };
            let Some(vh) = val_hash else {
                group_failed = true;
                break;
            };
            if is_unique_id {
                out.has_unique_id[local] = true;
                continue;
            }
            if row_ambiguous {
                out.ambiguous[local] = true;
            }
            let entry = combine_128(prop_hash, vh);
            out.h1[local] = out.h1[local].wrapping_add(entry.0);
            out.h2[local] = out.h2[local].wrapping_add(entry.1);
            out.hx[local] ^= entry.0.rotate_left(17) ^ entry.1;
            out.count[local] = out.count[local].saturating_add(1);
        }
        if group_failed {
            out.ambiguous.fill(true);
        } else {
            gr.finish()?;
        }
    }
    Ok(out)
}

fn hash_store_rows(store: &BlockStore<'_>, remap: Option<&[usize]>) -> Result<RowColumnHashes> {
    let block_hashes = (0..store.blocks.len())
        .into_par_iter()
        .map(|block_idx| hash_block_columns(store, block_idx, remap))
        .collect::<Result<Vec<_>>>()?;
    let mut out = RowColumnHashes {
        h1: Vec::with_capacity(store.rows),
        h2: Vec::with_capacity(store.rows),
        hx: Vec::with_capacity(store.rows),
        count: Vec::with_capacity(store.rows),
        has_unique_id: Vec::with_capacity(store.rows),
        ambiguous: Vec::with_capacity(store.rows),
    };
    for mut part in block_hashes {
        out.h1.append(&mut part.h1);
        out.h2.append(&mut part.h2);
        out.hx.append(&mut part.hx);
        out.count.append(&mut part.count);
        out.has_unique_id.append(&mut part.has_unique_id);
        out.ambiguous.append(&mut part.ambiguous);
    }
    Ok(out)
}

pub(crate) fn matching_rows_by_column_hash_stores(
    stores: (&BlockStore<'_>, &BlockStore<'_>),
    rows: (&[SettingsBytecodeInstance], &[SettingsBytecodeInstance]),
    mapping: (&[usize], &[usize], &[bool]),
    protected: Option<usize>,
    pending_rows: &[usize],
) -> Result<Option<Vec<bool>>> {
    let (desired, observed) = stores;
    let (desired_rows, observed_rows) = rows;
    let (places, origins, by_order) = mapping;
    let row_count = desired.rows;
    if row_count == 0 || row_count != observed.rows || row_count != desired_rows.len() {
        return Ok(None);
    }
    let is_identity_perm = places.iter().enumerate().all(|(i, &p)| p == i);
    let remap = (!is_identity_perm).then_some(origins);
    let (des, obs) = rayon::join(
        || hash_store_rows(desired, None),
        || hash_store_rows(observed, remap),
    );
    let (des, obs) = (des?, obs?);
    let mut pending_mask = vec![false; row_count];
    for &row in pending_rows {
        if row < row_count {
            pending_mask[row] = true;
        }
    }
    let mut matched = vec![false; row_count];
    let mut any = false;
    for d in 0..row_count {
        let o = places[d];
        let d_row = &desired_rows[d];
        let o_row = &observed_rows[o];
        let ok = d_row.parent_index.is_some()
            && o_row.parent_index.is_some()
            && protected != Some(o)
            && !pending_mask[d]
            && !des.ambiguous[d]
            && !obs.ambiguous[o]
            && d_row.name == o_row.name
            && d_row.class_name == o_row.class_name
            && d_row.parent_index == o_row.parent_index.map(|p| origins[p])
            && !(by_order[d] && obs.has_unique_id[o] && !des.has_unique_id[d])
            && des.count[d] == obs.count[o]
            && des.h1[d] == obs.h1[o]
            && des.h2[d] == obs.h2[o]
            && des.hx[d] == obs.hx[o];
        if ok {
            matched[d] = true;
            any = true;
        }
    }
    Ok(any.then_some(matched))
}

fn build_bulk_topology(
    desired_rows: &[SettingsBytecodeInstance],
    observed_rows: &[SettingsBytecodeInstance],
    service: &str,
) -> Option<(SingleStoreTopology, Vec<Option<usize>>)> {
    if observed_rows
        .iter()
        .skip(1)
        .any(|o| o.parent_index.is_none())
    {
        return None;
    }
    let topology = compute_single_store_topology(desired_rows)?;
    let same_order = desired_rows.iter().zip(observed_rows).all(|(d, o)| {
        d.name == o.name && d.class_name == o.class_name && d.parent_index == o.parent_index
    });
    if same_order {
        return Some((topology, Vec::new()));
    }
    let Some(mapping) = match_permuted_tree(desired_rows, &topology.0, observed_rows) else {
        log_fallback(
            service,
            format_args!("permuted tree mismatch across {} rows", desired_rows.len()),
        );
        return None;
    };
    Some((topology, mapping.into_iter().map(Some).collect()))
}

fn diff_paired_rows(
    ctx: &BulkDiffContext<'_>,
    unaligned: &[bool],
    target_observed: bool,
) -> Result<Option<PermutedDiffResult>> {
    let pair_of = |o: usize| {
        if ctx.obs_to_des_opt.is_empty() {
            Some(o)
        } else {
            ctx.obs_to_des_opt[o]
        }
    };
    let desired_block_at: AHashMap<(usize, usize), usize> = ctx
        .desired
        .blocks
        .iter()
        .enumerate()
        .map(|(index, block)| ((block.first, block.count), index))
        .collect();
    let mut aligned_blocks = Vec::new();
    let mut pairs = Vec::new();
    for (o_block, block) in ctx.observed.blocks.iter().enumerate() {
        let mut rows = block.first..block.first + block.count;
        match desired_block_at.get(&(block.first, block.count)) {
            Some(&d_block)
                if rows
                    .clone()
                    .all(|o| pair_of(o) == Some(o) && unaligned.get(o) != Some(&true)) =>
            {
                aligned_blocks.push((d_block, o_block));
            }
            _ => pairs.extend(rows.by_ref().filter_map(|o| Some((pair_of(o)?, o)))),
        }
    }
    crate::app::output::log_global(
        5,
        format_args!(
            "[renium] bulk diff layout ({}): identity={} aligned_blocks={} permuted_rows={}",
            ctx.service,
            ctx.obs_to_des_opt.is_empty(),
            aligned_blocks.len(),
            pairs.len()
        ),
    );
    let mut edits = Vec::new();
    let mut extra = Vec::new();
    let block_results = aligned_blocks
        .par_iter()
        .map(|&(d_block, o_block)| diff_aligned_block(ctx, d_block, o_block))
        .collect::<Result<Vec<_>>>()?;
    for result in block_results {
        let BlockResult::Edits(mut block_edits, mut block_extra) = result else {
            return Ok(None);
        };
        edits.append(&mut block_edits);
        extra.append(&mut block_extra);
    }
    if !pairs.is_empty() {
        let Some((mut pair_edits, mut pair_extra)) =
            diff_permuted_pairs(ctx, &pairs, target_observed)?
        else {
            return Ok(None);
        };
        edits.append(&mut pair_edits);
        extra.append(&mut pair_extra);
    }
    Ok(Some((edits, extra)))
}

fn diff_aligned_block(
    ctx: &BulkDiffContext<'_>,
    d_block_index: usize,
    o_block_index: usize,
) -> Result<BlockResult> {
    let d_block = &ctx.desired.blocks[d_block_index];
    let o_block = &ctx.observed.blocks[o_block_index];
    if ctx.obs_to_des_opt.is_empty()
        && d_block.frame.digest == o_block.frame.digest
        && ctx.desired.bytes[d_block.frame.at..d_block.frame.at + d_block.frame.len]
            == ctx.observed.bytes[o_block.frame.at..o_block.frame.at + o_block.frame.len]
    {
        return Ok(BlockResult::Edits(Vec::new(), Vec::new()));
    }
    let open_d = ctx.desired.open_block(d_block_index)?;
    let open_o = ctx.observed.open_block(o_block_index)?;
    let d_prop_names = block_property_names(ctx.desired, &open_d)?;
    let o_prop_names = block_property_names(ctx.observed, &open_o)?;
    let mut d_reader = BytecodeReader::new(&open_d.content[open_d.rest..]);
    let d_specs = read_settings_property_groups(&mut d_reader, &d_prop_names)?;
    d_reader.finish()?;
    let mut o_reader = BytecodeReader::new(&open_o.content[open_o.rest..]);
    let o_specs = read_settings_property_groups(&mut o_reader, &o_prop_names)?;
    o_reader.finish()?;

    let mut d_by_name: AHashMap<&str, Vec<PropertyGroupSlice<'_>>> = AHashMap::new();
    for (name, kind, count, body) in d_specs {
        d_by_name.entry(name).or_default().push((kind, count, body));
    }
    let mut o_by_name: AHashMap<&str, Vec<PropertyGroupSlice<'_>>> = AHashMap::new();
    for (name, kind, count, body) in o_specs {
        o_by_name.entry(name).or_default().push((kind, count, body));
    }

    let mut all_names = AHashSet::with_capacity(d_by_name.len() + o_by_name.len());
    all_names.extend(d_by_name.keys().copied());
    all_names.extend(o_by_name.keys().copied());

    let block_first = d_block.first;
    let block_count = d_block.count;
    let mut edits = Vec::new();
    let mut extra = Vec::new();
    let mut cells = Cells::new(ctx.database, ctx.service);
    let mut d_strings_cache: Option<Vec<String>> = None;
    let mut o_strings_cache: Option<Vec<String>> = None;

    for prop_name in all_names {
        let d_groups = d_by_name.get(prop_name).map(Vec::as_slice).unwrap_or(&[]);
        let o_groups = o_by_name.get(prop_name).map(Vec::as_slice).unwrap_or(&[]);

        if groups_equal_unpooled(ctx, &open_d, &open_o, d_groups, o_groups)? {
            continue;
        }
        if prop_name == UNIQUE_ID {
            let d_vals = decode_block_property(
                ctx.desired,
                &open_d,
                &mut d_strings_cache,
                prop_name,
                d_groups,
                block_count,
            )?;
            let o_vals = decode_block_property(
                ctx.observed,
                &open_o,
                &mut o_strings_cache,
                prop_name,
                o_groups,
                block_count,
            )?;
            if !unique_ids_safe_for_positional(&d_vals, &o_vals, block_first, ctx.is_twin) {
                return Ok(BlockResult::Fallback);
            }
            continue;
        }
        if prop_name == "CurrentCamera" && ctx.service == "Workspace" && block_first == 0 {
            let d_vals = decode_block_property(
                ctx.desired,
                &open_d,
                &mut d_strings_cache,
                prop_name,
                d_groups,
                block_count,
            )?;
            let mut o_vals = decode_block_property(
                ctx.observed,
                &open_o,
                &mut o_strings_cache,
                prop_name,
                o_groups,
                block_count,
            )?;
            if !ctx.obs_to_des_opt.is_empty()
                && let Some(val) = o_vals.get_mut(&0)
            {
                remap_ref_indices_in_value(val, &ctx.obs_to_des_opt);
            }
            if d_vals.get(&0) != o_vals.get(&0)
                && d_vals.contains_key(&0)
                && o_vals.contains_key(&0)
                && !push_hybrid_extra(&mut extra, (0, 0))
            {
                return Ok(BlockResult::Fallback);
            }
            continue;
        }
        if prop_name == "Attributes" {
            let d_attrs = by_row(decode_block_attributes(
                ctx.desired,
                &open_d,
                &mut d_strings_cache,
                d_groups,
                block_count,
            )?);
            let o_attrs = by_row(decode_block_attributes(
                ctx.observed,
                &open_o,
                &mut o_strings_cache,
                o_groups,
                block_count,
            )?);
            for (local_row, d_map, o_map) in joined(rows_of(&d_attrs), rows_of(&o_attrs)) {
                let row = block_first + local_row;
                let Some(is_extra) = attribute_edits(
                    (&ctx.desired_rows[row], ctx.service, row),
                    d_map,
                    o_map,
                    &mut edits,
                ) else {
                    return Ok(BlockResult::Fallback);
                };
                if is_extra && !push_extra_row(ctx.service, &mut extra, row, prop_name) {
                    return Ok(BlockResult::Fallback);
                }
            }
            continue;
        }
        let raw = if matches!(prop_name, "Tags" | "Source" | "LinkedSource" | "Archivable") {
            None
        } else {
            decode_block_raw_extracted_opt(d_groups, &open_d, block_count)?.zip(
                decode_block_raw_extracted_opt(o_groups, &open_o, block_count)?,
            )
        };
        let mut cell = |local_row: usize, d: Option<Held<'_>>, o: Option<Held<'_>>| {
            let row = block_first + local_row;
            let class_name = ctx.desired_rows[row].class_name.as_str();
            match cells.cell(class_name, prop_name, d, o) {
                Cell::Same => true,
                Cell::Extra => push_extra_row(ctx.service, &mut extra, row, prop_name),
                Cell::Write(value) => {
                    edits.push(BulkEdit::Property(row, prop_name.to_string(), value));
                    true
                }
            }
        };
        if let Some((d_raw, o_raw)) = raw {
            if !joined(rows_of(&d_raw), rows_of(&o_raw))
                .all(|(row, d, o)| cell(row, d.map(Held::Typed), o.map(Held::Typed)))
            {
                return Ok(BlockResult::Fallback);
            }
            continue;
        }
        let d_vals = by_row(decode_block_property(
            ctx.desired,
            &open_d,
            &mut d_strings_cache,
            prop_name,
            d_groups,
            block_count,
        )?);
        let mut o_vals = by_row(decode_block_property(
            ctx.observed,
            &open_o,
            &mut o_strings_cache,
            prop_name,
            o_groups,
            block_count,
        )?);
        if !ctx.obs_to_des_opt.is_empty() {
            for (_, value) in &mut o_vals {
                remap_ref_indices_in_value(value, &ctx.obs_to_des_opt);
            }
        }
        if prop_name == "Tags" {
            for (local_row, d_val, o_val) in joined(rows_of(&d_vals), rows_of(&o_vals)) {
                let row = block_first + local_row;
                let class_name = ctx.desired_rows[row].class_name.as_str();
                if tag_edits(class_name, row, d_val, o_val, &mut edits)
                    && !push_extra_row(ctx.service, &mut extra, row, prop_name)
                {
                    return Ok(BlockResult::Fallback);
                }
            }
        } else if !joined(rows_of(&d_vals), rows_of(&o_vals))
            .all(|(row, d, o)| cell(row, d.map(Held::Json), o.map(Held::Json)))
        {
            return Ok(BlockResult::Fallback);
        }
    }

    Ok(BlockResult::Edits(edits, extra))
}

fn groups_equal_unpooled(
    ctx: &BulkDiffContext<'_>,
    open_d: &OpenBlock,
    open_o: &OpenBlock,
    d_groups: &[PropertyGroupSlice<'_>],
    o_groups: &[PropertyGroupSlice<'_>],
) -> Result<bool> {
    if d_groups.is_empty() || d_groups.len() != o_groups.len() {
        return Ok(false);
    }
    let remap = (!ctx.obs_to_des_opt.is_empty()).then_some(ctx.obs_to_des_opt.as_slice());
    for (&(dk, dc, db), &(ok, oc, ob)) in d_groups.iter().zip(o_groups.iter()) {
        if dk != ok
            || dc != oc
            || !group_bodies_equal_unpooled(
                dk,
                dc,
                db,
                ob,
                ctx.desired,
                open_d,
                ctx.observed,
                open_o,
                remap,
            )?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn is_engine_managed_attribute(name: &str) -> bool {
    name.starts_with("RBX_")
}

fn scalar_floats_match(a: f64, b: f64, is_f32: bool) -> bool {
    if is_f32 {
        crate::settings::equivalence::f32_values_match(a, b)
    } else {
        a == b
    }
}

fn extracted_values_match(
    a: &ExtractedValue,
    b: &ExtractedValue,
    variant_type: Option<RbxVariantType>,
    is_byte_color: bool,
) -> Option<bool> {
    let is_f32 = variant_type == Some(RbxVariantType::Float32);
    match (a, b) {
        (ExtractedValue::Bool(x), ExtractedValue::Bool(y)) => Some(x == y),
        (ExtractedValue::Int(x), ExtractedValue::Int(y)) => Some(x == y),
        (ExtractedValue::F64(x), ExtractedValue::F64(y)) => {
            Some(scalar_floats_match(*x, *y, is_f32))
        }
        (ExtractedValue::Int(x), ExtractedValue::F64(y))
        | (ExtractedValue::F64(y), ExtractedValue::Int(x)) => {
            if is_f32 {
                Some(crate::settings::equivalence::f32_values_match(
                    *x as f64, *y,
                ))
            } else {
                let exact = y.is_finite()
                    && y.fract() == 0.0
                    && *y >= (i64::MIN as f64)
                    && *y < 9_223_372_036_854_775_808.0_f64
                    && (*y as i64) == *x;
                Some(exact)
            }
        }
        (ExtractedValue::String(x), ExtractedValue::String(y)) => (x == y).then_some(true),
        (ExtractedValue::EnumItem(x), ExtractedValue::EnumItem(y)) => (x == y).then_some(true),
        (ExtractedValue::Vec3(x), ExtractedValue::Vec3(y)) => {
            Some(x.iter().zip(y).all(|(u, v)| {
                crate::settings::equivalence::f32_values_match(f64::from(*u), f64::from(*v))
            }))
        }
        (ExtractedValue::Color3(x), ExtractedValue::Color3(y)) => {
            if is_byte_color {
                let to_byte = |c: f32| (c.clamp(0.0, 1.0) * 255.0).round() as u8;
                Some(x.iter().zip(y).all(|(u, v)| to_byte(*u) == to_byte(*v)))
            } else {
                Some(x.iter().zip(y).all(|(u, v)| {
                    crate::settings::equivalence::f32_values_match(f64::from(*u), f64::from(*v))
                }))
            }
        }
        (ExtractedValue::CFrame(x), ExtractedValue::CFrame(y)) => {
            let xa = x.map(f64::from);
            let yb = y.map(f64::from);
            Some(crate::settings::equivalence::cframes_match_reconciliation(
                &xa, &yb,
            ))
        }
        _ => None,
    }
}

enum Held<'v> {
    Typed(&'v ExtractedValue),
    Json(&'v Value),
}

impl Held<'_> {
    fn json(&self) -> std::borrow::Cow<'_, Value> {
        match self {
            Self::Typed(value) => std::borrow::Cow::Owned((*value).clone().into_json()),
            Self::Json(value) => std::borrow::Cow::Borrowed(value),
        }
    }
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
        d: Option<Held<'_>>,
        o: Option<Held<'_>>,
    ) -> Cell {
        if reconciliation_property_is_derived(prop) {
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
        let typed =
            |a: &ExtractedValue, b: &ExtractedValue| extracted_values_match(a, b, kind, byte_color);
        match (&d, &o) {
            (Some(Held::Typed(d)), Some(Held::Typed(o))) => {
                let equal = typed(d, o).unwrap_or_else(|| {
                    reconciliation_property_values_equal(
                        class,
                        prop,
                        Some(&(*d).clone().into_json()),
                        Some(&(*o).clone().into_json()),
                    )
                });
                if equal {
                    return Cell::Same;
                }
            }
            (Some(Held::Typed(_)) | None, Some(Held::Typed(_)) | None) => {}
            _ => {
                let (d, o) = (d.as_ref().map(Held::json), o.as_ref().map(Held::json));
                let (d, o) = (d.as_deref(), o.as_deref());
                if d == o {
                    return Cell::Same;
                }
                if d.is_some_and(holds_marker) || o.is_some_and(holds_marker) {
                    return Cell::Extra;
                }
                if reconciliation_property_values_equal(class, prop, d, o) {
                    return Cell::Same;
                }
            }
        }
        if class == "PackageLink" {
            return Cell::Same;
        }
        let target = match (&d, &o, self.absent(class, prop)) {
            (Some(Held::Typed(d)), None, Absent::Default(_, default))
                if typed(d, default) == Some(true) =>
            {
                return Cell::Same;
            }
            (Some(Held::Typed(d)), ..) => Some((*d).clone()),
            (Some(Held::Json(d)), ..) => {
                is_bulk_plain_value_eligible(d).then(|| ExtractedValue::from_json((*d).clone()))
            }
            (None, _, Absent::Unknown) => return Cell::Same,
            (None, _, Absent::Unresolved) => None,
            (None, o, Absent::Default(json, default)) => {
                let equal = match o {
                    Some(Held::Typed(o)) => typed(default, o) == Some(true),
                    Some(Held::Json(o)) => {
                        reconciliation_property_values_equal(class, prop, Some(json), Some(o))
                    }
                    None => true,
                };
                if equal {
                    return Cell::Same;
                }
                Some(default.clone())
            }
        };
        let service = self.service;
        let eligible = *self.eligible.entry((class, prop)).or_insert_with(|| {
            is_bulk_plain_property_class_eligible(database, service, class, prop)
        });
        match target {
            Some(target) if class != "Camera" && eligible => Cell::Write(target),
            _ => Cell::Extra,
        }
    }
}

impl<'k> Cells<'_, 'k> {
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
                    let typed = ExtractedValue::from_json(default.clone());
                    Absent::Default(default, typed)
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

fn by_name(values: &DecodedRowValues) -> impl Iterator<Item = (&str, &Value)> {
    values
        .properties
        .iter()
        .map(|(name, value)| (name.as_str(), value))
}

fn by_row<T>(values: AHashMap<usize, T>) -> Vec<(usize, T)> {
    let mut values = values.into_iter().collect::<Vec<_>>();
    values.sort_unstable_by_key(|(row, _)| *row);
    values
}

fn rows_of<T>(values: &[(usize, T)]) -> impl Iterator<Item = (usize, &T)> {
    values.iter().map(|(row, value)| (*row, value))
}

fn push_extra_row(service: &str, extra: &mut Vec<(usize, usize)>, row: usize, what: &str) -> bool {
    let pushed = push_hybrid_extra(extra, (row, row));
    if !pushed {
        log_fallback(
            service,
            format_args!("extra row limit at {what} of row {row}"),
        );
    }
    pushed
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
    #[cfg(any(windows, target_os = "macos", test))]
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
            #[cfg(any(windows, target_os = "macos", test))]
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
    #[cfg(any(windows, target_os = "macos", test))]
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
        (BulkColumnKind::Property, _) => (4_u8, col.property_name.clone()),
        (BulkColumnKind::Attribute | BulkColumnKind::AttributesReplace, _) => {
            (5_u8, col.property_name.clone())
        }
        (BulkColumnKind::Tag, _) => (6_u8, col.property_name.clone()),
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
        },
        node_to_row,
    ))
}

fn block_property_names<'a>(store: &'a BlockStore<'_>, open: &'a OpenBlock) -> Result<Vec<String>> {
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

fn block_strings_equal(
    store_a: &BlockStore<'_>,
    open_a: &OpenBlock,
    id_a: usize,
    store_b: &BlockStore<'_>,
    open_b: &OpenBlock,
    id_b: usize,
) -> bool {
    match (open_a.strings.get(id_a), open_b.strings.get(id_b)) {
        (Some(BlockString::Own(a)), Some(BlockString::Own(b))) => a == b,
        (Some(BlockString::Pool(a)), Some(BlockString::Pool(b))) => {
            store_a.hashes[*a] == store_b.hashes[*b]
        }
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn group_bodies_equal_unpooled(
    kind: u8,
    count: usize,
    body_a: &[u8],
    body_b: &[u8],
    store_a: &BlockStore<'_>,
    open_a: &OpenBlock,
    store_b: &BlockStore<'_>,
    open_b: &OpenBlock,
    obs_to_des: Option<&[Option<usize>]>,
) -> Result<bool> {
    match kind {
        0..=5 | 9 | 11..=16 | 18 | 20 | 21 => {
            return Ok(body_a == body_b);
        }
        17 if obs_to_des.is_none() => return Ok(body_a == body_b),
        10 => return Ok(false),
        _ => {}
    }
    let mut ra = BytecodeReader::new(body_a);
    let mut rb = BytecodeReader::new(body_b);
    let mut prev_ref_a = 0_usize;
    let mut prev_ref_b = 0_usize;
    for pos in 0..count {
        let da = ra.read_len("property instance index")?;
        let db = rb.read_len("property instance index")?;
        if da != db {
            return Ok(false);
        }
        if kind == 17 {
            let ref_a = if pos == 0 {
                ra.read_len("resolved ref index")?
            } else {
                prev_ref_a
                    .checked_add_signed(unzigzag_i64(ra.read_var_u64()?) as isize)
                    .context("Ref delta overflow")?
            };
            let ref_b = if pos == 0 {
                rb.read_len("resolved ref index")?
            } else {
                prev_ref_b
                    .checked_add_signed(unzigzag_i64(rb.read_var_u64()?) as isize)
                    .context("Ref delta overflow")?
            };
            prev_ref_a = ref_a;
            prev_ref_b = ref_b;
            let mapped_b = match obs_to_des {
                Some(map) => match map.get(ref_b).copied().flatten() {
                    Some(mapped) => mapped,
                    None => return Ok(false),
                },
                None => ref_b,
            };
            if ref_a != mapped_b {
                return Ok(false);
            }
            continue;
        }
        if !raw_values_equal_unpooled(
            kind, &mut ra, &mut rb, store_a, open_a, store_b, open_b, obs_to_des, 0,
        )? {
            return Ok(false);
        }
    }
    ra.finish()?;
    rb.finish()?;
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn raw_values_equal_unpooled(
    kind: u8,
    ra: &mut BytecodeReader<'_>,
    rb: &mut BytecodeReader<'_>,
    store_a: &BlockStore<'_>,
    open_a: &OpenBlock,
    store_b: &BlockStore<'_>,
    open_b: &OpenBlock,
    obs_to_des: Option<&[Option<usize>]>,
    depth: usize,
) -> Result<bool> {
    if depth > 64 {
        return Ok(false);
    }
    match kind {
        0..=2 => Ok(true),
        3 | 4 => Ok(ra.read_var_u64()? == rb.read_var_u64()?),
        5 => Ok(ra.read_bytes(8)? == rb.read_bytes(8)?),
        20 => Ok(ra.read_bytes(4)? == rb.read_bytes(4)?),
        6 | 19 => {
            let sa = ra.read_len("string id")?;
            let sb = rb.read_len("string id")?;
            Ok(block_strings_equal(
                store_a, open_a, sa, store_b, open_b, sb,
            ))
        }
        NESTED_ENUM_ITEM_KIND => {
            let ta = ra.read_len("enum type string id")?;
            let tb = rb.read_len("enum type string id")?;
            let na = ra.read_len("enum name string id")?;
            let nb = rb.read_len("enum name string id")?;
            Ok(
                block_strings_equal(store_a, open_a, ta, store_b, open_b, tb)
                    && block_strings_equal(store_a, open_a, na, store_b, open_b, nb),
            )
        }
        7 => {
            let la = ra.read_collection_len("array length")?;
            let lb = rb.read_collection_len("array length")?;
            if la != lb {
                return Ok(false);
            }
            for _ in 0..la {
                let ka = ra.read_u8().context("Missing array item kind")?;
                let kb = rb.read_u8().context("Missing array item kind")?;
                if ka != kb
                    || !raw_values_equal_unpooled(
                        ka,
                        ra,
                        rb,
                        store_a,
                        open_a,
                        store_b,
                        open_b,
                        obs_to_des,
                        depth + 1,
                    )?
                {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        8 => {
            let la = ra.read_collection_len("object length")?;
            let lb = rb.read_collection_len("object length")?;
            if la != lb {
                return Ok(false);
            }
            for _ in 0..la {
                let ka = ra.read_len("object key string id")?;
                let kb = rb.read_len("object key string id")?;
                if !block_strings_equal(store_a, open_a, ka, store_b, open_b, kb) {
                    return Ok(false);
                }
                if obs_to_des.is_some() {
                    let is_ref_key = match open_a.strings.get(ka) {
                        Some(BlockString::Own(k)) => matches!(
                            k.as_str(),
                            "instanceIndex" | "settingsId" | "instanceId" | "debugId"
                        ),
                        _ => true,
                    };
                    if is_ref_key {
                        return Ok(false);
                    }
                }
                let va = ra.read_u8().context("Missing object value kind")?;
                let vb = rb.read_u8().context("Missing object value kind")?;
                if va != vb
                    || !raw_values_equal_unpooled(
                        va,
                        ra,
                        rb,
                        store_a,
                        open_a,
                        store_b,
                        open_b,
                        obs_to_des,
                        depth + 1,
                    )?
                {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        9 => {
            let la = ra.read_len("numeric array length")?;
            let lb = rb.read_len("numeric array length")?;
            if la != lb {
                return Ok(false);
            }
            Ok(ra.read_bytes(la.saturating_mul(8))? == rb.read_bytes(lb.saturating_mul(8))?)
        }
        21 => {
            let la = ra.read_len("f32 numeric array length")?;
            let lb = rb.read_len("f32 numeric array length")?;
            if la != lb {
                return Ok(false);
            }
            Ok(ra.read_bytes(la.saturating_mul(4))? == rb.read_bytes(lb.saturating_mul(4))?)
        }
        11 | 13 => Ok(ra.read_bytes(8)? == rb.read_bytes(8)?),
        12 | 15 => Ok(ra.read_bytes(12)? == rb.read_bytes(12)?),
        14 | 18 => Ok(ra.read_bytes(16)? == rb.read_bytes(16)?),
        16 => Ok(ra.read_bytes(48)? == rb.read_bytes(48)?),
        17 => {
            let ref_a = ra.read_len("resolved ref index")?;
            let ref_b = rb.read_len("resolved ref index")?;
            let mapped_b = match obs_to_des {
                Some(map) => match map.get(ref_b).copied().flatten() {
                    Some(mapped) => mapped,
                    None => return Ok(false),
                },
                None => ref_b,
            };
            Ok(ref_a == mapped_b)
        }
        _ => Ok(false),
    }
}

/// Pairs every observed row to its exact desired counterpart by matching top-down
/// on `(mapped_parent, name, class_name, sibling_ordinal)`. Returns `None` if the
/// two trees do not have identical hierarchy and sibling ordinals.
fn match_permuted_tree(
    desired_rows: &[SettingsBytecodeInstance],
    desired_ordinals: &[u32],
    observed_rows: &[SettingsBytecodeInstance],
) -> Option<Vec<usize>> {
    let n = desired_rows.len();
    if observed_rows.len() != n || n == 0 {
        return None;
    }
    if desired_rows[0].parent_index.is_some()
        || observed_rows[0].parent_index.is_some()
        || desired_rows[0].name != observed_rows[0].name
        || desired_rows[0].class_name != observed_rows[0].class_name
    {
        return None;
    }
    let mut des_lookup: AHashMap<(usize, &str, &str, u32), usize> = AHashMap::with_capacity(n);
    for (idx, row) in desired_rows.iter().enumerate().skip(1) {
        let parent = row.parent_index?;
        if des_lookup
            .insert(
                (
                    parent,
                    row.name.as_str(),
                    row.class_name.as_str(),
                    desired_ordinals[idx],
                ),
                idx,
            )
            .is_some()
        {
            return None;
        }
    }

    let mut obs_children: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut obs_ordinals = vec![1_u32; n];
    let mut obs_name_counts: AHashMap<(usize, &str), u32> = AHashMap::with_capacity(n);
    for (idx, row) in observed_rows.iter().enumerate().skip(1) {
        let parent = row.parent_index?;
        if parent >= n {
            return None;
        }
        let ord = obs_name_counts
            .entry((parent, row.name.as_str()))
            .or_insert(0);
        *ord += 1;
        obs_ordinals[idx] = *ord;
        obs_children[parent].push(idx);
    }

    let mut obs_to_des = vec![usize::MAX; n];
    obs_to_des[0] = 0;
    let mut matched = 1_usize;
    let mut queue = std::collections::VecDeque::with_capacity(n);
    queue.push_back(0_usize);
    while let Some(o_parent) = queue.pop_front() {
        let d_parent = obs_to_des[o_parent];
        for &o_child in &obs_children[o_parent] {
            let row = &observed_rows[o_child];
            let &d_child = des_lookup.get(&(
                d_parent,
                row.name.as_str(),
                row.class_name.as_str(),
                obs_ordinals[o_child],
            ))?;
            if obs_to_des[o_child] != usize::MAX {
                return None;
            }
            obs_to_des[o_child] = d_child;
            matched += 1;
            queue.push_back(o_child);
        }
    }
    (matched == n).then_some(obs_to_des)
}

type PermutedDiffResult = (Vec<BulkEdit>, Vec<(usize, usize)>);

fn diff_permuted_pairs(
    ctx: &BulkDiffContext<'_>,
    pairs: &[(usize, usize)],
    target_observed: bool,
) -> Result<Option<PermutedDiffResult>> {
    // Bound decoded permuted rows in memory to four v12 storage blocks per pass.
    const PERMUTED_WINDOW_ROWS: usize = super::BLOCK_ROWS * 4;
    let desired = ctx.desired;
    let observed = ctx.observed;
    let desired_rows = ctx.desired_rows;
    let is_twin = ctx.is_twin;
    let database = ctx.database;
    let service = ctx.service;

    let read_marked = |store: &BlockStore<'_>,
                       rows: &[usize],
                       remap: Option<&[Option<usize>]>|
     -> Result<AHashMap<usize, DecodedRowValues>> {
        let mut by_block: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for &row in rows {
            by_block.entry(store.block_of(row)).or_default().push(row);
        }
        let blocks: Vec<(usize, Vec<usize>)> = by_block.into_iter().collect();
        let parts = blocks
            .par_iter()
            .map(
                |(block_idx, block_rows)| -> Result<Vec<(usize, DecodedRowValues)>> {
                    let first = store.blocks[*block_idx].first;
                    let count = store.blocks[*block_idx].count;
                    let open = store.open_block(*block_idx)?;
                    let mut values = (0..count)
                        .map(|_| DecodedRowValues::default())
                        .collect::<Vec<_>>();
                    let keep_all = block_rows.len() == count;
                    let keep = |local: usize| {
                        keep_all || block_rows.binary_search(&(first + local)).is_ok()
                    };
                    store.values(&open, &mut values, keep, |_, _| true, Texts::Marked)?;
                    let mut out = Vec::with_capacity(block_rows.len());
                    for &row in block_rows {
                        let mut vals = std::mem::take(&mut values[row - first]);
                        if let Some(remap) = remap {
                            for val in vals.properties.values_mut() {
                                remap_ref_indices_in_value(val, remap);
                            }
                            for val in vals.attributes.values_mut() {
                                remap_ref_indices_in_value(val, remap);
                            }
                        }
                        out.push((row, vals));
                    }
                    Ok(out)
                },
            )
            .collect::<Result<Vec<_>>>()?;
        let mut table = AHashMap::with_capacity(rows.len());
        for part in parts {
            for (row, vals) in part {
                table.insert(row, vals);
            }
        }
        Ok(table)
    };

    enum ChunkResult {
        Fallback,
        Edits(Vec<BulkEdit>, Vec<(usize, usize)>),
    }

    let remap = (!ctx.obs_to_des_opt.is_empty()).then_some(ctx.obs_to_des_opt.as_slice());
    let mut edits = Vec::new();
    let mut extra = Vec::new();
    for window in pairs.chunks(PERMUTED_WINDOW_ROWS) {
        let mut des_needed: Vec<usize> = window.iter().map(|&(d, _)| d).collect();
        let mut obs_needed: Vec<usize> = window.iter().map(|&(_, o)| o).collect();
        des_needed.sort_unstable();
        des_needed.dedup();
        obs_needed.sort_unstable();
        obs_needed.dedup();

        let (des_table, obs_table) = rayon::join(
            || read_marked(desired, &des_needed, None),
            || read_marked(observed, &obs_needed, remap),
        );
        let des_table = des_table?;
        let obs_table = obs_table?;

        let chunk_results = window
            .par_chunks(2048)
            .map(|chunk| -> Result<ChunkResult> {
                let mut chunk_edits = Vec::new();
                let mut chunk_extra = Vec::new();
                let mut cells = Cells::new(database, service);
                for &(d_row, o_row) in chunk {
                    let Some(d_vals) = des_table.get(&d_row) else {
                        return Ok(ChunkResult::Fallback);
                    };
                    let Some(o_vals) = obs_table.get(&o_row) else {
                        return Ok(ChunkResult::Fallback);
                    };
                    let edit_row = if target_observed { o_row } else { d_row };
                    let instance = &desired_rows[d_row];
                    let class_name = instance.class_name.as_str();
                    if class_name == "PackageLink" {
                        continue;
                    }
                    let Some(mut row_extra) = attribute_edits(
                        (instance, service, edit_row),
                        (!d_vals.attributes.is_empty()).then_some(&d_vals.attributes),
                        (!o_vals.attributes.is_empty()).then_some(&o_vals.attributes),
                        &mut chunk_edits,
                    ) else {
                        return Ok(ChunkResult::Fallback);
                    };
                    if !target_observed
                        && is_twin[d_row]
                        && d_vals.properties.get(UNIQUE_ID) != o_vals.properties.get(UNIQUE_ID)
                    {
                        log_fallback(
                            service,
                            format_args!("permuted twin UniqueId mismatch row={d_row}"),
                        );
                        return Ok(ChunkResult::Fallback);
                    }
                    for (prop_name, d_val, o_val) in joined(by_name(d_vals), by_name(o_vals)) {
                        if prop_name == UNIQUE_ID {
                            continue;
                        }
                        if prop_name == "CurrentCamera" && service == "Workspace" && d_row == 0 {
                            row_extra |= d_val != o_val && d_val.is_some() && o_val.is_some();
                            continue;
                        }
                        if prop_name == "Tags" {
                            row_extra |=
                                tag_edits(class_name, edit_row, d_val, o_val, &mut chunk_edits);
                            continue;
                        }
                        match cells.cell(
                            class_name,
                            prop_name,
                            d_val.map(Held::Json),
                            o_val.map(Held::Json),
                        ) {
                            Cell::Same => {}
                            Cell::Extra => row_extra = true,
                            Cell::Write(value) => chunk_edits.push(BulkEdit::Property(
                                edit_row,
                                prop_name.to_string(),
                                value,
                            )),
                        }
                    }
                    if row_extra && !push_hybrid_extra(&mut chunk_extra, (d_row, o_row)) {
                        log_fallback(service, format_args!("permuted extra limit exceeded"));
                        return Ok(ChunkResult::Fallback);
                    }
                }
                Ok(ChunkResult::Edits(chunk_edits, chunk_extra))
            })
            .collect::<Result<Vec<_>>>()?;

        for part in chunk_results {
            match part {
                ChunkResult::Fallback => return Ok(None),
                ChunkResult::Edits(mut chunk_edits, mut chunk_extra) => {
                    edits.append(&mut chunk_edits);
                    for pair in chunk_extra.drain(..) {
                        if !push_hybrid_extra(&mut extra, pair) {
                            log_fallback(
                                service,
                                format_args!("permuted combined extra limit exceeded"),
                            );
                            return Ok(None);
                        }
                    }
                }
            }
        }
    }
    Ok(Some((edits, extra)))
}

type RowMatchMaps = (Vec<Option<usize>>, Vec<Option<usize>>);

fn match_hybrid_by_unique_id(
    desired_rows: &[SettingsBytecodeInstance],
    observed_rows: &[SettingsBytecodeInstance],
    des_uids: &[Option<Box<str>>],
    obs_uids: &[Option<Box<str>>],
    service: &str,
) -> Option<RowMatchMaps> {
    let des_count = desired_rows.len();
    let obs_count = observed_rows.len();
    let mut des_by_uid: AHashMap<&str, usize> = AHashMap::with_capacity(des_count);
    for (d_idx, uid_opt) in des_uids.iter().enumerate().skip(1) {
        if let Some(uid) = uid_opt.as_deref()
            && des_by_uid.insert(uid, d_idx).is_some()
        {
            log_fallback(service, format_args!("duplicate desired UniqueId"));
            return None;
        }
    }
    let mut obs_to_des = vec![None; obs_count];
    let mut des_to_obs = vec![None; des_count];
    obs_to_des[0] = Some(0);
    des_to_obs[0] = Some(0);

    let mut seen_obs_uid: AHashSet<&str> = AHashSet::with_capacity(obs_count);
    for (o_idx, uid_opt) in obs_uids.iter().enumerate().skip(1) {
        let Some(uid) = uid_opt.as_deref() else {
            continue;
        };
        if !seen_obs_uid.insert(uid) {
            log_fallback(service, format_args!("duplicate observed UniqueId"));
            return None;
        }
        if let Some(&d_idx) = des_by_uid.get(uid) {
            if desired_rows[d_idx].class_name != observed_rows[o_idx].class_name {
                log_fallback(
                    service,
                    format_args!(
                        "class change on matched UniqueId ({} -> {})",
                        observed_rows[o_idx].class_name, desired_rows[d_idx].class_name
                    ),
                );
                return None;
            }
            if des_to_obs[d_idx].is_none() {
                obs_to_des[o_idx] = Some(d_idx);
                des_to_obs[d_idx] = Some(o_idx);
            }
        }
    }

    let mut des_unmatched_by_key: AHashMap<(usize, &str, &str), Option<usize>> = AHashMap::new();
    for (d_idx, row) in desired_rows.iter().enumerate().skip(1) {
        if des_to_obs[d_idx].is_none()
            && des_uids[d_idx].is_none()
            && let Some(parent) = row.parent_index
        {
            let key = (parent, row.name.as_str(), row.class_name.as_str());
            des_unmatched_by_key
                .entry(key)
                .and_modify(|slot| *slot = None)
                .or_insert(Some(d_idx));
        }
    }
    if !des_unmatched_by_key.is_empty() {
        let mut obs_unmatched_by_key: AHashMap<(usize, &str, &str), Option<usize>> =
            AHashMap::new();
        for (o_idx, row) in observed_rows.iter().enumerate().skip(1) {
            if obs_to_des[o_idx].is_none()
                && obs_uids[o_idx].is_none()
                && let Some(d_parent) = row.parent_index.and_then(|p| obs_to_des[p])
            {
                let key = (d_parent, row.name.as_str(), row.class_name.as_str());
                obs_unmatched_by_key
                    .entry(key)
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some(o_idx));
            }
        }
        for (key, o_opt) in obs_unmatched_by_key {
            if let Some(o_idx) = o_opt
                && let Some(Some(d_idx)) = des_unmatched_by_key.get(&key).copied()
                && des_to_obs[d_idx].is_none()
                && obs_to_des[o_idx].is_none()
            {
                obs_to_des[o_idx] = Some(d_idx);
                des_to_obs[d_idx] = Some(o_idx);
            }
        }
    }

    // Class changes without UniqueIds and deleted parents with surviving children
    // require full planner class-change/recreation handling.
    let mut unmatched_des_by_parent_name: AHashSet<(usize, &str)> = AHashSet::new();
    for (d_idx, row) in desired_rows.iter().enumerate().skip(1) {
        if des_to_obs[d_idx].is_none()
            && let Some(parent) = row.parent_index
        {
            unmatched_des_by_parent_name.insert((parent, row.name.as_str()));
        }
    }
    for (o_idx, row) in observed_rows.iter().enumerate().skip(1) {
        if obs_to_des[o_idx].is_none() {
            if let Some(d_parent) = row.parent_index.and_then(|p| obs_to_des[p])
                && unmatched_des_by_parent_name.contains(&(d_parent, row.name.as_str()))
            {
                log_fallback(
                    service,
                    format_args!(
                        "unmatched same-parent/name class change ({})",
                        row.class_name
                    ),
                );
                return None;
            }
        } else if let Some(parent) = row.parent_index
            && obs_to_des[parent].is_none()
        {
            log_fallback(
                service,
                format_args!(
                    "surviving child under unmatched parent ({})",
                    observed_rows[parent].class_name
                ),
            );
            return None;
        }
    }

    Some((obs_to_des, des_to_obs))
}

fn diff_v12_bulk_hybrid_structural(
    desired: &BlockStore<'_>,
    observed: &BlockStore<'_>,
    predecoded_rows: Option<(Vec<SettingsBytecodeInstance>, Vec<SettingsBytecodeInstance>)>,
    service: &str,
) -> Result<BulkDiffOutcome> {
    let (mut desired_rows, mut observed_rows) = match predecoded_rows {
        Some(rows) => rows,
        None => {
            let (desired_struct, observed_struct) =
                rayon::join(|| desired.structure(), || observed.structure());
            (desired_struct?.instances, observed_struct?.instances)
        }
    };
    if desired_rows.len() != desired.rows
        || observed_rows.len() != observed.rows
        || desired_rows.is_empty()
        || observed_rows.is_empty()
        || desired_rows[0].parent_index.is_some()
        || observed_rows[0].parent_index.is_some()
        || desired_rows[0].class_name != service
        || observed_rows[0].class_name != service
        || desired_rows[0].name != observed_rows[0].name
    {
        log_fallback(service, format_args!("structural root mismatch"));
        return Ok(BulkDiffOutcome::Fallback);
    }

    let (des_uids, obs_uids) = rayon::join(
        || desired.extract_unique_ids_and_root_camera(&mut desired_rows),
        || observed.extract_unique_ids_and_root_camera(&mut observed_rows),
    );
    let des_uids = des_uids?;
    let obs_uids = obs_uids?;
    desired_rows[0].properties.clear();
    observed_rows[0].properties.clear();

    let Some((obs_to_des, des_to_obs)) =
        match_hybrid_by_unique_id(&desired_rows, &observed_rows, &des_uids, &obs_uids, service)
    else {
        return Ok(BulkDiffOutcome::Fallback);
    };

    let mut extra_des = Vec::new();
    let mut extra_obs = Vec::new();
    let mut extra_obs_mask = vec![false; observed_rows.len()];
    for (o_idx, &d_opt) in obs_to_des.iter().enumerate() {
        match d_opt {
            None => {
                extra_obs.push(o_idx);
                extra_obs_mask[o_idx] = true;
            }
            Some(d_idx) if o_idx > 0 => {
                let d_row = &desired_rows[d_idx];
                let o_row = &observed_rows[o_idx];
                let mapped_o_parent = o_row.parent_index.and_then(|p| obs_to_des[p]);
                if d_row.name != o_row.name || d_row.parent_index != mapped_o_parent {
                    extra_des.push(d_idx);
                    extra_obs.push(o_idx);
                    extra_obs_mask[o_idx] = true;
                }
            }
            Some(_) => {}
        }
    }
    for (d_idx, &o_opt) in des_to_obs.iter().enumerate() {
        if o_opt.is_none() {
            extra_des.push(d_idx);
        }
    }
    if extra_des.is_empty() && extra_obs.is_empty() {
        log_fallback(
            service,
            format_args!("structural diff found no structural rows"),
        );
        return Ok(BulkDiffOutcome::Fallback);
    }
    if extra_des.len().max(extra_obs.len()) > MAX_HYBRID_EXTRA_ROWS {
        log_fallback(
            service,
            format_args!(
                "structural extra rows des={} obs={} exceeds limit",
                extra_des.len(),
                extra_obs.len()
            ),
        );
        return Ok(BulkDiffOutcome::Fallback);
    }

    let (Some((obs_ordinals, obs_pkg_root, _)), Some((_, des_pkg_root, des_is_twin))) = (
        compute_single_store_topology(&observed_rows),
        compute_single_store_topology(&desired_rows),
    ) else {
        log_fallback(service, format_args!("structural topology invalid"));
        return Ok(BulkDiffOutcome::Fallback);
    };

    let database = rbx_reflection_database::get()?;
    let ctx = BulkDiffContext {
        desired,
        observed,
        desired_rows: &desired_rows,
        obs_to_des_opt: obs_to_des,
        is_twin: &des_is_twin,
        database,
        service,
    };
    let Some((mut all_edits, non_bulk_extra)) = diff_paired_rows(&ctx, &extra_obs_mask, true)?
    else {
        return Ok(BulkDiffOutcome::Fallback);
    };

    for (d_row, o_row) in non_bulk_extra {
        extra_des.push(d_row);
        extra_obs.push(o_row);
        extra_obs_mask[o_row] = true;
    }
    extra_des.sort_unstable();
    extra_des.dedup();
    extra_obs.sort_unstable();
    extra_obs.dedup();
    if extra_des.len().max(extra_obs.len()) > MAX_HYBRID_EXTRA_ROWS {
        log_fallback(
            service,
            format_args!(
                "structural combined extra rows des={} obs={} exceeds limit",
                extra_des.len(),
                extra_obs.len()
            ),
        );
        return Ok(BulkDiffOutcome::Fallback);
    }
    // Include namesake siblings materialized by prepare_hybrid_bulk_delta so
    // the delta does not emit duplicate resets for properties patch writes.
    let mut handled_obs_mask = extra_obs_mask.clone();
    let mut namesake_obs_keys: AHashSet<(Option<usize>, &str)> = AHashSet::new();
    let mut namesake_des_keys: AHashSet<(Option<usize>, &str)> = AHashSet::new();
    for &o_idx in &extra_obs {
        if let Some(p) = observed_rows[o_idx].parent_index {
            namesake_obs_keys.insert((Some(p), observed_rows[o_idx].name.as_str()));
        }
    }
    for &d_idx in &extra_des {
        if let Some(p) = desired_rows[d_idx].parent_index {
            namesake_des_keys.insert((Some(p), desired_rows[d_idx].name.as_str()));
        }
    }
    if !namesake_obs_keys.is_empty() {
        for (o_idx, inst) in observed_rows.iter().enumerate() {
            if namesake_obs_keys.contains(&(inst.parent_index, inst.name.as_str())) {
                handled_obs_mask[o_idx] = true;
            }
        }
    }
    if !namesake_des_keys.is_empty() {
        for (d_idx, inst) in desired_rows.iter().enumerate() {
            if namesake_des_keys.contains(&(inst.parent_index, inst.name.as_str()))
                && let Some(o_idx) = des_to_obs[d_idx]
            {
                handled_obs_mask[o_idx] = true;
            }
        }
    }
    let mut bulk_handled_on_extra = Vec::new();
    for edit in &all_edits {
        if let BulkEdit::Property(o_row, prop_name, _) = edit
            && handled_obs_mask[*o_row]
        {
            bulk_handled_on_extra.push((*o_row, prop_name.clone()));
        }
    }
    all_edits.retain(|edit| !extra_obs_mask[edit.row()] || matches!(edit, BulkEdit::Property(..)));
    if all_edits.iter().any(|edit| {
        let o_row = edit.row();
        obs_pkg_root[o_row].is_some()
            || ctx.obs_to_des_opt[o_row].is_some_and(|d_row| des_pkg_root[d_row].is_some())
    }) {
        log_fallback(
            service,
            format_args!("structural edit inside linked package"),
        );
        return Ok(BulkDiffOutcome::Fallback);
    }
    let Some((patch, _)) = build_bulk_property_patch_with_rows(
        &observed_rows,
        &obs_ordinals,
        &obs_pkg_root,
        all_edits,
        database,
        service,
    ) else {
        log_fallback(
            service,
            format_args!("structural hybrid patch below threshold"),
        );
        return Ok(BulkDiffOutcome::Fallback);
    };

    crate::app::output::log_global(
        4,
        format_args!(
            "[renium] bulk diff hybrid ({service}): structural bulk_instances={} extra_des={} extra_obs={}",
            patch.instance_count,
            extra_des.len(),
            extra_obs.len(),
        ),
    );
    let obs_to_des = ctx.obs_to_des_opt;
    Ok(BulkDiffOutcome::Hybrid(Box::new(BulkHybridDelta {
        patch,
        extra_desired_rows: extra_des,
        extra_observed_rows: extra_obs,
        bulk_handled_on_extra,
        obs_to_des,
        desired_skeleton: desired_rows,
        observed_skeleton: observed_rows,
    })))
}

fn decode_block_attributes(
    store: &BlockStore<'_>,
    open: &OpenBlock,
    strings_cache: &mut Option<Vec<String>>,
    groups: &[(u8, usize, &[u8])],
    block_count: usize,
) -> Result<AHashMap<usize, serde_json::Map<String, Value>>> {
    if groups.is_empty() {
        return Ok(AHashMap::new());
    }
    let strings: &[String] = strings_cache.get_or_insert_with(|| {
        open.strings
            .iter()
            .map(|s| match s {
                BlockString::Own(text) => text.clone(),
                BlockString::Pool(entry) => marker(&store.hashes[*entry]),
            })
            .collect()
    });
    let budget = store.budget.not_holding();
    let scope = ValueScope::from_owned(strings, store.rows, &budget);
    let mut out = AHashMap::new();
    for &(kind, count, body) in groups {
        let entries = decode_property_group_body(body, "Attributes", kind, count, scope)?;
        for entry in entries {
            if let DecodedGroupEntry::Attributes(local_row, attrs) = entry {
                anyhow::ensure!(
                    local_row < block_count,
                    "A value block gives attributes to a row it does not hold"
                );
                out.insert(local_row, attrs);
            }
        }
    }
    Ok(out)
}

fn decode_block_property(
    store: &BlockStore<'_>,
    open: &OpenBlock,
    strings_cache: &mut Option<Vec<String>>,
    prop_name: &str,
    groups: &[(u8, usize, &[u8])],
    block_count: usize,
) -> Result<AHashMap<usize, Value>> {
    if groups.is_empty() {
        return Ok(AHashMap::new());
    }
    let needs_strings = groups
        .iter()
        .any(|&(kind, _, _)| !matches!(kind, 0 | 1 | 2 | 3 | 9 | 11..=16 | 17 | 18 | 20 | 21));
    let strings: &[String] = if needs_strings {
        strings_cache.get_or_insert_with(|| {
            open.strings
                .iter()
                .map(|s| match s {
                    BlockString::Own(text) => text.clone(),
                    BlockString::Pool(entry) => marker(&store.hashes[*entry]),
                })
                .collect()
        })
    } else {
        &[]
    };
    let budget = store.budget.not_holding();
    let scope = ValueScope::from_owned(strings, store.rows, &budget);
    let mut out = AHashMap::new();
    for &(kind, count, body) in groups {
        let entries = decode_property_group_body(body, prop_name, kind, count, scope)?;
        for entry in entries {
            if let DecodedGroupEntry::Property(local_row, value) = entry {
                anyhow::ensure!(
                    local_row < block_count,
                    "A value block gives a value to a row it does not hold"
                );
                out.insert(local_row, value);
            }
        }
    }
    Ok(out)
}

fn unique_ids_safe_for_positional(
    desired: &AHashMap<usize, Value>,
    observed: &AHashMap<usize, Value>,
    block_first: usize,
    is_twin: &[bool],
) -> bool {
    for (&local_row, d_val) in desired {
        let o_val = observed.get(&local_row);
        if o_val != Some(d_val) && is_twin[block_first + local_row] {
            return false;
        }
    }
    for (&local_row, _) in observed {
        if !desired.contains_key(&local_row) && is_twin[block_first + local_row] {
            return false;
        }
    }
    true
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

#[cfg(any(windows, target_os = "macos", test))]
pub(crate) struct BulkExtractedPatch {
    pub(crate) patch: EditorBulkPropertyPatch,
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    pub(crate) node_to_row: Vec<usize>,
}

#[cfg(any(windows, target_os = "macos", test))]
pub(crate) enum BulkExtractOutcome {
    Patch(BulkExtractedPatch),
    Fallback,
}

impl ExtractedValue {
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

fn decode_block_raw_extracted_opt(
    groups: &[PropertyGroupSlice<'_>],
    open: &OpenBlock,
    block_count: usize,
) -> Result<Option<Vec<(usize, ExtractedValue)>>> {
    if groups.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let all_fast = groups.iter().all(|&(k, _, body)| match k {
        1..=6 | 12 | 15 | 19 | 20 => true,
        16 => body.first() == Some(&0),
        _ => false,
    });
    if !all_fast {
        return Ok(None);
    }
    let total: usize = groups.iter().map(|&(_, c, _)| c).sum();
    let mut out = Vec::with_capacity(total);
    for &(kind, count, body) in groups {
        let mut reader = BytecodeReader::new(body);
        if kind == 16 {
            let mode = reader.read_u8().context("Missing CFrame group mode")?;
            if mode != 0 {
                return Ok(None);
            }
        }
        let mut row = 0_usize;
        for pos in 0..count {
            row = next_group_instance(row, reader.read_len("property instance index")?, pos)?;
            anyhow::ensure!(row < block_count, "Block row out of range");
            let val = match kind {
                1 => ExtractedValue::Bool(false),
                2 => ExtractedValue::Bool(true),
                3 => ExtractedValue::Int(unzigzag_i64(reader.read_var_u64()?)),
                4 => match i64::try_from(reader.read_var_u64()?) {
                    Ok(i) => ExtractedValue::Int(i),
                    Err(_) => return Ok(None),
                },
                5 => {
                    let f = f64::from_le_bytes(reader.read_bytes(8)?.try_into().unwrap());
                    if !f.is_finite() {
                        return Ok(None);
                    }
                    ExtractedValue::F64(f)
                }
                6 => {
                    let sid = reader.read_len("string id")?;
                    match open.strings.get(sid) {
                        Some(BlockString::Own(text)) => ExtractedValue::String(text.clone()),
                        _ => return Ok(None),
                    }
                }
                20 => {
                    let f = f64::from(f32::from_le_bytes(
                        reader.read_bytes(4)?.try_into().unwrap(),
                    ));
                    if !f.is_finite() {
                        return Ok(None);
                    }
                    ExtractedValue::F64(f)
                }
                12 => {
                    let b = reader.read_bytes(12)?;
                    let v = [
                        f32::from_le_bytes(b[0..4].try_into().unwrap()),
                        f32::from_le_bytes(b[4..8].try_into().unwrap()),
                        f32::from_le_bytes(b[8..12].try_into().unwrap()),
                    ];
                    if !v.iter().all(|c| c.is_finite()) {
                        return Ok(None);
                    }
                    ExtractedValue::Vec3(v)
                }
                15 => {
                    let b = reader.read_bytes(12)?;
                    let v = [
                        f32::from_le_bytes(b[0..4].try_into().unwrap()),
                        f32::from_le_bytes(b[4..8].try_into().unwrap()),
                        f32::from_le_bytes(b[8..12].try_into().unwrap()),
                    ];
                    if !v.iter().all(|c| c.is_finite()) {
                        return Ok(None);
                    }
                    ExtractedValue::Color3(v)
                }
                16 => {
                    let b = reader.read_bytes(48)?;
                    let mut c = [0.0_f32; 12];
                    for (i, slot) in c.iter_mut().enumerate() {
                        *slot = f32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
                        if !slot.is_finite() {
                            return Ok(None);
                        }
                    }
                    ExtractedValue::CFrame(c)
                }
                19 => {
                    let sid = reader.read_len("enum string id")?;
                    match open.strings.get(sid) {
                        Some(BlockString::Own(text)) => ExtractedValue::EnumItem(text.clone()),
                        _ => return Ok(None),
                    }
                }
                _ => return Ok(None),
            };
            out.push((row, val));
        }
        reader.finish()?;
    }
    if groups.len() > 1 {
        out.sort_unstable_by_key(|(r, _)| *r);
    }
    Ok(Some(out))
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) struct ExtractedTerrainVoxels {
    pub(crate) row_index: usize,
    pub(crate) settings_id: Option<String>,
    pub(crate) path_segments: Vec<String>,
    pub(crate) path_ordinals: Vec<usize>,
    pub(crate) smooth_grid: Value,
    pub(crate) physics_grid: Value,
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn extract_v12_workspace_terrain_voxels(
    desired_bytes: &[u8],
) -> Result<Option<ExtractedTerrainVoxels>> {
    if !is_block_store(desired_bytes) {
        return Ok(None);
    }
    let Ok(store) = BlockStore::open(desired_bytes) else {
        return Ok(None);
    };
    if store.rows == 0 {
        return Ok(None);
    }
    let Some(topo) = cached_store_topology(&store)? else {
        return Ok(None);
    };
    let rows = &topo.rows;
    if rows.len() != store.rows
        || rows[0].parent_index.is_some()
        || rows[0].class_name != "Workspace"
    {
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
        path_ordinals: vec![1, topo.sibling_ordinals[row_index] as usize],
        smooth_grid,
        physics_grid,
    }))
}

#[cfg(any(windows, target_os = "macos"))]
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
#[cfg(any(windows, target_os = "macos", test))]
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
#[cfg(any(windows, target_os = "macos", test))]
pub(crate) fn extract_v12_bulk_properties_for_classes(
    desired_bytes: &[u8],
    service: &str,
    class_props: &[(String, String)],
) -> Result<BulkExtractOutcome> {
    let Some(store) = (is_block_store(desired_bytes).then(|| BlockStore::open(desired_bytes).ok()))
        .flatten()
        .filter(|store| store.rows > 0)
    else {
        return Ok(BulkExtractOutcome::Fallback);
    };
    let Some(topo) = cached_store_topology(&store)? else {
        return Ok(BulkExtractOutcome::Fallback);
    };
    let rows = &topo.rows;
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
            &topo.sibling_ordinals,
            &topo.package_root_of,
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
#[cfg(any(windows, target_os = "macos", test))]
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
#[cfg(any(windows, target_os = "macos", test))]
enum Old<'c> {
    Typed(ExtractedValue),
    Json(&'c Value),
    Tag(bool),
    Attributes(&'c Value),
}

/// The store `base_bytes` with the old values a bulk patch returned in
/// `columns` in place of the values it wrote: the state before the push.
#[cfg(any(windows, target_os = "macos", test))]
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

#[cfg(any(windows, target_os = "macos", test))]
fn floats<const N: usize>(bytes: &[u8]) -> [f32; N] {
    std::array::from_fn(|at| f32::from_le_bytes(bytes[at * 4..at * 4 + 4].try_into().unwrap()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::bytecode::{SettingsBytecode, SettingsBytecodeInstance};
    use serde_json::Map;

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
            instances: base,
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
    fn match_permuted_tree_rejects_mismatched_root_and_unpooled_rejects_ref_objects() {
        let des = vec![
            part_instance("ws", "Workspace", "Workspace", None, Map::new()),
            part_instance("p1", "P1", "Part", Some(0), Map::new()),
        ];
        let obs = vec![
            part_instance("ws", "RenamedWorkspace", "Workspace", None, Map::new()),
            part_instance("p1", "P1", "Part", Some(0), Map::new()),
        ];
        assert!(match_permuted_tree(&des, &[1, 1], &obs).is_none());

        let mut des_ref = vec![
            part_instance("ws", "Workspace", "Workspace", None, Map::new()),
            part_instance("a", "A", "Part", Some(0), Map::new()),
            part_instance("b", "B", "Part", Some(0), Map::new()),
        ];
        des_ref[1]
            .properties
            .insert("CustomObj".into(), json!({"instanceIndex": 2}));
        let mut obs_ref = vec![
            part_instance("ws", "Workspace", "Workspace", None, Map::new()),
            part_instance("b", "B", "Part", Some(0), Map::new()),
            part_instance("a", "A", "Part", Some(0), Map::new()),
        ];
        obs_ref[2]
            .properties
            .insert("CustomObj".into(), json!({"instanceIndex": 2}));
        let des_b = encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: des_ref,
        })
        .unwrap();
        let obs_b = encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: obs_ref,
        })
        .unwrap();
        let store_d = BlockStore::open(&des_b).unwrap();
        let store_o = BlockStore::open(&obs_b).unwrap();
        let open_d = store_d.open_block(0).unwrap();
        let open_o = store_o.open_block(0).unwrap();
        let mut body_out = Vec::new();
        write_var_u64(&mut body_out, 0).unwrap();
        write_var_u64(&mut body_out, 99).unwrap();
        let mut body_a = Vec::new();
        write_var_u64(&mut body_a, 0).unwrap();
        write_var_u64(&mut body_a, 99).unwrap();
        let eq = group_bodies_equal_unpooled(
            17,
            1,
            &body_a,
            &body_out,
            &store_d,
            &open_d,
            &store_o,
            &open_o,
            Some(&[Some(0), Some(2), Some(1)]),
        )
        .unwrap();
        assert!(!eq, "out-of-bounds ref_b under permutation must not match");
        let idx_d = open_d
            .strings
            .iter()
            .position(|s| matches!(s, BlockString::Own(t) if t == "instanceIndex"))
            .expect("instanceIndex string in des");
        let idx_o = open_o
            .strings
            .iter()
            .position(|s| matches!(s, BlockString::Own(t) if t == "instanceIndex"))
            .expect("instanceIndex string in obs");
        let mut obj_a = Vec::new();
        write_var_u64(&mut obj_a, 0).unwrap();
        write_var_u64(&mut obj_a, 1).unwrap();
        write_var_u64(&mut obj_a, idx_d as u64).unwrap();
        obj_a.push(3_u8);
        write_var_u64(&mut obj_a, zigzag_i64(2)).unwrap();
        let mut obj_b = Vec::new();
        write_var_u64(&mut obj_b, 0).unwrap();
        write_var_u64(&mut obj_b, 1).unwrap();
        write_var_u64(&mut obj_b, idx_o as u64).unwrap();
        obj_b.push(3_u8);
        write_var_u64(&mut obj_b, zigzag_i64(2)).unwrap();
        let obj_eq = group_bodies_equal_unpooled(
            8,
            1,
            &obj_a,
            &obj_b,
            &store_d,
            &open_d,
            &store_o,
            &open_o,
            Some(&[Some(0), Some(2), Some(1)]),
        )
        .unwrap();
        assert!(
            !obj_eq,
            "kind-8 object with instanceIndex must not compare equal under permutation"
        );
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
}
