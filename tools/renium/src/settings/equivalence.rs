use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use ahash::{AHashMap, AHashSet};
use anyhow::{Result, bail};
use rayon::prelude::*;
use rbx_dom_weak::types::VariantType as RbxVariantType;
use rbx_reflection::DataType as RbxDataType;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::EXTERNAL_SOURCE_MARKER;
use super::bytecode::blocks::bulk_diff::{Unlike, unlike_pairs};
use super::bytecode::blocks::{BlockStore, decode_rows_with_structure};
use super::bytecode::property_edit::names_an_instance_by_id;
use super::bytecode::{
    SETTINGS_BINARY_VERSION, SettingsBytecode, SettingsBytecodeInstance, decode_settings_bytecode,
    encode_settings_bytecode_over, for_each_reference, holds_reference,
    is_known_default_property_value, is_null_reference_value, is_reference_object,
};
#[cfg(test)]
use super::bytecode::{encode_settings_bytecode, encode_settings_bytecode_with_dense_references};
use crate::app::output::log_global;
use crate::app::timing::verbose_timing_logs;
use crate::rbx::decode::{nonfinite_float_from_json, rbx_variant_to_settings_json};
use crate::rbx::encode::{
    content_uri_conflict, document_instance_path, enum_item_value_by_name, json_to_rbx_color3,
    json_to_rbx_property_variant, modern_content_uri_alias, other_content_uri_name,
    rbx_logical_property_name, rbx_model_property_descriptor, rbx_property_descriptor,
    strip_enum_prefix,
};
use crate::rbx::model::{BytecodeModelExportRefs, BytecodeModelImportRefs};
use crate::roblox::services::values_of_new_service;
use crate::snapshot::refs::{
    remap_and_stabilize_record_references, remap_record_reference_ids, stabilize_record_references,
    store_service,
};
use crate::system::LockRecover;

pub(crate) enum SettingsAlignment {
    Equivalent,
    Changed(Vec<u8>),
}

const SETTINGS_ALIGNMENT_CACHE_CAPACITY: usize = 64;
const SETTINGS_ALIGNMENT_CACHE_MIN_BYTES: usize = 64 * 1024;
const SETTINGS_PARALLEL_DECODE_MIN_BYTES: usize = 64 * 1024;
// Studio's native CFrame roundtrip can accumulate several f32 operations in
// the rotation basis (observed drift: 1.67e-6). Keep this absolute allowance
// confined to rotation; positions and other numbers retain their usual precision.
const CFRAME_ROTATION_EPSILON: f64 = 16.0 * f32::EPSILON as f64;
/// A rotation column stored as Float32 and re-orthonormalized by Studio
/// comes back a few millionths away. Regenerated model pivots have shown
/// 8.94e-6 drift; an edit of 1e-5 in a column still counts.
const CFRAME_ROTATION_NOISE: f64 = 9e-6;
/// Studio recomputes a model's WorldPivot and a welded part's CFrame after a
/// load; the result lands within about 1e-4 studs of the saved value (a
/// wheel pivot read 60.933189 against 60.933082). A 1e-3 edit still counts.
const CFRAME_POSITION_NOISE: f64 = 2e-4;

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
struct SettingsAlignmentCacheKey {
    reference: [u8; 32],
    observed: [u8; 32],
}

#[derive(Default)]
struct SettingsAlignmentCache {
    order: VecDeque<SettingsAlignmentCacheKey>,
    entries: HashSet<SettingsAlignmentCacheKey>,
}

static SETTINGS_ALIGNMENT_CACHE: OnceLock<Mutex<SettingsAlignmentCache>> = OnceLock::new();

fn settings_alignment_cache_key(
    reference_bytes: &[u8],
    observed_bytes: &[u8],
) -> Option<SettingsAlignmentCacheKey> {
    if reference_bytes.len().saturating_add(observed_bytes.len())
        < SETTINGS_ALIGNMENT_CACHE_MIN_BYTES
    {
        return None;
    }
    let (reference, observed) = rayon::join(
        || Sha256::digest(reference_bytes).into(),
        || Sha256::digest(observed_bytes).into(),
    );
    Some(SettingsAlignmentCacheKey {
        reference,
        observed,
    })
}

fn settings_alignment_is_cached(key: SettingsAlignmentCacheKey) -> bool {
    SETTINGS_ALIGNMENT_CACHE
        .get_or_init(|| Mutex::new(SettingsAlignmentCache::default()))
        .lock_recover()
        .entries
        .contains(&key)
}

fn cache_settings_alignment(key: SettingsAlignmentCacheKey) {
    let mut cache = SETTINGS_ALIGNMENT_CACHE
        .get_or_init(|| Mutex::new(SettingsAlignmentCache::default()))
        .lock_recover();
    if !cache.entries.insert(key) {
        return;
    }
    cache.order.push_back(key);
    if cache.order.len() > SETTINGS_ALIGNMENT_CACHE_CAPACITY
        && let Some(expired) = cache.order.pop_front()
    {
        cache.entries.remove(&expired);
    }
}

pub(crate) fn align_settings_bytes_to_reference(
    reference_bytes: &[u8],
    observed_bytes: &[u8],
) -> Result<SettingsAlignment> {
    align_settings_bytes(reference_bytes, observed_bytes, false)
}

/// As `align_settings_bytes_to_reference`, for a store pulled out of Studio:
/// its viewport camera keeps the values the reference holds for it. The
/// aligned store is written once, with the camera already in place.
pub(crate) fn align_pulled_settings_bytes_to_reference(
    reference_bytes: &[u8],
    observed_bytes: &[u8],
) -> Result<SettingsAlignment> {
    align_settings_bytes(reference_bytes, observed_bytes, true)
}

fn align_settings_bytes(
    reference_bytes: &[u8],
    observed_bytes: &[u8],
    keep_viewport_camera: bool,
) -> Result<SettingsAlignment> {
    if reference_bytes == observed_bytes {
        return Ok(SettingsAlignment::Equivalent);
    }
    if !keep_viewport_camera
        && let Some(aligned) = aligned_in_place(reference_bytes, observed_bytes)?
    {
        return Ok(aligned);
    }
    let decode_started = std::time::Instant::now();
    let cache_key = settings_alignment_cache_key(reference_bytes, observed_bytes);
    if cache_key.is_some_and(settings_alignment_is_cached) {
        return Ok(SettingsAlignment::Equivalent);
    }
    let (reference, observed) = if reference_bytes.len().saturating_add(observed_bytes.len())
        >= SETTINGS_PARALLEL_DECODE_MIN_BYTES
    {
        rayon::join(
            || crate::settings::bytecode::decode_settings_bytecode_holding(reference_bytes),
            || crate::settings::bytecode::decode_settings_bytecode_holding(observed_bytes),
        )
    } else {
        (
            decode_settings_bytecode(reference_bytes),
            decode_settings_bytecode(observed_bytes),
        )
    };
    align_settings_documents(
        reference?,
        observed?,
        AlignmentInput {
            observed_bytes: ObservedBytes::Given(observed_bytes),
            keep_viewport_camera,
            cache_key,
            started: decode_started,
            stored_as_observed: None,
            previous: Some(reference_bytes),
        },
    )
}

/// `align_settings_bytes` of two stores in blocks that hold the same instances
/// under the same ids and most of them in the same blocks, from those with
/// other values alone; `None` where the whole documents have to say.
fn aligned_in_place(reference: &[u8], observed: &[u8]) -> Result<Option<SettingsAlignment>> {
    use crate::settings::bytecode::blocks::{RowBatches, values_unlike};
    let held = BlockStore::open(reference)?.blocks_held_by(&BlockStore::open(observed)?)?;
    if held.iter().filter(|held| **held).count() * 2 < held.len() {
        return Ok(None);
    }
    let Some(unlike) = values_unlike(reference, observed)? else {
        return Ok(None);
    };
    let places = |names: &BTreeSet<String>| {
        ["UniqueId", "CurrentCamera"]
            .iter()
            .any(|name| names.contains(*name))
    };
    if unlike.values().any(places) {
        return Ok(None);
    }
    let rows = unlike.into_keys().collect::<Vec<_>>();
    let store = RowBatches::open_holding(reference)?;
    let ids = store.ids();
    let mut seen = AHashSet::with_capacity(ids.len());
    if !ids.iter().all(|id| seen.insert(id.as_str())) {
        return Ok(None);
    }
    let roots = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: (store.structure().iter())
            .filter(|instance| instance.parent_index.is_none())
            .cloned()
            .collect(),
    };
    // Another session gives its own ids to other instances again. There an
    // instance is told by a name and class no sibling has, or its UniqueId:
    // here no row holds another one in the other store.
    let instances = store.structure();
    let mut of_session = (rows.iter())
        .flat_map(|row| std::iter::successors(Some(*row), |row| instances[*row].parent_index))
        .filter(|row| ids[*row].starts_with("debug:"))
        .collect::<BTreeSet<_>>();
    let named = |row: usize| {
        let instance = &instances[row];
        let class = instance.class_name.as_str();
        (instance.parent_index, instance.name.as_str(), class)
    };
    let mut namesakes = (of_session.iter())
        .map(|row| (named(*row), 0_usize))
        .collect::<AHashMap<_, _>>();
    for row in 0..instances.len() {
        if let Some(count) = namesakes.get_mut(&named(row)) {
            *count += 1;
        }
    }
    of_session.retain(|row| namesakes[&named(*row)] > 1);
    if !of_session.is_empty() {
        let unique_ids = store.unique_ids()?;
        let index = persistent_identity_index_from_slice(&unique_ids);
        let told =
            |row: &usize| (unique_ids[*row].as_deref()).is_some_and(|id| index[id] == Some(*row));
        if !of_session.iter().all(told) {
            return Ok(None);
        }
    }
    let mut held = store.read(&rows)?;
    let mut now = RowBatches::open_holding(observed)?.read(&rows)?;
    for instance in held.iter_mut().chain(&mut now) {
        stabilize_instance_references(instance, &ids);
    }
    if canonicalize_instances(&mut held).is_err() || canonicalize_instances(&mut now).is_err() {
        return Ok(None);
    }
    let no_ids = AHashMap::new();
    let paired = PairedStoreIds {
        service: store_service(&roots),
        left: &no_ids,
        right: &no_ids,
    };
    let same = held.iter().zip(&now).all(|(held, now)| {
        (held.class_name == "PackageLink" || values_equal_with_ids(held, now, paired))
            && !instance_adds_values(held, now)
    });
    Ok(Some(match same {
        true => SettingsAlignment::Equivalent,
        false => SettingsAlignment::Changed(observed.to_vec()),
    }))
}

/// A pull's alignment for a caller that holds both stores decoded already:
/// the observed one straight from the captured state, never as bytes. Answers
/// what `align_pulled_settings_bytes_to_reference` answers for the stored
/// file `stored` and the bytes `observed_bytes` gives, which are only asked
/// for where the observed store is written as it came in.
pub(crate) fn align_pulled_settings_documents_to_reference(
    reference: SettingsBytecode,
    observed: SettingsBytecode,
    observed_bytes: &dyn Fn() -> Result<Vec<u8>>,
    started: std::time::Instant,
    stored: &[u8],
) -> Result<PulledAlignment> {
    let stored_as_observed = AtomicBool::new(false);
    let alignment = align_settings_documents(
        reference,
        observed,
        AlignmentInput {
            observed_bytes: ObservedBytes::Encode(observed_bytes),
            keep_viewport_camera: true,
            cache_key: None,
            started,
            stored_as_observed: Some(&stored_as_observed),
            previous: Some(stored),
        },
    )?;
    Ok(PulledAlignment {
        alignment,
        stored_as_observed: stored_as_observed.into_inner(),
    })
}

/// A pull's alignment, and whether the store it leaves on disk holds the
/// observed document, with the viewport camera a pull keeps: exactly so where
/// the store was left as it was, and as the encoder of documents writes that
/// document where the store was written.
pub(crate) struct PulledAlignment {
    pub(crate) alignment: SettingsAlignment,
    pub(crate) stored_as_observed: bool,
}

/// Compact per-instance metadata computed while streaming a store block or
/// captured chunk, allowing full-fidelity alignment without materializing
/// whole `SettingsBytecode` documents in memory.
#[derive(Clone, Copy)]
pub(crate) struct CompactRowMeta {
    pub(crate) exact_digest: [u8; 16],
    pub(crate) full_digest: [u8; 16],
    pub(crate) compared_digest: [u8; 16],
    pub(crate) unique_id_digest: [u8; 16],
    pub(crate) keys_hash: u64,
    pub(crate) strict_digest: u64,
    pub(crate) reflexive: bool,
    pub(crate) may_gain_values: bool,
    pub(crate) has_ref: bool,
}

struct CompactHasher {
    lo: ahash::AHasher,
    hi: ahash::AHasher,
}

impl CompactHasher {
    fn new() -> Self {
        use std::hash::BuildHasher as _;
        Self {
            lo: ahash::RandomState::with_seeds(
                0x243f_6a88_85a3_08d3,
                0x1319_8a2e_0370_7344,
                0xa409_3822_299f_31d0,
                0x082e_fa98_ec4e_6c89,
            )
            .build_hasher(),
            hi: ahash::RandomState::with_seeds(
                0x4528_21e6_38d0_1377,
                0xbe54_66cf_34e9_0c6c,
                0xc0ac_29b7_c97c_50dd,
                0x3f84_d5b5_b547_0917,
            )
            .build_hasher(),
        }
    }

    #[inline]
    fn update(&mut self, bytes: &[u8]) {
        use std::hash::Hasher as _;
        self.lo.write(bytes);
        self.hi.write(bytes);
    }

    #[inline]
    fn update_str(&mut self, text: &str) {
        self.update(&(text.len() as u64).to_le_bytes());
        self.update(text.as_bytes());
    }

    #[inline]
    fn finish(self) -> [u8; 16] {
        use std::hash::Hasher as _;
        let mut out = [0u8; 16];
        out[..8].copy_from_slice(&self.lo.finish().to_le_bytes());
        out[8..].copy_from_slice(&self.hi.finish().to_le_bytes());
        out
    }
}

/// Compact representation of a store document for streamed alignment: bare
/// instances retaining only reference-bearing properties/attributes and root
/// `CurrentCamera`, out-of-band `UniqueId` strings, per-row digests, and full
/// `Camera` rows for viewport preservation.
pub(crate) struct CompactDocument {
    pub(crate) document: SettingsBytecode,
    pub(crate) unique_ids: Vec<Option<Box<str>>>,
    pub(crate) meta: Vec<CompactRowMeta>,
    pub(crate) cameras: Vec<(usize, SettingsBytecodeInstance)>,
}

pub(crate) fn stabilize_instance_references(
    instance: &mut SettingsBytecodeInstance,
    ids: &[String],
) {
    stabilize_record_references(&mut instance.properties, ids);
    stabilize_record_references(&mut instance.attributes, ids);
}

fn digest_exact_value_and_check(
    digest: &mut CompactHasher,
    value: &Value,
    mut reflexive: Option<&mut bool>,
    may_gain_values: &mut bool,
) {
    if let Value::Object(_) = value
        && let Some(held_digest) = crate::settings::held::digest_once(value, |resolved| {
            let mut sub = Sha256::new();
            digest_value(&mut sub, resolved);
            let whole = <[u8; 32]>::from(sub.finalize());
            <[u8; 16]>::try_from(&whole[..16]).unwrap()
        })
    {
        digest.update(&[8]);
        digest.update(&held_digest);
        return;
    }
    match value {
        Value::Null => digest.update(&[0]),
        Value::Bool(flag) => digest.update(&[1, u8::from(*flag)]),
        Value::Number(number) => {
            if let Some(v) = number.as_u64() {
                digest.update(&[2]);
                digest.update(&v.to_le_bytes());
            } else if let Some(v) = number.as_i64() {
                digest.update(&[3]);
                digest.update(&v.to_le_bytes());
            } else {
                let f = number.as_f64().unwrap_or(f64::NAN);
                let bits = if f == 0.0 {
                    0.0f64.to_bits()
                } else {
                    f.to_bits()
                };
                digest.update(&[4]);
                digest.update(&bits.to_le_bytes());
            }
        }
        Value::String(text) => {
            digest.update(&[5]);
            digest.update_str(text);
        }
        Value::Array(items) => {
            digest.update(&[6]);
            digest.update(&(items.len() as u64).to_le_bytes());
            for item in items {
                digest_exact_value_and_check(
                    digest,
                    item,
                    reflexive.as_deref_mut(),
                    may_gain_values,
                );
            }
        }
        Value::Object(map) => {
            digest.update(&[7]);
            digest.update(&(map.len() as u64).to_le_bytes());
            let check_refl = reflexive.as_deref().is_some_and(|r| *r);
            let mut need_cframe_components = false;
            let mut saw_cframe_components = false;
            let mut need_enum_field = false;
            let mut saw_enum_field = false;
            let single_key = map.len() == 1;
            if map.get("_type").and_then(Value::as_str) == Some("EnumItem")
                && map
                    .get("enumType")
                    .and_then(Value::as_str)
                    .is_none_or(str::is_empty)
            {
                *may_gain_values = true;
            }
            for (k, v) in map {
                if check_refl {
                    let ks = k.as_str();
                    if ks == "_type" {
                        if let Some(type_name) = v.as_str() {
                            match type_name {
                                "CFrame" => need_cframe_components = true,
                                "EnumItem" => need_enum_field = true,
                                "NumberSequence" | "ColorSequence" | "Font" => {
                                    if let Some(refl) = reflexive.as_deref_mut() {
                                        *refl = false;
                                    }
                                }
                                _ => {}
                            }
                        }
                    } else if single_key && matches!(ks, "NumberSequence" | "ColorSequence" | "Ref")
                    {
                        if let Some(refl) = reflexive.as_deref_mut() {
                            *refl = false;
                        }
                    } else if need_cframe_components && ks == "components" {
                        saw_cframe_components = matches!(
                            v,
                            Value::Array(arr) if arr.len() == 12 && arr.iter().all(Value::is_number)
                        );
                    } else if need_enum_field
                        && ((ks == "value" && v.is_u64()) || (ks == "name" && v.is_string()))
                    {
                        saw_enum_field = true;
                    }
                }
                digest.update_str(k);
                digest_exact_value_and_check(digest, v, reflexive.as_deref_mut(), may_gain_values);
            }
            if check_refl
                && ((need_cframe_components && !saw_cframe_components)
                    || (need_enum_field && !saw_enum_field))
                && let Some(refl) = reflexive
            {
                *refl = false;
            }
        }
    }
}

fn value_has_untyped_enum(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            map.get("_type").and_then(Value::as_str) == Some("EnumItem")
                && map
                    .get("enumType")
                    .and_then(Value::as_str)
                    .is_none_or(str::is_empty)
                || map.values().any(value_has_untyped_enum)
        }
        Value::Array(values) => values.iter().any(value_has_untyped_enum),
        _ => false,
    }
}

/// Hashes the value of a stable non-ref property into `keys_hash` whenever
/// `reconciliation_values_equal(..., false)` compares that value strictly
/// (no float32 tolerance, no optional `EnumItem.enumType`, no Font filtering).
/// Values with any non-exact rule contribute a fixed sentinel so equal values
/// under `reconciliation_values_equal(..., false)` are mathematically guaranteed
/// to produce the exact same `keys_hash`.
fn hash_strict_identity_value(value: &Value, hasher: &mut impl std::hash::Hasher) {
    use std::hash::Hash as _;
    if let Value::Object(_) = value
        && let Some(held_digest) = crate::settings::held::digest_once(value, |resolved| {
            let mut sub = Sha256::new();
            digest_value(&mut sub, resolved);
            let whole = <[u8; 32]>::from(sub.finalize());
            <[u8; 16]>::try_from(&whole[..16]).unwrap()
        })
    {
        0x51u8.hash(hasher);
        held_digest.hash(hasher);
        return;
    }
    let value = typed_scalar(value);
    match value {
        Value::Null => 0x00u8.hash(hasher),
        Value::Bool(flag) => {
            0x01u8.hash(hasher);
            flag.hash(hasher);
        }
        Value::Number(number) => {
            if let Some(i) = number
                .as_i64()
                .map(i128::from)
                .or_else(|| number.as_u64().map(i128::from))
            {
                0x02u8.hash(hasher);
                i.hash(hasher);
            } else if let Some(f) = number.as_f64() {
                if f.is_finite()
                    && f.fract() == 0.0
                    && f >= (i64::MIN as f64)
                    && f <= (u64::MAX as f64)
                {
                    let i = f as i128;
                    if (i as f64) == f {
                        0x02u8.hash(hasher);
                        i.hash(hasher);
                        return;
                    }
                }
                0x03u8.hash(hasher);
                let bits = if f == 0.0 {
                    0.0f64.to_bits()
                } else {
                    f.to_bits()
                };
                bits.hash(hasher);
            } else {
                0xffu8.hash(hasher);
            }
        }
        Value::String(text) => {
            0x04u8.hash(hasher);
            text.hash(hasher);
        }
        Value::Object(map) => {
            let type_name = map.get("_type").and_then(Value::as_str);
            if type_name == Some("BinaryString")
                && map.len() == 2
                && let Some(b64) = map.get("base64").and_then(Value::as_str)
            {
                0x05u8.hash(hasher);
                b64.hash(hasher);
            } else if type_name == Some("SharedString")
                && map.len() == 2
                && map.get("base64").and_then(Value::as_str).is_some()
            {
                let mut sub = Sha256::new();
                digest_value(&mut sub, value);
                let whole = <[u8; 32]>::from(sub.finalize());
                0x51u8.hash(hasher);
                whole[..16].hash(hasher);
            } else {
                0xffu8.hash(hasher);
            }
        }
        Value::Array(_) => 0xffu8.hash(hasher),
    }
}

/// Strips `instance` down to its compact form (keeping only root `CurrentCamera`
/// and reference-bearing properties/attributes, freeing empty `BTreeMap` nodes)
/// and returns its out-of-band `UniqueId`, compact metadata, and a full clone
/// when `instance.class_name == "Camera"`.
pub(crate) fn compact_row(
    instance: &mut SettingsBytecodeInstance,
) -> (
    Option<Box<str>>,
    CompactRowMeta,
    Option<SettingsBytecodeInstance>,
) {
    use std::hash::{Hash as _, Hasher as _};

    let database = rbx_reflection_database::get().ok();
    let camera = (instance.class_name == "Camera").then(|| instance.clone());
    let unique_id = persistent_identity(instance).map(Box::<str>::from);
    let mut exact = CompactHasher::new();
    let mut full = CompactHasher::new();
    let mut compared = CompactHasher::new();
    let mut unique_id_digest = [0u8; 16];
    let mut keys_hasher = fixed_identity_hasher();
    let mut strict_hasher = fixed_identity_hasher();
    let mut reflexive = true;
    let has = |name: &str| instance.properties.contains_key(name);
    let mut may_gain_values =
        lacks_mesh_volume(&instance.class_name, has) || lacks_settings(&instance.class_name, has);
    let mut has_ref = false;
    let is_root = instance.parent_index.is_none();
    let mut kept_props = Map::new();
    let mut kept_attrs = Map::new();

    exact.update(&[0x11]);
    full.update(&[0x11]);
    compared.update(&[0x11]);
    0x11u8.hash(&mut keys_hasher);
    0x11u8.hash(&mut strict_hasher);
    for (name, value) in std::mem::take(&mut instance.properties) {
        let contains_ref = matches!(value, Value::Array(_) | Value::Object(_))
            && reconciliation_value_contains_reference(&value);
        if contains_ref {
            has_ref = true;
            if !may_gain_values {
                may_gain_values = value_has_untyped_enum(&value);
            }
            kept_props.insert(name, value);
            continue;
        }
        let mut entry_digest = CompactHasher::new();
        let stable = property_name_is_stable_no_ref(&name, &value);
        let mut prop_untyped = false;
        digest_exact_value_and_check(
            &mut entry_digest,
            &value,
            stable.then_some(&mut reflexive),
            &mut prop_untyped,
        );
        may_gain_values |= prop_untyped;
        let val_hash = entry_digest.finish();
        if name == "UniqueId" {
            unique_id_digest = val_hash;
        } else {
            full.update(&[1]);
            full.update_str(&name);
            full.update(&val_hash);
        }
        if !reconciliation_property_is_engine_state(database, &instance.class_name, &name, &value) {
            compared.update(&[1]);
            compared.update_str(&name);
            compared.update(&val_hash);
            if matches!(value, Value::Bool(_) | Value::String(_))
                && name != "Tags"
                && !is_asset_reference_property(&instance.class_name, &name)
                && !reconciliation_property_is_unknown_when_absent(
                    database,
                    &instance.class_name,
                    &name,
                )
            {
                name.hash(&mut strict_hasher);
                val_hash.hash(&mut strict_hasher);
            }
        }
        if stable {
            exact.update(&[1]);
            exact.update_str(&name);
            exact.update(&val_hash);
            name.hash(&mut keys_hasher);
            hash_strict_identity_value(&value, &mut keys_hasher);
        }
        if is_root && name == "CurrentCamera" {
            kept_props.insert(name, value);
        }
    }

    exact.update(&[0x22]);
    full.update(&[0x22]);
    compared.update(&[0x22]);
    0x22u8.hash(&mut keys_hasher);
    0x22u8.hash(&mut strict_hasher);
    for (name, value) in std::mem::take(&mut instance.attributes) {
        let contains_ref = matches!(value, Value::Array(_) | Value::Object(_))
            && reconciliation_value_contains_reference(&value);
        if contains_ref {
            has_ref = true;
            if !may_gain_values {
                may_gain_values = value_has_untyped_enum(&value);
            }
            kept_attrs.insert(name, value);
            continue;
        }
        let mut entry_digest = CompactHasher::new();
        let mut attr_untyped = false;
        digest_exact_value_and_check(
            &mut entry_digest,
            &value,
            Some(&mut reflexive),
            &mut attr_untyped,
        );
        may_gain_values |= attr_untyped;
        let val_hash = entry_digest.finish();
        full.update(&[1]);
        full.update_str(&name);
        full.update(&val_hash);
        if !is_engine_managed_attribute(&name) {
            compared.update(&[1]);
            compared.update_str(&name);
            compared.update(&val_hash);
            if matches!(value, Value::Bool(_) | Value::String(_)) {
                name.hash(&mut strict_hasher);
                val_hash.hash(&mut strict_hasher);
            }
        }
        exact.update(&[1]);
        exact.update_str(&name);
        exact.update(&val_hash);
        name.hash(&mut keys_hasher);
        hash_strict_identity_value(&value, &mut keys_hasher);
    }

    instance.properties = kept_props;
    instance.attributes = kept_attrs;
    let meta = CompactRowMeta {
        exact_digest: exact.finish(),
        full_digest: full.finish(),
        compared_digest: compared.finish(),
        unique_id_digest,
        keys_hash: keys_hasher.finish(),
        strict_digest: strict_hasher.finish(),
        reflexive,
        may_gain_values,
        has_ref,
    };
    (unique_id, meta, camera)
}

type HydrateRowsFn<'a> =
    &'a (dyn Fn(&[usize]) -> Result<Vec<(usize, SettingsBytecodeInstance)>> + Sync);

struct CompactMatching<'a> {
    ref_unique_ids: &'a [Option<Box<str>>],
    obs_unique_ids: &'a [Option<Box<str>>],
    ref_meta: &'a [CompactRowMeta],
    obs_meta: &'a [CompactRowMeta],
    hydrate_ref: HydrateRowsFn<'a>,
    hydrate_obs: HydrateRowsFn<'a>,
}

fn persistent_identity_index_from_slice(
    unique_ids: &[Option<Box<str>>],
) -> AHashMap<&str, Option<usize>> {
    let mut result = AHashMap::new();
    for (index, id) in unique_ids.iter().enumerate() {
        if let Some(id) = id.as_deref() {
            result
                .entry(id)
                .and_modify(|value| *value = None)
                .or_insert(Some(index));
        }
    }
    result
}

/// The rows of two compact documents, told apart by the exact digest each row carries.
struct CompactContent<'a> {
    reference: &'a SettingsBytecode,
    ref_meta: &'a [CompactRowMeta],
    observed: &'a SettingsBytecode,
    obs_meta: &'a [CompactRowMeta],
}

impl CompactContent<'_> {
    fn hash(instance: &SettingsBytecodeInstance, digest: &[u8; 16]) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = fixed_identity_hasher();
        instance.name.hash(&mut hasher);
        instance.class_name.hash(&mut hasher);
        digest.hash(&mut hasher);
        hasher.finish()
    }

    fn digest(&self, (observed, index): (bool, usize)) -> &[u8; 16] {
        if observed {
            &self.obs_meta[index].exact_digest
        } else {
            &self.ref_meta[index].exact_digest
        }
    }
}

impl SubtreeContent for CompactContent<'_> {
    fn reference(&self, index: usize) -> (u64, bool) {
        let meta = &self.ref_meta[index];
        (
            Self::hash(&self.reference.instances[index], &meta.exact_digest),
            meta.reflexive,
        )
    }

    fn observed(&self, index: usize) -> u64 {
        Self::hash(
            &self.observed.instances[index],
            &self.obs_meta[index].exact_digest,
        )
    }

    fn same(&self, left: (bool, usize), right: (bool, usize)) -> bool {
        self.digest(left) == self.digest(right)
    }
}

const COMPACT_HYDRATE_BATCH: usize = 16_384;

/// Runs only the O(1) exact-subtree fast path (reading zero properties).
fn exact_subtree_fast_proposals(
    reference_graph: &ReferenceGraph,
    observed_graph: &ReferenceGraph,
    assigned_observed: &[Option<usize>],
    exact: &ExactSubtreeKeys,
    observed_group: &[usize],
    candidates: &[usize],
) -> (Vec<Option<usize>>, Vec<(usize, usize)>) {
    let unreferenced = |index: usize| !observed_graph.has_edges(index);
    let mut results: Vec<Option<usize>> = vec![None; observed_group.len()];
    let mut fallback: Vec<(usize, usize)> = Vec::new();
    if candidates.len() <= 8 {
        let mut eligible = [(0usize, 0usize); 8];
        let mut eligible_len = 0usize;
        for &candidate in candidates {
            let key = exact.keys.0[candidate];
            if key == 0 || reference_graph.has_outgoing(candidate) {
                continue;
            }
            if reference_graph
                .incoming(candidate)
                .iter()
                .any(|edge| assigned_observed[edge.source].is_some())
            {
                continue;
            }
            eligible[eligible_len] = (key, candidate);
            eligible_len += 1;
        }
        for (pos, &index) in observed_group.iter().enumerate() {
            if unreferenced(index) {
                let obs_key = exact.keys.1[index];
                if obs_key != 0 {
                    let mut first_cand = None;
                    let mut count = 0usize;
                    for &(key, cand) in &eligible[..eligible_len] {
                        if key == obs_key {
                            if first_cand.is_none() {
                                first_cand = Some(cand);
                            }
                            count += 1;
                        }
                    }
                    if let Some(candidate) = first_cand
                        && exact.ref_reflexive[candidate]
                    {
                        if count == 1 {
                            results[pos] = Some(candidate);
                        }
                        continue;
                    }
                }
            }
            fallback.push((pos, index));
        }
    } else {
        let mut by_subtree: AHashMap<usize, (usize, usize)> =
            AHashMap::with_capacity(candidates.len());
        for &candidate in candidates {
            let key = exact.keys.0[candidate];
            if key == 0 || reference_graph.has_outgoing(candidate) {
                continue;
            }
            if reference_graph
                .incoming(candidate)
                .iter()
                .any(|edge| assigned_observed[edge.source].is_some())
            {
                continue;
            }
            by_subtree
                .entry(key)
                .and_modify(|(_, count)| *count += 1)
                .or_insert((candidate, 1));
        }
        for (pos, &index) in observed_group.iter().enumerate() {
            if unreferenced(index) {
                let obs_key = exact.keys.1[index];
                if obs_key != 0
                    && let Some(&(candidate, count)) = by_subtree.get(&obs_key)
                    && exact.ref_reflexive[candidate]
                {
                    if count == 1 {
                        results[pos] = Some(candidate);
                    }
                    continue;
                }
            }
            fallback.push((pos, index));
        }
    }
    (results, fallback)
}

fn score_fallback_entries(
    context: &IdentityScoreContext<'_>,
    representatives: &[usize],
    multiplicities: &AHashMap<usize, usize>,
    content_index: Option<&IdentityCandidateIndex>,
    fallback: &[(usize, usize)],
) -> Vec<(usize, usize)> {
    let unreferenced = |index: usize| !context.observed_graph.has_edges(index);
    let propose = |&(pos, index): &(usize, usize)| {
        let mut best = None;
        let mut best_candidate = None;
        let mut tied = false;
        let obs_inst = context.observed.get(index);
        let narrowed_range = content_index
            .filter(|_| unreferenced(index))
            .and_then(|lookup| lookup.matching_range(obs_inst));
        let secondary_filter = narrowed_range
            .as_ref()
            .filter(|range| range.len() > 4)
            .and_then(|_| content_index?.secondary.as_ref())
            .and_then(|(sec_field, sec_values)| {
                let val = sec_field.read(obs_inst)?;
                Some((val, identity_number_radius(val), sec_values.as_slice()))
            });
        let mut visit_candidate = |candidate: usize| {
            let Some(score) = identity_score(context, candidate, index) else {
                return;
            };
            match best {
                None => {
                    best = Some(score);
                    best_candidate = Some(candidate);
                    tied = multiplicities[&candidate] > 1;
                }
                Some(current) if score > current => {
                    best = Some(score);
                    best_candidate = Some(candidate);
                    tied = multiplicities[&candidate] > 1;
                }
                Some(current) if score == current => tied = true,
                _ => {}
            }
        };
        if let Some(range) = narrowed_range {
            let values = &content_index.unwrap().values;
            for slot in range {
                if let Some((sec_val, sec_radius, sec_values)) = secondary_filter {
                    let cand_sec = sec_values[slot];
                    if cand_sec.is_finite() && (cand_sec - sec_val).abs() > sec_radius {
                        continue;
                    }
                }
                visit_candidate(values[slot].1);
            }
        } else {
            for &candidate in representatives {
                visit_candidate(candidate);
            }
        }
        best_candidate
            .filter(|_| !tied)
            .map(|candidate| (pos, candidate))
    };
    if fallback.len() >= 32 && rayon::current_num_threads() > 1 {
        fallback.par_iter().filter_map(propose).collect()
    } else {
        fallback.iter().filter_map(propose).collect()
    }
}

/// Filters a ref-free group's fallback observed rows and candidate
/// representatives using `CompactRowMeta` alone (zero hydration):
/// 1. Any observed row whose `keys_hash` matches zero candidates can never have
///    `holds_same_content == true` (and has no reference evidence), so it scores
///    `None` for every candidate.
/// 2. When no candidate matches an observed row's exact subtree key, every
///    candidate has `subtree_matches == false`, so any observed row with >= 2
///    candidates matching its `exact_digest` (with `reflexive == true`) is
///    guaranteed tied at the maximum possible score `(false, 0, true, false)`.
/// 3. Any candidate representative whose `keys_hash` matches no remaining
///    observed row cannot score for any remaining observed row.
fn prune_ref_free_fallback(
    fallback: Vec<(usize, usize)>,
    representatives: Vec<usize>,
    multiplicities: &AHashMap<usize, usize>,
    exact: Option<&ExactSubtreeKeys>,
    ref_meta: &[CompactRowMeta],
    obs_meta: &[CompactRowMeta],
) -> (Vec<(usize, usize)>, Vec<usize>) {
    if fallback.is_empty() || representatives.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let mut ref_keys = AHashSet::with_capacity(representatives.len().min(64));
    let mut ref_exact_counts: AHashMap<[u8; 16], usize> = AHashMap::new();
    let mut ref_nonrefl_subtrees = AHashSet::new();
    for &rep in &representatives {
        let meta = ref_meta[rep];
        ref_keys.insert(meta.keys_hash);
        if meta.reflexive {
            *ref_exact_counts.entry(meta.exact_digest).or_default() += multiplicities[&rep];
        }
        if let Some(exact) = exact
            && !exact.ref_reflexive[rep]
            && exact.keys.0[rep] != 0
        {
            ref_nonrefl_subtrees.insert(exact.keys.0[rep]);
        }
    }
    let mut obs_keys_needed = AHashSet::new();
    let mut pruned_fallback = Vec::with_capacity(fallback.len());
    for (pos, obs_idx) in fallback {
        let meta = obs_meta[obs_idx];
        if !ref_keys.contains(&meta.keys_hash) {
            continue;
        }
        let could_have_subtree_match = exact.is_some_and(|exact| {
            let k = exact.keys.1[obs_idx];
            k != 0 && ref_nonrefl_subtrees.contains(&k)
        });
        if !could_have_subtree_match
            && ref_exact_counts
                .get(&meta.exact_digest)
                .is_some_and(|&count| count >= 2)
        {
            continue;
        }
        obs_keys_needed.insert(meta.keys_hash);
        pruned_fallback.push((pos, obs_idx));
    }
    if pruned_fallback.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let pruned_reps: Vec<usize> = representatives
        .into_iter()
        .filter(|&rep| obs_keys_needed.contains(&ref_meta[rep].keys_hash))
        .collect();
    (pruned_fallback, pruned_reps)
}

struct CompactRefBearingBatch {
    end_group_idx: usize,
    ref_indices: Vec<usize>,
    obs_indices: Vec<usize>,
}

enum RepKeysBucket {
    SingleReflexive([u8; 16], Vec<usize>),
    Many(Vec<usize>),
}

struct RepKeysIndex {
    by_keys: AHashMap<u64, RepKeysBucket>,
}

impl RepKeysIndex {
    fn build(representatives: &[usize], ref_meta: &[CompactRowMeta]) -> Self {
        let mut by_keys: AHashMap<u64, RepKeysBucket> =
            AHashMap::with_capacity(representatives.len());
        for &rep in representatives {
            let m = ref_meta[rep];
            by_keys
                .entry(m.keys_hash)
                .and_modify(|bucket| match bucket {
                    RepKeysBucket::SingleReflexive(digest, reps) => {
                        reps.push(rep);
                        if !(m.reflexive && m.exact_digest == *digest) {
                            let all = std::mem::take(reps);
                            *bucket = RepKeysBucket::Many(all);
                        }
                    }
                    RepKeysBucket::Many(reps) => reps.push(rep),
                })
                .or_insert_with(|| {
                    if m.reflexive {
                        RepKeysBucket::SingleReflexive(m.exact_digest, vec![rep])
                    } else {
                        RepKeysBucket::Many(vec![rep])
                    }
                });
        }
        Self { by_keys }
    }

    fn is_obs_ambiguous(&self, obs_m: CompactRowMeta) -> bool {
        match self.by_keys.get(&obs_m.keys_hash) {
            None => false,
            Some(RepKeysBucket::SingleReflexive(digest, _)) => *digest != obs_m.exact_digest,
            Some(RepKeysBucket::Many(_)) => true,
        }
    }

    fn collect_ambiguous_reps(
        &self,
        obs_m: CompactRowMeta,
        added_buckets: &mut AHashSet<u64>,
        seen_ref: &mut AHashSet<usize>,
        need_ref: &mut Vec<usize>,
    ) -> bool {
        let reps = match self.by_keys.get(&obs_m.keys_hash) {
            None => return false,
            Some(RepKeysBucket::SingleReflexive(digest, _)) if *digest == obs_m.exact_digest => {
                return false;
            }
            Some(RepKeysBucket::SingleReflexive(_, reps) | RepKeysBucket::Many(reps)) => reps,
        };
        if added_buckets.insert(obs_m.keys_hash) {
            for &rep in reps {
                if seen_ref.insert(rep) {
                    need_ref.push(rep);
                }
            }
        }
        true
    }

    fn all_ambiguous_cached(
        &self,
        fallback: &[(usize, usize)],
        obs_meta: &[CompactRowMeta],
        ref_rows: &AHashMap<usize, SettingsBytecodeInstance>,
        obs_rows: &AHashMap<usize, SettingsBytecodeInstance>,
    ) -> bool {
        let mut checked_buckets: AHashSet<u64> = AHashSet::new();
        for &(_, o) in fallback {
            let obs_m = obs_meta[o];
            let reps = match self.by_keys.get(&obs_m.keys_hash) {
                None => continue,
                Some(RepKeysBucket::SingleReflexive(digest, _))
                    if *digest == obs_m.exact_digest =>
                {
                    continue;
                }
                Some(RepKeysBucket::SingleReflexive(_, reps) | RepKeysBucket::Many(reps)) => reps,
            };
            if !obs_rows.contains_key(&o) {
                return false;
            }
            if checked_buckets.insert(obs_m.keys_hash)
                && !reps.iter().all(|r| ref_rows.contains_key(r))
            {
                return false;
            }
        }
        true
    }
}

struct CompactRefBearingCache<'a> {
    compact: &'a CompactMatching<'a>,
    batches: std::collections::VecDeque<CompactRefBearingBatch>,
    loaded_end: Option<usize>,
    ref_rows: AHashMap<usize, SettingsBytecodeInstance>,
    obs_rows: AHashMap<usize, SettingsBytecodeInstance>,
}

impl<'a> CompactRefBearingCache<'a> {
    fn plan(
        groups: &[(IdentityGroupKey<'_>, GroupIndices)],
        ref_bearing_groups: &[(usize, &[usize])],
        inputs: &ScoreInputs<'_, '_>,
        compact: &'a CompactMatching<'a>,
    ) -> Self {
        let mut batches = std::collections::VecDeque::new();
        let mut cur_ref: Vec<usize> = Vec::new();
        let mut cur_obs: Vec<usize> = Vec::new();
        let mut cur_end = 0usize;
        for &(group_idx, candidates) in ref_bearing_groups {
            let observed_slice = groups[group_idx].1.as_slice();
            let (representatives, _) = compact_candidate_representatives(
                inputs.reference_graph,
                inputs.subtree_keys,
                compact.ref_meta,
                candidates,
            );
            let rep_index = RepKeysIndex::build(&representatives, compact.ref_meta);
            let mut need_ref = Vec::new();
            let mut need_obs = Vec::new();
            let mut seen_ref = AHashSet::new();
            let mut added_many = AHashSet::new();
            let mut any_unref_ambiguous = false;
            for &obs_idx in observed_slice {
                let obs_m = compact.obs_meta[obs_idx];
                if rep_index.collect_ambiguous_reps(
                    obs_m,
                    &mut added_many,
                    &mut seen_ref,
                    &mut need_ref,
                ) {
                    need_obs.push(obs_idx);
                    if !inputs.observed_graph.has_edges(obs_idx) {
                        any_unref_ambiguous = true;
                    }
                }
            }
            if need_obs.is_empty() {
                continue;
            }
            if representatives.len() >= 32 && any_unref_ambiguous {
                for &rep in &representatives {
                    if seen_ref.insert(rep) {
                        need_ref.push(rep);
                    }
                }
            }
            if need_ref.len() + need_obs.len() > COMPACT_HYDRATE_BATCH {
                if !cur_obs.is_empty() {
                    batches.push_back(CompactRefBearingBatch {
                        end_group_idx: cur_end,
                        ref_indices: std::mem::take(&mut cur_ref),
                        obs_indices: std::mem::take(&mut cur_obs),
                    });
                }
                continue;
            }
            if !cur_obs.is_empty()
                && cur_ref.len() + cur_obs.len() + need_ref.len() + need_obs.len()
                    > COMPACT_HYDRATE_BATCH
            {
                batches.push_back(CompactRefBearingBatch {
                    end_group_idx: cur_end,
                    ref_indices: std::mem::take(&mut cur_ref),
                    obs_indices: std::mem::take(&mut cur_obs),
                });
            }
            cur_ref.extend(need_ref);
            cur_obs.extend(need_obs);
            cur_end = group_idx;
        }
        if !cur_obs.is_empty() {
            batches.push_back(CompactRefBearingBatch {
                end_group_idx: cur_end,
                ref_indices: cur_ref,
                obs_indices: cur_obs,
            });
        }
        Self {
            compact,
            batches,
            loaded_end: None,
            ref_rows: AHashMap::new(),
            obs_rows: AHashMap::new(),
        }
    }

    fn ensure_loaded(&mut self, group_idx: usize) -> Result<()> {
        if self.loaded_end.is_some_and(|end| group_idx <= end) {
            return Ok(());
        }
        while let Some(front) = self.batches.front() {
            if group_idx <= front.end_group_idx {
                let batch = self.batches.pop_front().unwrap();
                self.ref_rows.clear();
                self.obs_rows.clear();
                let (ref_res, obs_res) = rayon::join(
                    || (self.compact.hydrate_ref)(&batch.ref_indices),
                    || (self.compact.hydrate_obs)(&batch.obs_indices),
                );
                self.ref_rows = ref_res?.into_iter().collect();
                self.obs_rows = obs_res?.into_iter().collect();
                self.loaded_end = Some(batch.end_group_idx);
                return Ok(());
            }
            self.batches.pop_front();
        }
        self.ref_rows.clear();
        self.obs_rows.clear();
        self.loaded_end = None;
        Ok(())
    }
}

type ScoredProposals = (Vec<(usize, usize)>, std::time::Duration);

fn log_slow_identity_group(
    key: IdentityGroupKey<'_>,
    observed_count: usize,
    candidate_count: usize,
    elapsed: std::time::Duration,
) {
    if elapsed.as_millis() >= 10 {
        log_global(
            4,
            format_args!(
                "[renium] identity candidate group: parent={:?} name={:?} class={} observed={observed_count} candidates={candidate_count} elapsed_ms={:.1}",
                key.0,
                key.1,
                key.2,
                elapsed.as_secs_f64() * 1000.0,
            ),
        );
    }
}

type HydratedRows = AHashMap<usize, SettingsBytecodeInstance>;

/// The rows `hydrate` reads of `rows`, by their index.
fn hydrated(hydrate: HydrateRowsFn<'_>, rows: &[usize]) -> Result<HydratedRows> {
    Ok(hydrate(rows)?.into_iter().collect())
}

/// What an exact subtree says of `observed` among `candidates`, by position
/// in `observed`, and the positions it leaves to scoring.
fn first_pass(
    inputs: &ScoreInputs<'_, '_>,
    assigned_observed: &[Option<usize>],
    observed: &[usize],
    candidates: &[usize],
) -> (Vec<Option<usize>>, Vec<(usize, usize)>) {
    match inputs.subtree_keys {
        Some(exact) => exact_subtree_fast_proposals(
            inputs.reference_graph,
            inputs.observed_graph,
            assigned_observed,
            exact,
            observed,
            candidates,
        ),
        None => (
            vec![None; observed.len()],
            observed.iter().copied().enumerate().collect(),
        ),
    }
}

/// Each instance of `observed` with the candidate `results` gives its place.
fn proposals(observed: &[usize], results: &[Option<usize>]) -> Vec<(usize, usize)> {
    (observed.iter().zip(results))
        .filter_map(|(&index, candidate)| candidate.map(|candidate| (index, candidate)))
        .collect()
}

/// `score_fallback_entries` of `entries` over rows read from their stores.
fn score_hydrated(
    inputs: &ScoreInputs<'_, '_>,
    (assigned_reference, assigned_observed): (&[Option<usize>], &[Option<usize>]),
    (reference, observed): (&HydratedRows, &HydratedRows),
    (representatives, multiplicities): (&[usize], &AHashMap<usize, usize>),
    content_index: Option<&IdentityCandidateIndex>,
    entries: &[(usize, usize)],
) -> Vec<(usize, usize)> {
    let context = IdentityScoreContext {
        reference: RowSource::Hydrated(reference),
        observed: RowSource::Hydrated(observed),
        reference_graph: inputs.reference_graph,
        observed_graph: inputs.observed_graph,
        assigned_reference,
        assigned_observed,
        subtree_keys: inputs.subtree_keys.map(|exact| &exact.keys),
    };
    score_fallback_entries(
        &context,
        representatives,
        multiplicities,
        content_index,
        entries,
    )
}

fn score_compact_with_content_check(
    fallback: &[(usize, usize)],
    representatives: &[usize],
    multiplicities: &AHashMap<usize, usize>,
    inputs: &ScoreInputs<'_, '_>,
    (assigned_reference, assigned_observed): (&[Option<usize>], &[Option<usize>]),
    results: &mut [Option<usize>],
    content_matches_fn: impl Fn(usize, usize) -> bool + Sync,
) {
    let score_one = |&(pos, obs_idx): &(usize, usize)| {
        let mut best = None;
        let mut best_candidate = None;
        let mut tied = false;
        for &candidate in representatives {
            let Some(reference_evidence) = matching_reference_evidence(
                candidate,
                obs_idx,
                inputs.reference_graph,
                inputs.observed_graph,
                assigned_reference,
                assigned_observed,
            ) else {
                continue;
            };
            let content_matches = content_matches_fn(candidate, obs_idx);
            if reference_evidence == 0 && !content_matches {
                continue;
            }
            let score = IdentityScore {
                has_reference_evidence: reference_evidence != 0,
                reference_evidence,
                content_matches,
                subtree_matches: inputs.subtree_keys.is_some_and(|exact| {
                    exact.keys.0[candidate] != 0 && exact.keys.0[candidate] == exact.keys.1[obs_idx]
                }),
            };
            match best {
                None => {
                    best = Some(score);
                    best_candidate = Some(candidate);
                    tied = multiplicities[&candidate] > 1;
                }
                Some(current) if score > current => {
                    best = Some(score);
                    best_candidate = Some(candidate);
                    tied = multiplicities[&candidate] > 1;
                }
                Some(current) if score == current => tied = true,
                _ => {}
            }
        }
        best_candidate.filter(|_| !tied).map(|cand| (pos, cand))
    };
    let resolved: Vec<(usize, usize)> = if fallback.len() >= 32 && rayon::current_num_threads() > 1
    {
        fallback.par_iter().filter_map(score_one).collect()
    } else {
        fallback.iter().filter_map(score_one).collect()
    };
    for (pos, candidate) in resolved {
        results[pos] = Some(candidate);
    }
}

fn try_score_compact_from_cache(
    fallback: &[(usize, usize)],
    representatives: &[usize],
    multiplicities: &AHashMap<usize, usize>,
    inputs: &ScoreInputs<'_, '_>,
    assignments: (&[Option<usize>], &[Option<usize>]),
    compact: &CompactMatching<'_>,
    cache: (&CompactRefBearingCache<'_>, &RepKeysIndex),
) -> Option<Vec<(usize, usize)>> {
    let (cache, rep_index) = cache;
    let use_index = representatives.len() >= 32
        && fallback
            .iter()
            .any(|&(_, index)| !inputs.observed_graph.has_edges(index));
    let all_cached_present = if use_index {
        representatives
            .iter()
            .all(|r| cache.ref_rows.contains_key(r))
            && fallback.iter().all(|&(_, o)| {
                !rep_index.is_obs_ambiguous(compact.obs_meta[o]) || cache.obs_rows.contains_key(&o)
            })
    } else {
        rep_index.all_ambiguous_cached(fallback, compact.obs_meta, &cache.ref_rows, &cache.obs_rows)
    };
    if !all_cached_present {
        return None;
    }
    if use_index
        && fallback
            .iter()
            .all(|&(_, o)| cache.obs_rows.contains_key(&o))
    {
        let content_index =
            IdentityCandidateIndex::build(RowSource::Hydrated(&cache.ref_rows), representatives);
        return Some(score_hydrated(
            inputs,
            assignments,
            (&cache.ref_rows, &cache.obs_rows),
            (representatives, multiplicities),
            content_index.as_ref(),
            fallback,
        ));
    }
    let mut resolved = Vec::new();
    let mut temp = vec![None; fallback.len()];
    let local_fallback: Vec<(usize, usize)> = fallback
        .iter()
        .enumerate()
        .map(|(i, &(_, obs_idx))| (i, obs_idx))
        .collect();
    score_compact_with_content_check(
        &local_fallback,
        representatives,
        multiplicities,
        inputs,
        assignments,
        &mut temp,
        |candidate, obs_idx| {
            let ref_m = compact.ref_meta[candidate];
            let obs_m = compact.obs_meta[obs_idx];
            if ref_m.keys_hash != obs_m.keys_hash {
                false
            } else if ref_m.reflexive && ref_m.exact_digest == obs_m.exact_digest {
                true
            } else {
                holds_same_content_hint(
                    &cache.ref_rows[&candidate],
                    &cache.obs_rows[&obs_idx],
                    !inputs.reference_graph.has_outgoing(candidate),
                    !inputs.observed_graph.has_outgoing(obs_idx),
                )
            }
        },
    );
    for (local_i, &(pos, _)) in fallback.iter().enumerate() {
        if let Some(candidate) = temp[local_i] {
            resolved.push((pos, candidate));
        }
    }
    Some(resolved)
}

fn score_compact_single_group(
    observed_group: &[usize],
    candidates: &[usize],
    inputs: &ScoreInputs<'_, '_>,
    assignments: (&[Option<usize>], &[Option<usize>]),
    compact: &CompactMatching<'_>,
    cache: Option<(&mut CompactRefBearingCache<'_>, usize)>,
) -> Result<Vec<(usize, usize)>> {
    let (mut results, fallback) = first_pass(inputs, assignments.1, observed_group, candidates);
    if fallback.is_empty() {
        return Ok(proposals(observed_group, &results));
    }
    let (representatives, multiplicities) = compact_candidate_representatives(
        inputs.reference_graph,
        inputs.subtree_keys,
        compact.ref_meta,
        candidates,
    );
    let rep_index = RepKeysIndex::build(&representatives, compact.ref_meta);
    if !(fallback.iter()).any(|&(_, index)| rep_index.is_obs_ambiguous(compact.obs_meta[index])) {
        score_compact_with_content_check(
            &fallback,
            &representatives,
            &multiplicities,
            inputs,
            assignments,
            &mut results,
            |candidate, obs_idx| {
                let ref_m = compact.ref_meta[candidate];
                ref_m.reflexive && ref_m.exact_digest == compact.obs_meta[obs_idx].exact_digest
            },
        );
        return Ok(proposals(observed_group, &results));
    }

    if let Some((cache, group_idx)) = cache {
        cache.ensure_loaded(group_idx)?;
        if let Some(resolved) = try_score_compact_from_cache(
            &fallback,
            &representatives,
            &multiplicities,
            inputs,
            assignments,
            compact,
            (cache, &rep_index),
        ) {
            for (pos, candidate) in resolved {
                results[pos] = Some(candidate);
            }
            return Ok(proposals(observed_group, &results));
        }
    }

    let ref_rows = hydrated(compact.hydrate_ref, &representatives)?;
    let content_index = (representatives.len() > 1
        && (fallback.iter()).any(|&(_, index)| !inputs.observed_graph.has_edges(index)))
    .then(|| IdentityCandidateIndex::build(RowSource::Hydrated(&ref_rows), &representatives))
    .flatten();
    for chunk in fallback.chunks(COMPACT_HYDRATE_BATCH) {
        let wanted = chunk.iter().map(|&(_, index)| index).collect::<Vec<_>>();
        let obs_rows = hydrated(compact.hydrate_obs, &wanted)?;
        for (pos, candidate) in score_hydrated(
            inputs,
            assignments,
            (&ref_rows, &obs_rows),
            (&representatives, &multiplicities),
            content_index.as_ref(),
            chunk,
        ) {
            results[pos] = Some(candidate);
        }
    }
    Ok(proposals(observed_group, &results))
}

fn score_compact_ref_free_jobs(
    groups: &[(IdentityGroupKey<'_>, GroupIndices)],
    ref_free_jobs: &[(usize, Vec<usize>)],
    inputs: &ScoreInputs<'_, '_>,
    assigned_reference: &[Option<usize>],
    assigned_observed: &[Option<usize>],
    compact: &CompactMatching<'_>,
) -> Result<Vec<ScoredProposals>> {
    struct Pending<'g> {
        slot: usize,
        observed: &'g [usize],
        results: Vec<Option<usize>>,
        fallback: Vec<(usize, usize)>,
        representatives: Vec<usize>,
        multiplicities: AHashMap<usize, usize>,
    }

    let assignments = (assigned_reference, assigned_observed);
    let fast_pass = |(slot, (group_idx, candidates)): (usize, &(usize, Vec<usize>))| {
        let started = Instant::now();
        let observed = groups[*group_idx].1.as_slice();
        let (results, fallback) = first_pass(inputs, assigned_observed, observed, candidates);
        let (fallback, representatives, multiplicities) = if fallback.is_empty() {
            (fallback, Vec::new(), AHashMap::new())
        } else {
            let (representatives, multiplicities) = compact_candidate_representatives(
                inputs.reference_graph,
                inputs.subtree_keys,
                compact.ref_meta,
                candidates,
            );
            let (fallback, representatives) = prune_ref_free_fallback(
                fallback,
                representatives,
                &multiplicities,
                inputs.subtree_keys,
                compact.ref_meta,
                compact.obs_meta,
            );
            (fallback, representatives, multiplicities)
        };
        if fallback.is_empty() || representatives.is_empty() {
            return Ok((slot, (proposals(observed, &results), started.elapsed())));
        }
        Err(Box::new(Pending {
            slot,
            observed,
            results,
            fallback,
            representatives,
            multiplicities,
        }))
    };
    let outcomes: Vec<_> = if ref_free_jobs.len() >= 2 && rayon::current_num_threads() > 1 {
        (ref_free_jobs.par_iter().enumerate())
            .map(fast_pass)
            .collect()
    } else {
        ref_free_jobs.iter().enumerate().map(fast_pass).collect()
    };

    let mut scored: Vec<Option<ScoredProposals>> = vec![None; ref_free_jobs.len()];
    let mut pending = Vec::new();
    for outcome in outcomes {
        match outcome {
            Ok((slot, done)) => scored[slot] = Some(done),
            Err(job) => pending.push(*job),
        }
    }
    pending.sort_by_cached_key(|job| job.representatives.iter().copied().min().unwrap_or(0));

    let index_of = |rows: &AHashMap<usize, SettingsBytecodeInstance>, job: &Pending<'_>| {
        (job.representatives.len() > 1)
            .then(|| IdentityCandidateIndex::build(RowSource::Hydrated(rows), &job.representatives))
            .flatten()
    };
    let mut cursor = 0usize;
    while cursor < pending.len() {
        // A group too large for one batch reads its observed rows a batch
        // at a time; smaller groups share the rows of one read.
        if pending[cursor].fallback.len() > COMPACT_HYDRATE_BATCH {
            let job = &mut pending[cursor];
            let started = Instant::now();
            let ref_rows = hydrated(compact.hydrate_ref, &job.representatives)?;
            let content_index = index_of(&ref_rows, job);
            for chunk in job.fallback.chunks(COMPACT_HYDRATE_BATCH) {
                let wanted = chunk.iter().map(|&(_, index)| index).collect::<Vec<_>>();
                let obs_rows = hydrated(compact.hydrate_obs, &wanted)?;
                for (pos, candidate) in score_hydrated(
                    inputs,
                    assignments,
                    (&ref_rows, &obs_rows),
                    (&job.representatives, &job.multiplicities),
                    content_index.as_ref(),
                    chunk,
                ) {
                    job.results[pos] = Some(candidate);
                }
            }
            scored[job.slot] = Some((proposals(job.observed, &job.results), started.elapsed()));
            cursor += 1;
            continue;
        }

        let batch_start = cursor;
        let (mut wanted_reference, mut wanted_observed) = (Vec::new(), Vec::new());
        while cursor < pending.len() {
            let job = &pending[cursor];
            if cursor > batch_start
                && wanted_reference.len()
                    + wanted_observed.len()
                    + job.representatives.len()
                    + job.fallback.len()
                    > COMPACT_HYDRATE_BATCH
            {
                break;
            }
            wanted_reference.extend_from_slice(&job.representatives);
            wanted_observed.extend(job.fallback.iter().map(|&(_, index)| index));
            cursor += 1;
        }
        let (ref_rows, obs_rows) = rayon::join(
            || hydrated(compact.hydrate_ref, &wanted_reference),
            || hydrated(compact.hydrate_obs, &wanted_observed),
        );
        let (ref_rows, obs_rows) = (ref_rows?, obs_rows?);
        let batch = &mut pending[batch_start..cursor];
        let score_one = |job: &mut Pending<'_>| {
            let started = Instant::now();
            let content_index = index_of(&ref_rows, job);
            for (pos, candidate) in score_hydrated(
                inputs,
                assignments,
                (&ref_rows, &obs_rows),
                (&job.representatives, &job.multiplicities),
                content_index.as_ref(),
                &job.fallback,
            ) {
                job.results[pos] = Some(candidate);
            }
            (
                job.slot,
                (proposals(job.observed, &job.results), started.elapsed()),
            )
        };
        let done: Vec<(usize, ScoredProposals)> =
            if batch.len() >= 2 && rayon::current_num_threads() > 1 {
                batch.par_iter_mut().map(score_one).collect()
            } else {
                batch.iter_mut().map(score_one).collect()
            };
        for (slot, result) in done {
            scored[slot] = Some(result);
        }
    }

    Ok(scored.into_iter().map(Option::unwrap).collect())
}

fn compact_persistent_identities_follow_mapping(
    ref_doc: &SettingsBytecode,
    ref_unique_ids: &[Option<Box<str>>],
    obs_doc: &SettingsBytecode,
    obs_unique_ids: &[Option<Box<str>>],
    reference_position: impl Fn(usize) -> Option<usize>,
) -> bool {
    let reference_ids = persistent_identity_index_from_slice(ref_unique_ids);
    if reference_ids.is_empty() {
        return true;
    }
    let observed_ids = persistent_identity_index_from_slice(obs_unique_ids);
    observed_ids.iter().all(|(id, observed_index)| {
        let (Some(reference_index), Some(observed_index)) =
            (reference_ids.get(id).copied().flatten(), *observed_index)
        else {
            return true;
        };
        reference_position(observed_index) == Some(reference_index)
            || is_reconciliation_protected_workspace_camera(ref_doc, reference_index)
                && is_reconciliation_protected_workspace_camera(obs_doc, observed_index)
    })
}

fn compact_reference_viewport_camera(compact: &CompactDocument) -> Option<ReferenceViewportCamera> {
    let root =
        compact.document.instances.iter().find(|instance| {
            instance.parent_index.is_none() && instance.class_name == "Workspace"
        })?;
    Some(ReferenceViewportCamera {
        root_names_camera: root.properties.contains_key("CurrentCamera"),
        current: workspace_current_camera_index(&compact.document)
            .map(|index| compact.document.instances[index].settings_id.clone()),
        cameras: compact.cameras.clone(),
    })
}

fn compact_viewport_camera_lacks_enum_types(compact: &CompactDocument) -> bool {
    let Some(index) = workspace_current_camera_index(&compact.document) else {
        return false;
    };
    compact
        .cameras
        .iter()
        .find(|(cam_idx, _)| *cam_idx == index)
        .is_some_and(|(_, cam)| instance_lacks_enum_types(cam))
}

fn compact_kept_camera<'a>(
    viewport_camera: Option<&'a ReferenceViewportCamera>,
    obs_doc: &SettingsBytecode,
    obs_cameras: &[(usize, SettingsBytecodeInstance)],
    obs_camera_id: Option<&str>,
) -> Option<(usize, &'a SettingsBytecodeInstance)> {
    let reference = viewport_camera?;
    let index = workspace_current_camera_index(obs_doc)?;
    let id = obs_camera_id.unwrap_or(obs_doc.instances[index].settings_id.as_str());
    let saved = reference.saved(id, obs_camera_id.is_none().then_some(index))?;
    let obs_cam = obs_cameras
        .iter()
        .find(|(cam_idx, _)| *cam_idx == index)
        .map(|(_, cam)| cam);
    // Under other ids than before, the same reference is to another instance.
    if let Some(obs_cam) = obs_cam
        && (obs_camera_id.is_none() || !refers_to_instances(saved))
        && obs_cam.properties == saved.properties
        && obs_cam.attributes == saved.attributes
    {
        return None;
    }
    Some((index, saved))
}

fn compact_same_instances(
    reference: &CompactDocument,
    observed: &CompactDocument,
    kept_camera: Option<(usize, &SettingsBytecodeInstance)>,
) -> bool {
    reference.document.instances.len() == observed.document.instances.len()
        && reference
            .document
            .instances
            .par_iter()
            .enumerate()
            .all(|(i, ref_inst)| {
                let obs_inst = &observed.document.instances[i];
                if ref_inst.settings_id != obs_inst.settings_id
                    || ref_inst.name != obs_inst.name
                    || ref_inst.class_name != obs_inst.class_name
                    || ref_inst.parent_index != obs_inst.parent_index
                {
                    return false;
                }
                if let Some((cam_idx, saved_cam)) = kept_camera
                    && cam_idx == i
                {
                    return reference
                        .cameras
                        .iter()
                        .find(|(idx, _)| *idx == i)
                        .is_some_and(|(_, ref_cam)| {
                            ref_cam.properties == saved_cam.properties
                                && ref_cam.attributes == saved_cam.attributes
                        });
                }
                reference.meta[i].full_digest == observed.meta[i].full_digest
                    && reference.meta[i].unique_id_digest == observed.meta[i].unique_id_digest
                    && ref_inst.properties == obs_inst.properties
                    && ref_inst.attributes == obs_inst.attributes
            })
}

fn compact_positional_values_equivalent(
    reference: &CompactDocument,
    observed: &CompactDocument,
    hydrate_ref: HydrateRowsFn<'_>,
    hydrate_obs: HydrateRowsFn<'_>,
    identity_checks: Option<&[bool]>,
    preserve_viewport: bool,
    kept_camera: Option<(usize, &SettingsBytecodeInstance)>,
) -> Result<bool> {
    if workspace_current_camera_index(&reference.document)
        != workspace_current_camera_index(&observed.document)
    {
        return Ok(false);
    }
    let count = observed.document.instances.len();
    // Only a reference asks which row an id names.
    let (by_id, none) = (OnceLock::new(), [AHashMap::new(), AHashMap::new()]);
    let service = store_service(&reference.document);
    let ids = |row: usize| {
        let holds_reference = reference.meta[row].has_ref || observed.meta[row].has_ref;
        let [left, right] = if holds_reference || kept_camera.is_some_and(|(at, _)| at == row) {
            by_id.get_or_init(|| {
                [reference, observed].map(|side| {
                    (side.document.instances.iter().enumerate())
                        .map(|(index, instance)| (instance.settings_id.as_str(), index))
                        .collect::<AHashMap<_, _>>()
                })
            })
        } else {
            &none
        };
        PairedStoreIds {
            service,
            left,
            right,
        }
    };

    let mut high_prio: Vec<usize> = Vec::new();
    let mut low_prio: Vec<usize> = Vec::new();
    for i in 0..count {
        let ref_inst = &reference.document.instances[i];
        let obs_inst = &observed.document.instances[i];
        let is_kept_cam = kept_camera.is_some_and(|(idx, _)| idx == i);
        if !preserve_viewport
            && !is_kept_cam
            && reference.meta[i].unique_id_digest != observed.meta[i].unique_id_digest
        {
            return Ok(false);
        }
        if identity_checks.is_some_and(|checks| !checks[i])
            && !reference.meta[i].has_ref
            && !observed.meta[i].has_ref
        {
            continue;
        }
        if ref_inst.class_name == "PackageLink"
            || preserve_viewport
                && is_reconciliation_protected_workspace_camera(&reference.document, i)
                && is_reconciliation_protected_workspace_camera(&observed.document, i)
        {
            continue;
        }
        if is_kept_cam {
            high_prio.push(i);
            continue;
        }
        let ref_m = reference.meta[i];
        let obs_m = observed.meta[i];
        if ref_m.compared_digest == obs_m.compared_digest {
            if !ref_m.has_ref && !obs_m.has_ref {
                continue;
            }
            if values_equal_with_ids(ref_inst, obs_inst, ids(i)) {
                continue;
            }
        }
        if ref_m.has_ref != obs_m.has_ref || ref_m.strict_digest != obs_m.strict_digest {
            high_prio.push(i);
        } else {
            low_prio.push(i);
        }
    }

    let check_chunk = |chunk: &[usize]| -> Result<Option<usize>> {
        let (ref_rows, obs_rows) = rayon::join(
            || hydrated(hydrate_ref, chunk),
            || hydrated(hydrate_obs, chunk),
        );
        let (ref_rows, obs_rows) = (ref_rows?, obs_rows?);
        Ok(chunk.par_iter().copied().find_any(|&i| {
            let ref_inst = &ref_rows[&i];
            let obs_inst = match kept_camera {
                Some((cam_idx, saved)) if cam_idx == i => saved,
                _ => &obs_rows[&i],
            };
            if !preserve_viewport
                && ref_inst.properties.get("UniqueId") != obs_inst.properties.get("UniqueId")
            {
                return true;
            }
            !values_equal_with_ids(ref_inst, obs_inst, ids(i))
        }))
    };

    let check_slice = |rows: &[usize], label: &str| -> Result<bool> {
        // One row mostly tells, and a sample of a long list finds a store that
        // differs throughout before every row of it is read.
        let first = (rows.len() > 1).then(|| &rows[..1]);
        let sample = (rows.len() > 512).then(|| {
            let step = rows.len() / 256;
            (0..256).map(|at| rows[at * step]).collect::<Vec<_>>()
        });
        let chunks =
            (first.into_iter().chain(sample.as_deref())).chain(rows.chunks(COMPACT_HYDRATE_BATCH));
        for chunk in chunks {
            if let Some(row) = check_chunk(chunk)? {
                log_global(
                    4,
                    format_args!(
                        "[renium] positional check mismatch ({label}): high={} low={} row={row} class={}",
                        high_prio.len(),
                        low_prio.len(),
                        reference.document.instances[row].class_name,
                    ),
                );
                return Ok(false);
            }
        }
        Ok(true)
    };

    if !check_slice(&high_prio, "high")? {
        return Ok(false);
    }
    check_slice(&low_prio, "low")
}

fn compact_positions_add_values(
    reference: &CompactDocument,
    hydrate_ref: HydrateRowsFn<'_>,
    hydrate_obs: HydrateRowsFn<'_>,
    kept_camera: Option<(usize, &SettingsBytecodeInstance)>,
) -> Result<bool> {
    let candidates: Vec<usize> = reference
        .meta
        .iter()
        .enumerate()
        .filter_map(|(i, meta)| meta.may_gain_values.then_some(i))
        .collect();
    for chunk in candidates.chunks(COMPACT_HYDRATE_BATCH) {
        let ref_rows = hydrated(hydrate_ref, chunk)?;
        let obs_rows = hydrated(hydrate_obs, chunk)?;
        let adds = chunk.par_iter().any(|&i| {
            let obs_inst = match kept_camera {
                Some((cam_idx, saved)) if cam_idx == i => saved,
                _ => &obs_rows[&i],
            };
            instance_adds_values(&ref_rows[&i], obs_inst)
        });
        if adds {
            return Ok(true);
        }
    }
    Ok(false)
}

fn compact_final_documents_equivalent(
    reference: &CompactDocument,
    observed: &CompactDocument,
    aligned_ids: &[String],
    obs_remap: &HashMap<String, String>,
    kept_camera: Option<(usize, &SettingsBytecodeInstance)>,
    hydrate_ref: HydrateRowsFn<'_>,
    hydrate_obs: HydrateRowsFn<'_>,
) -> Result<bool> {
    let count = reference.document.instances.len();
    if count != observed.document.instances.len() {
        return Ok(false);
    }
    let mut ref_by_id = AHashMap::with_capacity(count);
    for (i, inst) in reference.document.instances.iter().enumerate() {
        if ref_by_id.insert(inst.settings_id.as_str(), i).is_some() {
            return Ok(false);
        }
    }
    let mut obs_by_id = AHashMap::with_capacity(count);
    for (i, id) in aligned_ids.iter().enumerate() {
        if obs_by_id.insert(id.as_str(), i).is_some() {
            return Ok(false);
        }
    }
    let service = store_service(&reference.document);
    let no_ids = AHashMap::new();
    let ids = PairedStoreIds {
        service,
        left: &no_ids,
        right: &no_ids,
    };

    let mut pairs_to_hydrate: Vec<(usize, usize)> = Vec::new();
    for (ref_idx, ref_inst) in reference.document.instances.iter().enumerate() {
        let Some(&obs_idx) = obs_by_id.get(ref_inst.settings_id.as_str()) else {
            return Ok(false);
        };
        let obs_inst = &observed.document.instances[obs_idx];
        let is_kept_cam = kept_camera.is_some_and(|(idx, _)| idx == obs_idx);
        if ref_inst.name != obs_inst.name || ref_inst.class_name != obs_inst.class_name {
            return Ok(false);
        }
        let ref_parent_id = ref_inst
            .parent_index
            .and_then(|p| reference.document.instances.get(p))
            .map(|p| p.settings_id.as_str());
        let obs_parent_id = obs_inst
            .parent_index
            .and_then(|p| aligned_ids.get(p))
            .map(String::as_str);
        if ref_parent_id != obs_parent_id {
            return Ok(false);
        }
        if is_reconciliation_protected_workspace_camera(&reference.document, ref_idx)
            != is_reconciliation_protected_workspace_camera(&observed.document, obs_idx)
        {
            return Ok(false);
        }
        if !is_kept_cam
            && reference.meta[ref_idx].unique_id_digest != observed.meta[obs_idx].unique_id_digest
        {
            return Ok(false);
        }
        if ref_inst.class_name == "PackageLink" {
            if reference.meta[ref_idx].may_gain_values {
                pairs_to_hydrate.push((ref_idx, obs_idx));
            }
            continue;
        }
        if is_kept_cam {
            pairs_to_hydrate.push((ref_idx, obs_idx));
            continue;
        }
        if reference.meta[ref_idx].full_digest == observed.meta[obs_idx].full_digest
            && !reference.meta[ref_idx].may_gain_values
            && ((!reference.meta[ref_idx].has_ref && !observed.meta[obs_idx].has_ref)
                || values_equal_with_ids(ref_inst, obs_inst, ids))
        {
            continue;
        }
        pairs_to_hydrate.push((ref_idx, obs_idx));
    }

    let obs_service = store_service(&observed.document).map(str::to_string);
    for chunk in pairs_to_hydrate.chunks(COMPACT_HYDRATE_BATCH) {
        let ref_indices: Vec<usize> = chunk.iter().map(|&(r, _)| r).collect();
        let obs_indices: Vec<usize> = chunk.iter().map(|&(_, o)| o).collect();
        let (ref_res, obs_res) =
            rayon::join(|| hydrate_ref(&ref_indices), || hydrate_obs(&obs_indices));
        let (ref_idxs, mut ref_plain): (Vec<usize>, Vec<SettingsBytecodeInstance>) =
            ref_res?.into_iter().unzip();
        let (obs_idxs, mut obs_plain): (Vec<usize>, Vec<SettingsBytecodeInstance>) =
            obs_res?.into_iter().unzip();
        if !obs_remap.is_empty() {
            obs_plain.par_iter_mut().for_each(|inst| {
                remap_record_reference_ids(&mut inst.properties, obs_remap, obs_service.as_deref());
                remap_record_reference_ids(&mut inst.attributes, obs_remap, obs_service.as_deref());
            });
        }
        if let Some((cam_idx, saved)) = kept_camera {
            for (idx, inst) in obs_idxs.iter().zip(&mut obs_plain) {
                if *idx == cam_idx {
                    inst.properties.clone_from(&saved.properties);
                    inst.attributes.clone_from(&saved.attributes);
                }
            }
        }
        let (ref_res, obs_res) = rayon::join(
            || {
                ref_plain
                    .par_chunks_mut(1024)
                    .try_for_each(canonicalize_instances)
            },
            || {
                obs_plain
                    .par_chunks_mut(1024)
                    .try_for_each(canonicalize_instances)
            },
        );
        ref_res?;
        obs_res?;
        let ref_lookup: AHashMap<usize, &SettingsBytecodeInstance> = ref_idxs
            .iter()
            .zip(&ref_plain)
            .map(|(&idx, inst)| (idx, inst))
            .collect();
        let obs_lookup: AHashMap<usize, &SettingsBytecodeInstance> = obs_idxs
            .iter()
            .zip(&obs_plain)
            .map(|(&idx, inst)| (idx, inst))
            .collect();
        let batch_ok = chunk.par_iter().all(|&(r, o)| {
            let ref_inst = ref_lookup[&r];
            let obs_inst = obs_lookup[&o];
            if instance_adds_values(ref_inst, obs_inst) {
                return false;
            }
            if ref_inst.class_name == "PackageLink" {
                return true;
            }
            ref_inst.properties.get("UniqueId") == obs_inst.properties.get("UniqueId")
                && values_equal_with_ids(ref_inst, obs_inst, ids)
        });
        if !batch_ok {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `positional_identity_preserved` of two stores read without their values.
fn compact_positional_identity_preserved(
    reference: &CompactDocument,
    observed: &CompactDocument,
    hydrate_ref: HydrateRowsFn<'_>,
    hydrate_obs: HydrateRowsFn<'_>,
) -> Result<bool> {
    let Some(ambiguous) = below_namesakes(&reference.document, Placed::default()) else {
        return Ok(false);
    };
    // The values come first: a changed one tells soonest.
    let same = !ambiguous.contains(&true)
        || compact_positional_values_equivalent(
            reference,
            observed,
            hydrate_ref,
            hydrate_obs,
            Some(&ambiguous),
            true,
            None,
        )?;
    Ok(same
        && compact_persistent_identities_follow_mapping(
            &reference.document,
            &reference.unique_ids,
            &observed.document,
            &observed.unique_ids,
            Some,
        )
        && store_identities_follow_mapping(&reference.document, &observed.document, Some))
}

pub(crate) enum StreamingAlignmentPlan {
    Equivalent {
        stored_as_observed: bool,
        answer_follows_camera: bool,
    },
    Changed {
        aligned_ids: Vec<String>,
        kept_camera: Option<(usize, SettingsBytecodeInstance)>,
        stored_as_observed: bool,
        answer_follows_camera: bool,
    },
}

pub(crate) fn plan_captured_store_streaming(
    reference: CompactDocument,
    mut observed: CompactDocument,
    hydrate_ref: HydrateRowsFn<'_>,
    hydrate_obs: HydrateRowsFn<'_>,
    started: std::time::Instant,
) -> Result<StreamingAlignmentPlan> {
    let mut phases = AlignmentPhases {
        instances: observed.document.instances.len(),
        started,
    };
    phases.end("decode");
    let answer_follows_camera = compact_viewport_camera_lacks_enum_types(&reference);
    let viewport_camera = compact_reference_viewport_camera(&reference);

    let topology_matches = settings_topology_matches(&reference.document, &observed.document);
    let mut positionally_equivalent = topology_matches
        && compact_positional_values_equivalent(
            &reference,
            &observed,
            hydrate_ref,
            hydrate_obs,
            None,
            false,
            None,
        )?;
    let early_camera = (topology_matches && !positionally_equivalent)
        .then(|| {
            compact_kept_camera(
                viewport_camera.as_ref(),
                &observed.document,
                &observed.cameras,
                None,
            )
        })
        .flatten();
    if let Some(kept_cam) = early_camera {
        positionally_equivalent = compact_positional_values_equivalent(
            &reference,
            &observed,
            hydrate_ref,
            hydrate_obs,
            None,
            false,
            Some(kept_cam),
        )?;
        // It keeps its UniqueId with its values, for the matching as well.
        (observed.unique_ids[kept_cam.0]).clone_from(&reference.unique_ids[kept_cam.0]);
    }
    phases.end("comparison by position");

    if positionally_equivalent
        && !compact_positions_add_values(&reference, hydrate_ref, hydrate_obs, early_camera)?
    {
        return Ok(StreamingAlignmentPlan::Equivalent {
            stored_as_observed: compact_same_instances(&reference, &observed, early_camera),
            answer_follows_camera,
        });
    }

    let (ids_match, mut already_aligned) = if topology_matches {
        let mut seen = AHashSet::with_capacity(observed.document.instances.len());
        let mut all_store_ids = true;
        let ids_match = reference.document.instances.len() == observed.document.instances.len()
            && observed
                .document
                .instances
                .iter()
                .enumerate()
                .all(|(i, obs)| {
                    let ref_inst = &reference.document.instances[i];
                    all_store_ids &= is_store_identity(&ref_inst.settings_id);
                    ref_inst.settings_id == obs.settings_id
                        && seen.insert(ref_inst.settings_id.as_str())
                })
            && workspace_current_camera_index(&reference.document)
                == workspace_current_camera_index(&observed.document);
        let aligned = if !ids_match {
            false
        } else if all_store_ids {
            compact_persistent_identities_follow_mapping(
                &reference.document,
                &reference.unique_ids,
                &observed.document,
                &observed.unique_ids,
                Some,
            )
        } else {
            let ref_uids = persistent_identity_index_from_slice(&reference.unique_ids);
            let obs_uids = persistent_identity_index_from_slice(&observed.unique_ids);
            let camera = workspace_current_camera_index(&observed.document);
            let sole_root = reference
                .document
                .instances
                .iter()
                .filter(|inst| inst.parent_index.is_none())
                .count()
                == 1;
            observed
                .document
                .instances
                .par_iter()
                .enumerate()
                .all(|(i, inst)| {
                    if camera == Some(i) {
                        return true;
                    }
                    let persistent = observed.unique_ids[i]
                        .as_deref()
                        .filter(|id| obs_uids.get(id) == Some(&Some(i)))
                        .and_then(|id| ref_uids.get(id).copied().flatten())
                        .filter(|c| reference.document.instances[*c].class_name == inst.class_name);
                    persistent.map_or_else(
                        || {
                            !inst.settings_id.starts_with("debug:")
                                || (sole_root && inst.parent_index.is_none())
                        },
                        |candidate| candidate == i,
                    )
                })
        };
        (ids_match, aligned)
    } else {
        (false, false)
    };
    // As `align_settings_ids_by_matching` begins.
    let views = paired_views(
        &reference.document,
        &observed.document,
        Some((&reference.unique_ids, &observed.unique_ids)),
    );
    let by_place = topology_matches
        && !already_aligned
        && views.is_none_or(|(held, seen)| held == seen)
        && compact_positional_identity_preserved(&reference, &observed, hydrate_ref, hydrate_obs)?;
    already_aligned |= by_place && ids_match;
    phases.end("identity check");

    let (aligned_ids, obs_remap, stored_as_observed_on_change, same_before_canon) =
        if already_aligned {
            let kept_cam = compact_kept_camera(
                viewport_camera.as_ref(),
                &observed.document,
                &observed.cameras,
                None,
            );
            let same = compact_same_instances(&reference, &observed, kept_cam);
            let ids: Vec<String> = observed
                .document
                .instances
                .iter()
                .map(|inst| inst.settings_id.clone())
                .collect();
            (ids, HashMap::new(), true, same)
        } else {
            let compact = CompactMatching {
                ref_unique_ids: &reference.unique_ids,
                obs_unique_ids: &observed.unique_ids,
                ref_meta: &reference.meta,
                obs_meta: &observed.meta,
                hydrate_ref,
                hydrate_obs,
            };
            let ids = if by_place {
                settings_ids(&reference.document)
                    .map(str::to_owned)
                    .collect()
            } else {
                let matched = match_settings_ids_with_compact(
                    &reference.document,
                    &observed.document,
                    false,
                    false,
                    Some(&compact),
                )?;
                let Some((ids, ..)) = matched else {
                    bail!("duplicate instance identity is ambiguous after comparing references");
                };
                ids
            };
            let mut remap = HashMap::new();
            let has_any_obs_ref = observed.meta.iter().any(|m| m.has_ref);
            if has_any_obs_ref {
                remap.reserve(observed.document.instances.len());
                for (inst, new_id) in observed.document.instances.iter().zip(&ids) {
                    if inst.settings_id != *new_id {
                        remap.insert(inst.settings_id.clone(), new_id.clone());
                    }
                }
            }
            take_settings_ids(&mut observed.document, ids.clone());
            phases.end("identity matching");
            (ids, remap, false, false)
        };

    let kept_cam = compact_kept_camera(
        viewport_camera.as_ref(),
        &observed.document,
        &observed.cameras,
        workspace_current_camera_index(&observed.document).map(|i| aligned_ids[i].as_str()),
    );
    let equivalent = compact_final_documents_equivalent(
        &reference,
        &observed,
        &aligned_ids,
        &obs_remap,
        kept_cam,
        hydrate_ref,
        hydrate_obs,
    )?;
    phases.end("final comparison");

    if equivalent {
        return Ok(StreamingAlignmentPlan::Equivalent {
            stored_as_observed: stored_as_observed_on_change && same_before_canon,
            answer_follows_camera,
        });
    }

    Ok(StreamingAlignmentPlan::Changed {
        aligned_ids,
        kept_camera: kept_cam.map(|(idx, saved)| (idx, saved.clone())),
        stored_as_observed: stored_as_observed_on_change,
        answer_follows_camera,
    })
}

/// Aligns two already-open v12 `BlockStore`s using compact row metadata and
/// on-demand row hydration without decoding whole documents into memory.
#[allow(clippy::type_complexity)]
pub(crate) fn match_opened_block_stores_compact(
    ref_store: &BlockStore<'_>,
    obs_store: &BlockStore<'_>,
) -> Result<Option<(Vec<String>, Vec<Option<usize>>)>> {
    let (ref_res, obs_res) = rayon::join(|| ref_store.compact(), || obs_store.compact());
    let ((ref_compact, ref_ids), (obs_compact, obs_ids)) = (ref_res?, obs_res?);
    let hydrate_ref =
        |rows: &[usize]| ref_store.hydrate_rows(&ref_compact.document.instances, &ref_ids, rows);
    let hydrate_obs =
        |rows: &[usize]| obs_store.hydrate_rows(&obs_compact.document.instances, &obs_ids, rows);
    let compact = CompactMatching {
        ref_unique_ids: &ref_compact.unique_ids,
        obs_unique_ids: &obs_compact.unique_ids,
        ref_meta: &ref_compact.meta,
        obs_meta: &obs_compact.meta,
        hydrate_ref: &hydrate_ref,
        hydrate_obs: &hydrate_obs,
    };
    let matched = match_settings_ids_with_compact(
        &ref_compact.document,
        &obs_compact.document,
        false,
        false,
        Some(&compact),
    )?;
    Ok(matched.map(|(ids, places, _)| (ids, places)))
}

/// Aligns two v12 block stores using compact row metadata and on-demand row
/// hydration without decoding whole documents into memory. Returns the aligned
/// settings ids and reference-index mapping for each observed row, or `None`
/// if identity matching is ambiguous.
#[allow(clippy::type_complexity)]
pub(crate) fn match_block_stores_compact(
    desired_bytes: &[u8],
    observed_bytes: &[u8],
) -> Result<Option<(Vec<String>, Vec<Option<usize>>)>> {
    let (ref_store, obs_store) = (
        BlockStore::open(desired_bytes)?.holding(),
        BlockStore::open(observed_bytes)?.holding(),
    );
    match_opened_block_stores_compact(&ref_store, &obs_store)
}

/// A copy of a store, its instances read without their values.
struct BareCopy<'s> {
    store: BlockStore<'s>,
    document: SettingsBytecode,
    unique_ids: Vec<Option<Box<str>>>,
}

impl<'s> BareCopy<'s> {
    fn read(bytes: &'s [u8]) -> Result<Self> {
        Self::of(BlockStore::open(bytes)?.holding())
    }

    fn of(store: BlockStore<'s>) -> Result<Self> {
        let mut document = store.structure()?;
        let unique_ids = store.extract_unique_ids_and_root_camera(&mut document.instances)?;
        Ok(Self {
            store,
            document,
            unique_ids,
        })
    }

    fn ids(&self) -> Vec<String> {
        settings_ids(&self.document).map(str::to_owned).collect()
    }

    /// Its instances at `rows` with their values, all its ids being `ids`.
    fn rows(
        &self,
        ids: &[String],
        rows: &[usize],
    ) -> Result<Vec<(usize, SettingsBytecodeInstance)>> {
        (self.store).hydrate_rows(&self.document.instances, ids, rows)
    }
}

/// The ids `observed` takes of `reference` where an id, a UniqueId, a name
/// or, among namesakes, their order tells each of its instances, and that
/// order holds (`order_holds`).
pub(crate) fn ids_told_in_order(reference: &[u8], observed: &[u8]) -> Result<Option<Vec<String>>> {
    let _span = crate::app::profile::span("store ids told in order");
    let (reference, observed) =
        rayon::join(|| BareCopy::read(reference), || BareCopy::read(observed));
    let told = told_in_order(&reference?, &observed?)?;
    Ok(told.map(|(ids, _)| ids))
}

/// Those ids, and where each instance stands in `reference`.
#[allow(clippy::type_complexity)]
fn told_in_order(
    reference: &BareCopy<'_>,
    observed: &BareCopy<'_>,
) -> Result<Option<(Vec<String>, Vec<Option<usize>>)>> {
    let told = match_settings_ids_inner(
        &reference.document,
        &observed.document,
        true,
        true,
        None,
        Some((&reference.unique_ids, &observed.unique_ids)),
    )?;
    let Some((ids, places, by_order)) = told else {
        return Ok(None);
    };
    let holds = by_order.is_empty() || order_holds([reference, observed], &places, &by_order)?;
    Ok(holds.then_some((ids, places)))
}

/// The ids `observed` takes of `reference` and where its instances stand
/// there, where both hold the same ones, each under the same parent.
#[allow(clippy::type_complexity)]
fn same_instances_placed(
    reference: &BareCopy<'_>,
    observed: &BareCopy<'_>,
) -> Result<Option<(Vec<String>, Vec<Option<usize>>)>> {
    let told = match told_in_order(reference, observed)? {
        None => match_opened_block_stores_compact(&reference.store, &observed.store)?,
        told => told,
    };
    let [theirs, own] = [reference, observed].map(|copy| &copy.document.instances);
    Ok(told.filter(|(_, places)| {
        places.par_iter().zip(own).all(|(place, own)| {
            place.is_some_and(|place| {
                let theirs = &theirs[place];
                let parent = own.parent_index.map(|parent| places[parent]);
                theirs.name == own.name
                    && theirs.class_name == own.class_name
                    && theirs.parent_index.map(Some) == parent
            })
        })
    }))
}

/// What a pull of all that Studio holds in a store of `service` changes in the
/// one of the `files`, or `None` where it leaves that as it is, as it does
/// where Studio lists the instances in another order or its camera moved.
pub(crate) fn a_pull_changes(service: &str, files: &[u8], studio: &[u8]) -> Result<Option<String>> {
    use crate::settings::bytecode::blocks::{bulk_diff::rows_unlike, instance_count};

    let counts = instance_count(files).zip(instance_count(studio));
    if counts.is_some_and(|(files, studio)| files != studio) {
        return Ok(Some("another number of instances".into()));
    }
    let _span = crate::app::profile::span("what a pull of a captured store changes");
    let sides = [files, studio];
    let [files, studio] = [BlockStore::open(files)?, BlockStore::open(studio)?];
    let [files, studio] = [files, studio].map(BlockStore::holding);
    let one_tree = files.holds_structure_of(&studio);
    let in_place = one_tree.then(|| rows_unlike((&files, &studio), &[]));
    let in_place = in_place.transpose()?;
    if let Some(unlike) = &in_place {
        if unlike.is_empty() {
            return Ok(None);
        }
        let tree = files.held_structure()?;
        let instances = &tree.instances;
        // Which camera is the viewport's takes what the root says.
        let is_camera = |(row, _): &(usize, usize)| instances[*row].class_name == "Camera";
        if !unlike.keys().any(is_camera) {
            let read = |side: &[u8], rows: &[usize]| {
                let read = decode_rows_with_structure(side, instances, rows)?;
                let read = crate::automation::reconcile::rows_as_whole(instances, read, true)?;
                anyhow::Ok(rows.iter().copied().zip(read).collect())
            };
            let unlike = Vec::from_iter(unlike);
            let [files, studio] = sides.map(|side| move |rows: &[usize]| read(side, rows));
            return values_a_pull_changes(service, &unlike, [&files, &studio]);
        }
    }
    let (files, studio) = rayon::join(|| BareCopy::of(files), || BareCopy::of(studio));
    let (files, studio) = (files?, studio?);
    let held_ids = files.ids();
    let (ids, unlike) = match in_place {
        Some(unlike) => (held_ids.clone(), unlike),
        None => {
            let Some((ids, places)) = same_instances_placed(&files, &studio)? else {
                return Ok(Some("other instances".into()));
            };
            (ids, rows_unlike((&files.store, &studio.store), &places)?)
        }
    };
    let camera = paired_views(
        &files.document,
        &studio.document,
        Some((&files.unique_ids, &studio.unique_ids)),
    );
    let unlike = (unlike.iter())
        .filter(|(rows, _)| Some(**rows) != camera)
        .collect::<Vec<_>>();
    values_a_pull_changes(
        service,
        &unlike,
        [&|rows| files.rows(&held_ids, rows), &|rows| {
            studio.rows(&ids, rows)
        }],
    )
}

/// What a pull changes in the rows of the files' store and Studio's that are
/// `unlike`, each pair with the names of its values, as `a_pull_changes` says.
fn values_a_pull_changes(
    service: &str,
    unlike: &[(&(usize, usize), &BTreeSet<String>)],
    [read_files, read_studio]: [HydrateRowsFn<'_>; 2],
) -> Result<Option<String>> {
    let (mut as_held, mut as_named) = (true, true);
    for unlike in unlike.chunks(COMPACT_HYDRATE_BATCH) {
        let (held_rows, rows): (Vec<_>, Vec<_>) = unlike.iter().map(|(rows, _)| **rows).unzip();
        let (held, now) = rayon::join(|| read_files(&held_rows), || read_studio(&rows));
        let held = held?.into_iter().collect::<HydratedRows>();
        let now = now?.into_iter().collect::<HydratedRows>();
        let same = (unlike.par_iter())
            .map(|((held_row, row), _)| {
                let (held, now) = (&held[held_row], &now[row]);
                let same = pulled_instance_values_unchanged(held, now, Some(service))?;
                let same_id = held.properties.get("UniqueId") == now.properties.get("UniqueId");
                Ok(same.filter(|_| same_id).unwrap_or_default())
            })
            .collect::<Result<Vec<_>>>()?;
        for (((held_row, _), names), (same_held, same_named)) in unlike.iter().zip(same) {
            as_held &= same_held;
            as_named &= same_named;
            if !as_held && !as_named {
                let names = Vec::from_iter(names.iter().map(String::as_str)).join(", ");
                let name = &held[held_row].name;
                return Ok(Some(format!("another {names} of {name}")));
            }
        }
    }
    Ok(None)
}

/// Whether namesakes paired `by_order` are one another's counterparts, with
/// all they hold: each of `observed` has what `reference` says of it. Values
/// it has beside that are what Studio fills in, those it lacks what Studio
/// leaves out, and neither tells any apart. One of the namesakes may have
/// others, as an edited one does. What names one of them elsewhere names the
/// same in both.
fn order_holds(
    [reference, observed]: [&BareCopy<'_>; 2],
    places: &[Option<usize>],
    by_order: &[(usize, ByOrder)],
) -> Result<bool> {
    let instances = [reference, observed].map(|copy| &*copy.document.instances);
    let mut stands = vec![None; instances[0].len()];
    for (row, place) in places.iter().enumerate() {
        if let Some(place) = place {
            stands[*place] = Some(row);
        }
    }
    let Some(unsure) = under_namesakes(instances, (places, &stands), by_order) else {
        return Ok(false);
    };
    let stores = (&reference.store, &observed.store);
    let unlike = unlike_pairs(stores, (instances[0], instances[1]), places, &unsure)?;
    let namesakes = Namesakes::of(instances[1], by_order);
    if !namesakes.lack_what_none_has_beside(&unlike) {
        return Ok(false);
    }
    if unlike.rows.is_empty() {
        return Ok(true);
    }
    let [their_ids, own_ids] = [reference, observed].map(BareCopy::ids);
    let left = (their_ids.iter().zip(&stands))
        .filter_map(|(id, row)| Some((id.as_str(), (*row)?)))
        .collect::<AHashMap<_, _>>();
    let right = (own_ids.iter().enumerate())
        .map(|(row, id)| (id.as_str(), row))
        .collect::<AHashMap<_, _>>();
    let ids = PairedStoreIds {
        service: store_service(&reference.document),
        left: &left,
        right: &right,
    };
    let names_unsure = |instance: &SettingsBytecodeInstance, rows: &AHashMap<&str, usize>| {
        let mut found = false;
        let values = instance.properties.values();
        for value in values.chain(instance.attributes.values()) {
            for_each_reference(value, &mut |reference| {
                let id = reference.get("settingsId").and_then(Value::as_str);
                found |= (id.and_then(|id| rows.get(id))).is_some_and(|row| unsure[*row]);
            });
        }
        found
    };
    let mut apart = Vec::new();
    for rows in unlike.rows.chunks(COMPACT_HYDRATE_BATCH) {
        let counterparts = rows.iter().filter_map(|row| places[*row]);
        let counterparts = counterparts.collect::<Vec<_>>();
        let (theirs, own) = rayon::join(
            || reference.rows(&their_ids, &counterparts),
            || observed.rows(&own_ids, rows),
        );
        let theirs = theirs?.into_iter().collect::<HydratedRows>();
        let read = (own?.into_par_iter()).filter_map(|(row, own)| {
            let theirs = &theirs[&places[row]?];
            if unsure[row] {
                return Some(Some(Beside::of(row, theirs, own, ids)));
            }
            let tells = !names_values_alike(theirs, &own, ids)
                && (names_unsure(theirs, &left) || names_unsure(&own, &right));
            tells.then_some(None)
        });
        let Some(read) = read.collect::<Option<Vec<_>>>() else {
            return Ok(false);
        };
        apart.extend(read);
        if !namesakes.one_at_most_differs(&apart, &unlike) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether the values of two instances that name others name the same ones.
fn names_values_alike(
    left: &SettingsBytecodeInstance,
    right: &SettingsBytecodeInstance,
    ids: PairedStoreIds<'_>,
) -> bool {
    let [left, right] = [left, right].map(|instance| {
        let mut naming = instance.bare();
        let of = |values: &Map<String, Value>| {
            let naming = (values.iter()).filter(|(_, value)| names_an_instance_by_id(value));
            naming
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect()
        };
        naming.properties = of(&instance.properties);
        naming.attributes = of(&instance.attributes);
        naming
    });
    values_equal_with_ids(&left, &right, ids)
}

/// Which observed instances are namesakes taken `by_order` or stand under one,
/// or `None` where one copy holds more of them there, or holds one elsewhere.
/// `places` are the counterparts of the observed, `stands` of the reference's.
fn under_namesakes(
    [reference, observed]: [&[SettingsBytecodeInstance]; 2],
    (places, stands): (&[Option<usize>], &[Option<usize>]),
    by_order: &[(usize, ByOrder)],
) -> Option<Vec<bool>> {
    let mut unsure = vec![false; observed.len()];
    for (row, how) in by_order {
        if *how != ByOrder::Paired {
            return None;
        }
        unsure[*row] = true;
    }
    for (row, instance) in observed.iter().enumerate() {
        let Some(parent) = instance.parent_index else {
            continue;
        };
        if parent >= row {
            return None;
        }
        if unsure[parent] {
            unsure[row] = true;
            if places[row].map(|place| reference[place].parent_index) != Some(places[parent]) {
                return None;
            }
        }
    }
    let stays = |(instance, row): (&SettingsBytecodeInstance, &Option<usize>)| {
        let parent = instance.parent_index.and_then(|parent| stands[parent]);
        parent.is_none_or(|parent| {
            !unsure[parent] || row.and_then(|row| observed[row].parent_index) == Some(parent)
        })
    };
    reference.iter().zip(stands).all(stays).then_some(unsure)
}

/// An observed instance beside its counterpart.
struct Beside {
    row: usize,
    /// Whether what both hold is the same, and names the same instances.
    holds: bool,
    /// The names of what it has beside that, or else of what the counterpart
    /// holds.
    names: Vec<String>,
    /// The names of what both hold another way.
    changed: Vec<String>,
}

impl Beside {
    fn of(
        row: usize,
        reference: &SettingsBytecodeInstance,
        mut observed: SettingsBytecodeInstance,
        ids: PairedStoreIds<'_>,
    ) -> Self {
        let left_out = |(name, value): (&String, &Value)| {
            !observed.properties.contains_key(name)
                && !holds_reference(value)
                && !names_an_instance_by_id(value)
                && other_content_uri_name(&reference.class_name, name).is_none()
        };
        let mut reference = Cow::Borrowed(reference);
        if reference.properties.iter().any(left_out) {
            let held = reference.properties.iter();
            let held = held.filter(|(name, value)| !left_out((name, value)));
            let held = held.map(|(name, value)| (name.clone(), value.clone()));
            let mut kept = reference.bare();
            (kept.properties, kept.attributes) = (held.collect(), reference.attributes.clone());
            reference = Cow::Owned(kept);
        }
        let (mut names, mut changed) = (Vec::new(), Vec::new());
        for (held, own) in [
            (&reference.properties, &mut observed.properties),
            (&reference.attributes, &mut observed.attributes),
        ] {
            own.retain(|name, _| {
                let is_held = held.contains_key(name);
                if !is_held {
                    names.push(name.clone());
                }
                is_held
            });
        }
        let holds = reference.class_name == "PackageLink"
            || values_equal_with_ids(&reference, &observed, ids);
        if !holds {
            let held = reference.properties.keys();
            names = held.chain(reference.attributes.keys()).cloned().collect();
            let both = (observed.properties.iter()).filter(|(name, value)| {
                (reference.properties.get(*name)).is_some_and(|held| held != *value)
            });
            changed = both.map(|(name, _)| name.clone()).collect();
        }
        Self {
            row,
            holds,
            names,
            changed,
        }
    }
}

/// The observed instances taken `by_order` among those of one name under one
/// parent.
struct Namesakes<'a> {
    observed: &'a [SettingsBytecodeInstance],
    taken: Vec<bool>,
}

impl<'a> Namesakes<'a> {
    fn of(observed: &'a [SettingsBytecodeInstance], by_order: &[(usize, ByOrder)]) -> Self {
        let mut taken = vec![false; observed.len()];
        for (row, _) in by_order {
            taken[*row] = true;
        }
        Self { observed, taken }
    }

    /// Those that the instance at `row` is or stands under.
    fn above(&self, row: usize) -> impl Iterator<Item = usize> {
        std::iter::successors(Some(row), |row| self.observed[*row].parent_index)
            .filter(|row| self.taken[*row])
    }

    fn key(&self, row: usize) -> IdentityGroupKey<'a> {
        let instance = &self.observed[row];
        (
            instance.parent_index,
            &*instance.name,
            &*instance.class_name,
        )
    }

    /// Whether none has beside its own what another lacks: with it, the two
    /// could have changed places.
    fn lack_what_none_has_beside(&self, unlike: &Unlike) -> bool {
        let lacked = unlike.less.iter().map(|(name, _)| name);
        let lacked = lacked.collect::<AHashSet<_>>();
        let mut having = AHashMap::<(IdentityGroupKey<'_>, &str), (usize, bool)>::new();
        for (row, name) in each_row(&unlike.more).filter(|(_, name)| lacked.contains(name)) {
            for one in self.above(row) {
                let (first, several) =
                    (having.entry((self.key(one), name))).or_insert((one, false));
                *several |= *first != one;
            }
        }
        each_row(&unlike.less).all(|(row, name)| {
            self.above(row).all(|one| {
                let having = having.get(&(self.key(one), name.as_str()));
                having.is_none_or(|(first, several)| *first == one && !several)
            })
        })
    }

    /// Whether of those of one name one at most differs from its counterpart
    /// (`apart`), and no other has beside its own what that one's counterpart
    /// holds, or lacks what that one holds another way: with it, the two could
    /// have changed places.
    fn one_at_most_differs(&self, apart: &[Beside], unlike: &Unlike) -> bool {
        if apart.iter().all(|beside| beside.holds) {
            return true;
        }
        let mut differing = AHashMap::<IdentityGroupKey<'_>, (usize, [AHashSet<&str>; 2])>::new();
        for beside in apart.iter().filter(|beside| !beside.holds) {
            for namesake in self.above(beside.row) {
                let (one, names) = (differing.entry(self.key(namesake)))
                    .or_insert_with(|| (namesake, Default::default()));
                if *one != namesake {
                    return false;
                }
                for (all, names) in names.iter_mut().zip([&beside.names, &beside.changed]) {
                    all.extend(names.iter().map(String::as_str));
                }
            }
        }
        let tells_none = |of: usize| {
            let differing = &differing;
            move |(row, name): (usize, &String)| {
                self.above(row).all(|namesake| {
                    let group = differing.get(&self.key(namesake));
                    group.is_none_or(|(one, names)| {
                        *one == namesake || !names[of].contains(name.as_str())
                    })
                })
            }
        };
        let held = apart.iter().filter(|beside| beside.holds);
        held.flat_map(|beside| beside.names.iter().map(|name| (beside.row, name)))
            .chain(each_row(&unlike.more))
            .all(tells_none(0))
            && each_row(&unlike.less).all(tells_none(1))
    }
}

/// Each row of `named` with its name.
fn each_row(named: &[(String, Vec<usize>)]) -> impl Iterator<Item = (usize, &String)> {
    (named.iter()).flat_map(|(name, rows)| rows.iter().map(move |row| (*row, name)))
}

/// What `canonicalize_instances` does to the properties of each class, kept
/// by a worker that compares many instances.
pub(crate) struct CanonicalizeCache<'db> {
    database: Option<&'db rbx_reflection::ReflectionDatabase<'db>>,
    classes: AHashMap<String, ClassCacheEntry>,
}

struct ClassCacheEntry {
    is_base_script: bool,
    uri: Option<(&'static str, &'static str)>,
    rewritten: AHashMap<String, (bool, Vec<String>)>,
}

impl<'db> CanonicalizeCache<'db> {
    pub(crate) fn new() -> Self {
        Self {
            database: rbx_reflection_database::get().ok(),
            classes: AHashMap::new(),
        }
    }

    fn class(&mut self, class_name: &str) -> &mut ClassCacheEntry {
        if !self.classes.contains_key(class_name) {
            let entry = ClassCacheEntry {
                is_base_script: self.database.is_some_and(|database| {
                    crate::rbx::decode::rbx_reflection_class_is_a(
                        database,
                        class_name,
                        "BaseScript",
                    )
                }),
                uri: modern_content_uri_alias(class_name),
                rewritten: AHashMap::new(),
            };
            self.classes.insert(class_name.to_string(), entry);
        }
        self.classes.get_mut(class_name).expect("inserted above")
    }

    /// Whether the reflection database gives the property another name, or
    /// other properties in its place, and the properties that
    /// `canonicalize_instances` reads or writes along with it.
    pub(crate) fn rewritten(&mut self, class_name: &str, name: &str) -> &(bool, Vec<String>) {
        let database = self.database;
        let entry = self.class(class_name);
        if !entry.rewritten.contains_key(name) {
            let (renamed, mut with) = match database {
                None => (true, Vec::new()),
                Some(database) => {
                    let renamed = serialized_only_logical_name(database, class_name, name)
                        .or_else(|| rbx_logical_property_name(database, class_name, name))
                        .filter(|canonical| *canonical != name);
                    let migrated = |name: &str| {
                        legacy_property_migration(database, class_name, name)
                            .map(|(_, migration)| migration.new_property_names())
                    };
                    let own = migrated(name);
                    let replaced = own.or_else(|| renamed.and_then(migrated));
                    let with = renamed.into_iter();
                    let with = with.chain(replaced.into_iter().flatten().copied());
                    (renamed.is_some() || own.is_some(), with.collect())
                }
            };
            if entry.is_base_script && matches!(name, "Disabled" | "Enabled") {
                with.extend(["Disabled", "Enabled"]);
            }
            if let Some((modern, legacy)) = entry.uri
                && (name == modern || name == legacy)
            {
                with.extend([modern, legacy]);
            }
            let with = with.into_iter().map(str::to_string).collect();
            entry.rewritten.insert(name.to_string(), (renamed, with));
        }
        &entry.rewritten[name]
    }

    pub(crate) fn needs_canonicalize(&mut self, instance: &SettingsBytecodeInstance) -> bool {
        let class = instance.class_name.as_str();
        let entry = self.class(class);
        let modern = entry
            .uri
            .and_then(|(modern, _)| instance.properties.get(modern));
        modern.map(typed_scalar).is_some_and(Value::is_string)
            || entry.is_base_script && instance.properties.contains_key("Disabled")
            || (instance.properties.keys()).any(|name| self.rewritten(class, name).0)
    }
}

/// Whether a pull holds the values of the observed instance for the stored
/// one's, for two instances that stand at one position under one id, name,
/// class and parent: first as the two hold them, which is how the alignment
/// compares instances by their places, then under the names their
/// properties go by today, which is how it compares what it aligned. Their
/// UniqueIds are the caller's to compare. `None` where the stored one gains
/// values (`instance_adds_values`), which takes the whole documents to say.
pub(crate) fn pulled_instance_values_unchanged(
    reference: &SettingsBytecodeInstance,
    observed: &SettingsBytecodeInstance,
    service: Option<&str>,
) -> Result<Option<(bool, bool)>> {
    let mut cache = CanonicalizeCache::new();
    pulled_instance_values_unchanged_with_cache(reference, observed, service, &mut cache)
}

pub(crate) fn pulled_instance_values_unchanged_with_cache(
    reference: &SettingsBytecodeInstance,
    observed: &SettingsBytecodeInstance,
    service: Option<&str>,
    cache: &mut CanonicalizeCache<'_>,
) -> Result<Option<(bool, bool)>> {
    if instance_adds_values(reference, observed) {
        return Ok(None);
    }
    let no_ids = AHashMap::new();
    let ids = PairedStoreIds {
        service,
        left: &no_ids,
        right: &no_ids,
    };
    let unchanged = |reference: &SettingsBytecodeInstance, observed: &SettingsBytecodeInstance| {
        reference.class_name == "PackageLink" || values_equal_with_ids(reference, observed, ids)
    };
    let as_held = unchanged(reference, observed);
    if !cache.needs_canonicalize(reference) && !cache.needs_canonicalize(observed) {
        return Ok(Some((as_held, as_held)));
    }
    let mut named = SettingsBytecode {
        version: super::bytecode::SETTINGS_BINARY_VERSION,
        instances: vec![reference.clone(), observed.clone()],
    };
    canonicalize_instances(&mut named.instances)?;
    let as_named = if named.instances[0] == *reference && named.instances[1] == *observed {
        as_held
    } else {
        unchanged(&named.instances[0], &named.instances[1])
    };
    Ok(Some((as_held, as_named)))
}

pub(super) trait DigestSink {
    fn update_bytes(&mut self, bytes: &[u8]);

    #[inline]
    fn update_text(&mut self, text: &str) {
        self.update_bytes(&(text.len() as u64).to_le_bytes());
        self.update_bytes(text.as_bytes());
    }
}

impl DigestSink for Sha256 {
    #[inline]
    fn update_bytes(&mut self, bytes: &[u8]) {
        self.update(bytes);
    }
}

#[inline]
pub(super) fn digest_text<D: DigestSink>(digest: &mut D, text: &str) {
    digest.update_text(text);
}

#[inline]
pub(super) fn digest_map<D: DigestSink>(digest: &mut D, map: &Map<String, Value>) {
    digest.update_bytes(&(map.len() as u64).to_le_bytes());
    for (name, value) in map {
        digest_text(digest, name);
        digest_value(digest, value);
    }
}

pub(super) fn digest_value<D: DigestSink>(digest: &mut D, value: &Value) {
    match &*crate::settings::held::resolve(value) {
        Value::Null => digest.update_bytes(&[0]),
        Value::Bool(value) => digest.update_bytes(&[1, u8::from(*value)]),
        Value::Number(number) => {
            if let Some(value) = number.as_u64() {
                digest.update_bytes(&[2]);
                digest.update_bytes(&value.to_le_bytes());
            } else if let Some(value) = number.as_i64() {
                digest.update_bytes(&[3]);
                digest.update_bytes(&value.to_le_bytes());
            } else {
                digest.update_bytes(&[4]);
                digest.update_bytes(&number.as_f64().map_or(u64::MAX, f64::to_bits).to_le_bytes());
            }
        }
        Value::String(text) => {
            digest.update_bytes(&[5]);
            digest_text(digest, text);
        }
        Value::Array(values) => {
            digest.update_bytes(&[6]);
            digest.update_bytes(&(values.len() as u64).to_le_bytes());
            for value in values {
                digest_value(digest, value);
            }
        }
        Value::Object(map) => {
            digest.update_bytes(&[7]);
            digest_map(digest, map);
        }
    }
}

/// Whether the stored viewport camera holds an enum item that can gain its
/// type: one inside another value, or an attribute. (A property that is an
/// enum item itself is stored and captured without a type.) A pull puts the
/// stored camera back, so a captured store whose camera moved leaves such a
/// store as it is, while one whose camera stood still gives it the type: two
/// captured stores that differ in the camera alone then get different
/// answers.
pub(crate) fn viewport_camera_lacks_enum_types(document: &SettingsBytecode) -> bool {
    workspace_current_camera_index(document)
        .is_some_and(|index| instance_lacks_enum_types(&document.instances[index]))
}

/// Whether an instance holds an enum item that can gain its type (see
/// `viewport_camera_lacks_enum_types`).
pub(crate) fn instance_lacks_enum_types(instance: &SettingsBytecodeInstance) -> bool {
    fn lacks(value: &Value) -> bool {
        match value {
            Value::Object(map) => {
                map.get("_type").and_then(Value::as_str) == Some("EnumItem")
                    && map
                        .get("enumType")
                        .and_then(Value::as_str)
                        .is_none_or(str::is_empty)
                    || map.values().any(lacks)
            }
            Value::Array(values) => values.iter().any(lacks),
            _ => false,
        }
    }
    let inside = |value: &Value| match value {
        Value::Object(map) => map.values().any(lacks),
        Value::Array(values) => values.iter().any(lacks),
        _ => false,
    };
    instance.properties.values().any(inside) || instance.attributes.values().any(lacks)
}

/// The observed store as it came in: its bytes, or how to get them. Under
/// store ids, with nothing to rewrite, those bytes are what is written.
#[derive(Clone, Copy)]
enum ObservedBytes<'a> {
    Given(&'a [u8]),
    Encode(&'a dyn Fn() -> Result<Vec<u8>>),
}

struct AlignmentInput<'a> {
    observed_bytes: ObservedBytes<'a>,
    keep_viewport_camera: bool,
    cache_key: Option<SettingsAlignmentCacheKey>,
    started: std::time::Instant,
    /// Set where the store the alignment leaves holds exactly the observed
    /// document, with the viewport camera it kept.
    stored_as_observed: Option<&'a AtomicBool>,
    /// The file of the store aligned to, which a store written for it is
    /// written over.
    previous: Option<&'a [u8]>,
}

fn same_instances(reference: &SettingsBytecode, observed: &SettingsBytecode) -> bool {
    reference.instances.len() == observed.instances.len()
        && reference
            .instances
            .par_iter()
            .zip(&observed.instances)
            .all(|(reference, observed)| reference == observed)
}

fn align_settings_documents(
    mut reference: SettingsBytecode,
    mut observed: SettingsBytecode,
    input: AlignmentInput<'_>,
) -> Result<SettingsAlignment> {
    let AlignmentInput {
        observed_bytes,
        keep_viewport_camera,
        cache_key,
        started,
        stored_as_observed,
        previous,
    } = input;
    let mut phases = AlignmentPhases {
        instances: observed.instances.len(),
        started,
    };
    phases.end("decode");
    let viewport_camera = keep_viewport_camera
        .then(|| reference_viewport_camera(&reference))
        .flatten();
    let keep_camera = |observed: &mut SettingsBytecode, is_aligned| {
        (viewport_camera.as_ref())
            .is_some_and(|camera| keep_reference_viewport_camera(camera, observed, is_aligned))
    };
    let topology_matches = settings_topology_matches(&reference, &observed);
    let mut positionally_equivalent = topology_matches
        && positional_values_equivalent(&reference, &observed, None, false, Placed::default());
    let camera_kept_early =
        topology_matches && !positionally_equivalent && keep_camera(&mut observed, false);
    if camera_kept_early {
        positionally_equivalent =
            positional_values_equivalent(&reference, &observed, None, false, Placed::default());
    }
    phases.end("comparison by position");
    if positionally_equivalent {
        if positions_add_values(&reference, &observed) {
            if !align_settings_ids_to_reference(&reference, &mut observed) {
                bail!("duplicate instance identity is ambiguous after comparing references");
            }
            keep_camera(&mut observed, true);
            let upgraded = encode_settings_bytecode_over(&observed, false, previous)?;
            drop_settings_documents(reference, observed);
            return Ok(SettingsAlignment::Changed(upgraded));
        }
        if let Some(key) = cache_key.filter(|_| !camera_kept_early) {
            cache_settings_alignment(key);
        }
        if let Some(stored_as_observed) = stored_as_observed {
            stored_as_observed.store(same_instances(&reference, &observed), Ordering::Relaxed);
        }
        drop_settings_documents(reference, observed);
        return Ok(SettingsAlignment::Equivalent);
    }
    let viewport_camera = viewport_camera.map(|camera| camera.naming_by_ids(&reference));
    let keep_camera = |observed: &mut SettingsBytecode| {
        viewport_camera
            .as_ref()
            .is_some_and(|camera| keep_reference_viewport_camera(camera, observed, true))
    };
    let already_aligned =
        topology_matches && identities_already_aligned(&reference, &observed, Placed::default());
    phases.end("identity check");
    if already_aligned {
        rayon::join(
            || stabilize_settings_reference_ids(&mut reference),
            || stabilize_settings_reference_ids(&mut observed),
        );
        let camera_kept = keep_camera(&mut observed) || camera_kept_early;
        phases.end("reference ids");
        let keep_encoding = reference
            .instances
            .iter()
            .all(|instance| is_store_identity(&instance.settings_id));
        let aligned = if camera_kept || !keep_encoding {
            encode_settings_bytecode_over(&observed, false, previous)?
        } else {
            match observed_bytes {
                ObservedBytes::Given(bytes) => bytes.to_vec(),
                ObservedBytes::Encode(encode) => encode()?,
            }
        };
        phases.end("encode in place");
        let same = stored_as_observed.map(|_| same_instances(&reference, &observed));
        let result =
            finish_settings_alignment(reference, observed, aligned, cache_key, camera_kept);
        if let (Some(stored_as_observed), Some(same), Ok(result)) =
            (stored_as_observed, same, &result)
        {
            stored_as_observed.store(
                same || matches!(result, SettingsAlignment::Changed(_)),
                Ordering::Relaxed,
            );
        }
        phases.end("final comparison");
        return result;
    }
    match align_settings_ids_for_contiguous_structural_change(&mut reference, &mut observed) {
        ContiguousStructuralAlignment::Aligned { ids_kept } => {
            phases.end("structural matching");
            // The camera names what it refers to by id, all others by place.
            let by_place = !keep_camera(&mut observed)
                || !(viewport_camera.as_ref()).is_some_and(ReferenceViewportCamera::has_references);
            let aligned = encode_settings_bytecode_over(&observed, by_place, previous)?;
            if let Some(stored_as_observed) = stored_as_observed {
                stored_as_observed.store(ids_kept, Ordering::Relaxed);
            }
            drop_settings_documents(reference, observed);
            phases.end("encode after structural matching");
            return Ok(SettingsAlignment::Changed(aligned));
        }
        ContiguousStructuralAlignment::NotApplicable => {
            rayon::join(
                || stabilize_settings_reference_ids(&mut reference),
                || stabilize_settings_reference_ids(&mut observed),
            );
        }
    }
    phases.end("structural attempt");
    if !align_settings_ids_to_reference(&reference, &mut observed) {
        bail!("duplicate instance identity is ambiguous after comparing references");
    }
    phases.end("identity matching");
    let camera_kept = keep_camera(&mut observed) || camera_kept_early;
    canonicalize_settings_property_names(&mut reference)?;
    let restored = canonicalize_settings_property_names_recording(&mut observed)?;
    let equivalent = settings_documents_match(&reference, &observed, false)
        && !document_adds_values(&reference, &observed);
    drop_settings_document(reference);
    phases.end("final comparison");
    if equivalent {
        if let Some(key) = cache_key.filter(|_| !camera_kept) {
            cache_settings_alignment(key);
        }
        drop_settings_document(observed);
        return Ok(SettingsAlignment::Equivalent);
    }
    for (index, original) in restored {
        observed.instances[index].properties = original;
    }
    let aligned = encode_settings_bytecode_over(&observed, false, previous)?;
    phases.end("encode");
    drop_settings_document(observed);
    Ok(SettingsAlignment::Changed(aligned))
}

/// Step timings of one alignment in the trace log, for stores large enough
/// to matter.
struct AlignmentPhases {
    instances: usize,
    started: std::time::Instant,
}

impl AlignmentPhases {
    fn end(&mut self, phase: &str) {
        if self.instances >= 4_096 {
            crate::app::timing::log_timing(
                &format!(
                    "settings alignment of {} instances: {phase}",
                    self.instances
                ),
                self.started,
            );
        }
        self.started = std::time::Instant::now();
    }
}

/// Equal, unique IDs can be kept when matching is guaranteed to preserve
/// their positions. Store IDs are matched directly; runtime and numeric IDs
/// additionally need the same topology and either exact persistent matches
/// or unchanged duplicate subtrees with consistent incoming references.
/// A moved persistent ID or viewport role invalidates either proof.
fn identities_already_aligned(
    reference: &SettingsBytecode,
    observed: &SettingsBytecode,
    placed: Placed,
) -> bool {
    let mut seen = AHashSet::with_capacity(observed.instances.len());
    let mut all_store_ids = true;
    if reference.instances.len() != observed.instances.len() + placed.len
        || !observed
            .instances
            .iter()
            .enumerate()
            .all(|(index, observed)| {
                let reference = &reference.instances[placed.at(index)];
                all_store_ids &= is_store_identity(&reference.settings_id);
                reference.settings_id == observed.settings_id
                    && seen.insert(reference.settings_id.as_str())
            })
        || placed.camera(reference)
            != workspace_current_camera_index(observed).map(|index| placed.at(index))
    {
        return false;
    }
    if all_store_ids {
        persistent_identities_follow_mapping(reference, observed, |index| Some(placed.at(index)))
    } else {
        settings_topology_placed(reference, observed, placed)
            && (positional_identities_match_exactly(reference, observed, placed)
                || positional_identity_preserved(reference, observed, placed))
    }
}

fn positional_identities_match_exactly(
    reference: &SettingsBytecode,
    observed: &SettingsBytecode,
    placed: Placed,
) -> bool {
    let (reference_ids, observed_ids) = rayon::join(
        || persistent_identity_index(reference),
        || persistent_identity_index(observed),
    );
    let camera = workspace_current_camera_index(observed);
    let sole_root = (reference.instances.iter().enumerate())
        .filter(|(index, instance)| !placed.passes(*index) && instance.parent_index.is_none())
        .count()
        == 1;
    observed
        .instances
        .par_iter()
        .enumerate()
        .all(|(index, instance)| {
            if camera == Some(index) {
                return true;
            }
            let persistent = persistent_identity(instance)
                .filter(|id| observed_ids.get(id) == Some(&Some(index)))
                .and_then(|id| reference_ids.get(id).copied().flatten())
                .filter(|candidate| {
                    let held = &reference.instances[*candidate];
                    held.class_name == instance.class_name || held.name == instance.name
                });
            persistent.map_or_else(
                || {
                    !instance.settings_id.starts_with("debug:")
                        || (sole_root && instance.parent_index.is_none())
                },
                |candidate| candidate == placed.at(index),
            )
        })
}

/// Whether the aligned store says the same as the reference, in which case
/// the reference's bytes stay.
fn finish_settings_alignment(
    mut reference: SettingsBytecode,
    mut observed: SettingsBytecode,
    aligned: Vec<u8>,
    cache_key: Option<SettingsAlignmentCacheKey>,
    camera_kept: bool,
) -> Result<SettingsAlignment> {
    canonicalize_settings_property_names(&mut reference)?;
    canonicalize_settings_property_names(&mut observed)?;
    let result = if settings_documents_match(&reference, &observed, false)
        && !document_adds_values(&reference, &observed)
    {
        if let Some(key) = cache_key.filter(|_| !camera_kept) {
            cache_settings_alignment(key);
        }
        SettingsAlignment::Equivalent
    } else {
        SettingsAlignment::Changed(aligned)
    };
    drop_settings_documents(reference, observed);
    Ok(result)
}

pub(crate) fn drop_settings_document(document: SettingsBytecode) {
    let SettingsBytecode { instances, .. } = document;
    let count = instances.len();
    if count >= 8_192 && rayon::current_num_threads() > 1 {
        instances.into_par_iter().for_each(drop);
        if count >= 32_768 {
            crate::daemon::memory::release_between_phases();
        }
    } else {
        drop(instances);
    }
}

pub(crate) fn drop_settings_documents(left: SettingsBytecode, right: SettingsBytecode) {
    let total = left.instances.len().saturating_add(right.instances.len());
    if total >= 16_384 && rayon::current_num_threads() > 1 {
        let SettingsBytecode {
            instances: left, ..
        } = left;
        let SettingsBytecode {
            instances: right, ..
        } = right;
        left.into_par_iter().chain(right).for_each(drop);
        if total >= 65_536 {
            crate::daemon::memory::release_between_phases();
        }
    } else {
        drop(left);
        drop(right);
    }
}

pub(crate) fn stabilize_settings_reference_ids(document: &mut SettingsBytecode) {
    stabilize_settings_reference_ids_with_remap(document, None, false);
}

/// `stabilize_settings_reference_ids` for the instances at `rows` of a
/// document that holds its instances under `ids`.
pub(crate) fn stabilize_rows(
    document: &mut SettingsBytecode,
    rows: std::ops::Range<usize>,
    ids: &[String],
) {
    document.instances[rows]
        .par_iter_mut()
        .for_each(|instance| {
            stabilize_record_references(&mut instance.properties, ids);
            stabilize_record_references(&mut instance.attributes, ids);
        });
}

/// Gives the references of the instances at `rows` the ids `remap` gives
/// the instances they name, as an alignment by position does for a store of
/// `service` whose instances took those ids (`remap_positional_ids`).
pub(crate) fn remap_rows(
    document: &mut SettingsBytecode,
    rows: std::ops::Range<usize>,
    remap: &HashMap<String, String>,
    service: &str,
) {
    document.instances[rows]
        .par_iter_mut()
        .for_each(|instance| {
            remap_record_reference_ids(&mut instance.properties, remap, Some(service));
            remap_record_reference_ids(&mut instance.attributes, remap, Some(service));
        });
}

/// Where each instance of `reference` stands in `observed`, when the two
/// copies of a store hold the same instances and they may be told by their
/// places: the two hold the same names, classes and parents in the same
/// order, or, under a parent, the same children with those of one name and
/// class in the same order (Studio keeps a camera or a terrain of its own
/// ahead of what an import brings beside it). The viewport camera is the
/// same instance in both, and no identity says an instance stands elsewhere
/// in the other copy. The values of instances that have a namesake are the
/// caller's to compare.
///
/// The second answer marks the instances of copies in another order that
/// nothing but their order among namesakes tells, with all under them: the
/// caller takes such a pair for one instance only where the two hold the
/// same in full.
pub(crate) fn instance_places(
    reference: &SettingsBytecode,
    observed: &SettingsBytecode,
) -> Option<(Vec<usize>, Vec<bool>)> {
    let count = reference.instances.len();
    let (places, by_order) = if settings_topology_matches(reference, observed) {
        ((0..count).collect::<Vec<_>>(), vec![false; count])
    } else {
        places_among_namesakes(reference, observed)?
    };
    let mut origins = vec![0; places.len()];
    for (index, place) in places.iter().enumerate() {
        origins[*place] = index;
    }
    if places
        .iter()
        .enumerate()
        .any(|(index, place)| index != *place)
    {
        let ids = reference
            .instances
            .iter()
            .enumerate()
            .map(|(index, instance)| (instance.settings_id.as_str(), index))
            .collect::<AHashMap<_, _>>();
        let follows = observed
            .instances
            .iter()
            .enumerate()
            .all(|(place, instance)| {
                let id = instance.settings_id.as_str();
                id.starts_with("debug:") || ids.get(id).is_none_or(|index| *index == origins[place])
            });
        if !follows {
            return None;
        }
    }
    let origin = |place: usize| Some(origins[place]);
    let cameras =
        paired_views(reference, observed, None).is_none_or(|(held, seen)| places[held] == seen);
    (cameras
        && persistent_identities_follow_mapping(reference, observed, origin)
        && store_identities_follow_mapping(reference, observed, origin))
    .then_some((places, by_order))
}

/// Each instance of `reference` with the instance of `observed` that has
/// its name and class under its parent's counterpart, the namesakes of one
/// parent in their order, and whether its order among namesakes, or that of
/// an instance above it, is all that tells it. `None` where the two hold
/// other instances.
fn places_among_namesakes(
    reference: &SettingsBytecode,
    observed: &SettingsBytecode,
) -> Option<(Vec<usize>, Vec<bool>)> {
    let count = reference.instances.len();
    if observed.instances.len() != count {
        return None;
    }
    let mut namesakes = AHashMap::<_, (Vec<usize>, usize)>::new();
    for (index, instance) in observed.instances.iter().enumerate() {
        let key = (
            instance.parent_index,
            instance.name.as_str(),
            instance.class_name.as_str(),
        );
        namesakes.entry(key).or_default().0.push(index);
    }
    let mut by_parent = (0..count).collect::<Vec<_>>();
    by_parent.sort_by_key(|index| reference.instances[*index].parent_index);
    let children = |parent: Option<usize>| {
        let start =
            by_parent.partition_point(|index| reference.instances[*index].parent_index < parent);
        by_parent[start..]
            .iter()
            .copied()
            .take_while(move |index| reference.instances[*index].parent_index == parent)
    };
    let mut places = vec![usize::MAX; count];
    let mut by_order = vec![false; count];
    let mut placed = Vec::with_capacity(count);
    let mut place = |index: usize, under: Option<usize>| {
        let instance = &reference.instances[index];
        let (namesakes, next) =
            namesakes.get_mut(&(under, instance.name.as_str(), instance.class_name.as_str()))?;
        *next += 1;
        Some((*namesakes.get(*next - 1)?, namesakes.len() > 1))
    };
    for root in children(None) {
        (places[root], by_order[root]) = place(root, None)?;
        placed.push(root);
    }
    let mut next = 0;
    while let Some(parent) = placed.get(next).copied() {
        next += 1;
        let under = Some(places[parent]);
        for child in children(Some(parent)) {
            let (at, among_namesakes) = place(child, under)?;
            places[child] = at;
            by_order[child] = among_namesakes || by_order[parent];
            placed.push(child);
        }
    }
    (placed.len() == count).then_some((places, by_order))
}

fn stabilize_settings_reference_ids_with_remap(
    document: &mut SettingsBytecode,
    remap: Option<&HashMap<String, String>>,
    keep_instance_indices: bool,
) {
    let ids = document
        .instances
        .iter()
        .map(|instance| instance.settings_id.clone())
        .collect::<Vec<_>>();
    let empty_remap = HashMap::new();
    let service = remap
        .and_then(|_| store_service(document))
        .map(str::to_string);
    let stabilize = |instance: &mut SettingsBytecodeInstance| {
        if keep_instance_indices || remap.is_some() {
            let remap = remap.unwrap_or(&empty_remap);
            remap_and_stabilize_record_references(
                &mut instance.properties,
                &ids,
                remap,
                keep_instance_indices,
                service.as_deref(),
            );
            remap_and_stabilize_record_references(
                &mut instance.attributes,
                &ids,
                remap,
                keep_instance_indices,
                service.as_deref(),
            );
        } else {
            stabilize_record_references(&mut instance.properties, &ids);
            stabilize_record_references(&mut instance.attributes, &ids);
        }
    };
    if document.instances.len() >= 2_048 && rayon::current_num_threads() > 1 {
        document.instances.par_iter_mut().for_each(stabilize);
    } else {
        document.instances.iter_mut().for_each(stabilize);
    }
}

enum ReferenceTarget {
    Internal(usize),
    External(Value),
}

struct ReferenceEdge {
    slot: std::sync::Arc<str>,
    target: ReferenceTarget,
}

struct IncomingReference {
    slot: std::sync::Arc<str>,
    source: usize,
}

struct ReferenceGraph {
    outgoing_offsets: Vec<u32>,
    outgoing_edges: Vec<ReferenceEdge>,
    incoming_offsets: Vec<u32>,
    incoming_edges: Vec<IncomingReference>,
}

impl ReferenceGraph {
    #[inline]
    fn outgoing(&self, index: usize) -> &[ReferenceEdge] {
        let start = self.outgoing_offsets[index] as usize;
        let end = self.outgoing_offsets[index + 1] as usize;
        &self.outgoing_edges[start..end]
    }

    #[inline]
    fn incoming(&self, index: usize) -> &[IncomingReference] {
        let start = self.incoming_offsets[index] as usize;
        let end = self.incoming_offsets[index + 1] as usize;
        &self.incoming_edges[start..end]
    }

    #[inline]
    fn has_outgoing(&self, index: usize) -> bool {
        self.outgoing_offsets[index] != self.outgoing_offsets[index + 1]
    }

    #[inline]
    fn has_edges(&self, index: usize) -> bool {
        self.outgoing_offsets[index] != self.outgoing_offsets[index + 1]
            || self.incoming_offsets[index] != self.incoming_offsets[index + 1]
    }
}

struct RawReferenceEdge<'a> {
    source: u32,
    slot: std::sync::Arc<str>,
    target_id: Option<&'a str>,
    value: &'a Value,
}

fn build_reference_graph(document: &SettingsBytecode) -> ReferenceGraph {
    fn collect_chunk<'a>(
        chunk_start: usize,
        instances: &'a [SettingsBytecodeInstance],
    ) -> Vec<RawReferenceEdge<'a>> {
        let mut slot = String::new();
        let mut raw: Vec<RawReferenceEdge<'a>> = Vec::new();
        for (offset, instance) in instances.iter().enumerate() {
            let source = (chunk_start + offset) as u32;
            slot.clear();
            slot.push_str("properties");
            collect_object_raw_references(&instance.properties, &mut slot, source, &mut raw);
            if !instance.attributes.is_empty() {
                slot.clear();
                slot.push_str("attributes");
                collect_object_raw_references(&instance.attributes, &mut slot, source, &mut raw);
            }
        }
        raw
    }
    let count = document.instances.len();
    let chunk_raw: Vec<Vec<RawReferenceEdge<'_>>> =
        if count >= 2_048 && rayon::current_num_threads() > 1 {
            document
                .instances
                .par_chunks(512)
                .enumerate()
                .map(|(chunk_idx, chunk)| collect_chunk(chunk_idx * 512, chunk))
                .collect()
        } else {
            vec![collect_chunk(0, &document.instances)]
        };
    let total_outgoing: usize = chunk_raw.iter().map(Vec::len).sum();
    if total_outgoing == 0 {
        return ReferenceGraph {
            outgoing_offsets: vec![0u32; count + 1],
            outgoing_edges: Vec::new(),
            incoming_offsets: vec![0u32; count + 1],
            incoming_edges: Vec::new(),
        };
    }
    let needs_by_id = chunk_raw
        .iter()
        .any(|chunk| chunk.iter().any(|edge| edge.target_id.is_some()));
    let by_id = if needs_by_id {
        let mut map = AHashMap::with_capacity(count);
        for (index, instance) in document.instances.iter().enumerate() {
            map.insert(instance.settings_id.as_str(), index);
        }
        map
    } else {
        AHashMap::new()
    };
    let mut outgoing_offsets = vec![0u32; count + 1];
    let mut outgoing_edges = Vec::with_capacity(total_outgoing);
    let mut incoming_counts = vec![0u32; count];
    let mut total_incoming = 0usize;
    let mut prev_source = 0usize;
    for chunk in chunk_raw {
        for raw in chunk {
            let source_idx = raw.source as usize;
            while prev_source < source_idx {
                prev_source += 1;
                outgoing_offsets[prev_source] = outgoing_edges.len() as u32;
            }
            let target = raw
                .target_id
                .and_then(|id| by_id.get(id).copied())
                .map(ReferenceTarget::Internal)
                .unwrap_or_else(|| ReferenceTarget::External(raw.value.clone()));
            if let ReferenceTarget::Internal(target_idx) = target {
                incoming_counts[target_idx] += 1;
                total_incoming += 1;
            }
            outgoing_edges.push(ReferenceEdge {
                slot: raw.slot,
                target,
            });
        }
    }
    drop(by_id);
    while prev_source < count {
        prev_source += 1;
        outgoing_offsets[prev_source] = outgoing_edges.len() as u32;
    }
    let mut incoming_offsets = Vec::with_capacity(count + 1);
    let mut running = 0u32;
    for &c in &incoming_counts {
        incoming_offsets.push(running);
        running += c;
    }
    incoming_offsets.push(running);
    let incoming_edges = if total_incoming == 0 {
        Vec::new()
    } else {
        let mut incoming_slots: Vec<Option<IncomingReference>> =
            (0..total_incoming).map(|_| None).collect();
        incoming_counts.copy_from_slice(&incoming_offsets[..count]);
        for source in 0..count {
            let start = outgoing_offsets[source] as usize;
            let end = outgoing_offsets[source + 1] as usize;
            for edge in &outgoing_edges[start..end] {
                if let ReferenceTarget::Internal(target) = edge.target {
                    let pos = incoming_counts[target] as usize;
                    incoming_counts[target] += 1;
                    incoming_slots[pos] = Some(IncomingReference {
                        slot: std::sync::Arc::clone(&edge.slot),
                        source,
                    });
                }
            }
        }
        incoming_slots.into_iter().map(Option::unwrap).collect()
    };
    ReferenceGraph {
        outgoing_offsets,
        outgoing_edges,
        incoming_offsets,
        incoming_edges,
    }
}

fn collect_map_references(
    values: &Map<String, Value>,
    prefix: &str,
    by_id: &AHashMap<&str, usize>,
    output: &mut Vec<ReferenceEdge>,
) {
    let mut slot = prefix.to_string();
    collect_object_references(values, &mut slot, by_id, output);
}

fn collect_text_reference_ids(values: &Map<String, Value>, output: &mut AHashSet<String>) {
    for value in values.values() {
        collect_text_reference_ids_from_value(value, output);
    }
}

fn collect_text_reference_ids_from_value(value: &Value, output: &mut AHashSet<String>) {
    if !reconciliation_value_contains_reference(value) {
        return;
    }
    match value {
        Value::Array(values) => {
            for value in values {
                collect_text_reference_ids_from_value(value, output);
            }
        }
        Value::Object(object) => {
            if is_reference_object(object) {
                for key in ["settingsId", "instanceId"] {
                    if let Some(id) = object.get(key).and_then(Value::as_str) {
                        output.insert(id.to_string());
                    }
                }
            }
            for value in object.values() {
                collect_text_reference_ids_from_value(value, output);
            }
        }
        _ => {}
    }
}

fn collect_object_references(
    values: &Map<String, Value>,
    slot: &mut String,
    by_id: &AHashMap<&str, usize>,
    output: &mut Vec<ReferenceEdge>,
) {
    for (name, value) in values {
        if !matches!(value, Value::Array(_) | Value::Object(_))
            || !reconciliation_value_contains_reference(value)
        {
            continue;
        }
        let original_len = slot.len();
        write!(slot, "/{}:{name}", name.len()).expect("writing to a String cannot fail");
        collect_value_references(value, slot, by_id, output);
        slot.truncate(original_len);
    }
}

fn collect_value_references(
    value: &Value,
    slot: &mut String,
    by_id: &AHashMap<&str, usize>,
    output: &mut Vec<ReferenceEdge>,
) {
    match value {
        Value::Array(values) => {
            for (index, value) in values.iter().enumerate() {
                if !matches!(value, Value::Array(_) | Value::Object(_))
                    || !reconciliation_value_contains_reference(value)
                {
                    continue;
                }
                let original_len = slot.len();
                write!(slot, "[{index}]").expect("writing to a String cannot fail");
                collect_value_references(value, slot, by_id, output);
                slot.truncate(original_len);
            }
        }
        Value::Object(object) if is_reference_object(object) => {
            let id = object
                .get("settingsId")
                .or_else(|| object.get("instanceId"))
                .and_then(Value::as_str);
            let target = id
                .and_then(|id| by_id.get(id).copied())
                .map(ReferenceTarget::Internal)
                .unwrap_or_else(|| ReferenceTarget::External(value.clone()));
            output.push(ReferenceEdge {
                slot: std::sync::Arc::from(slot.as_str()),
                target,
            });
        }
        Value::Object(object) => collect_object_references(object, slot, by_id, output),
        _ => {}
    }
}

fn collect_object_raw_references<'a>(
    values: &'a Map<String, Value>,
    slot: &mut String,
    source: u32,
    output: &mut Vec<RawReferenceEdge<'a>>,
) {
    for (name, value) in values {
        if !matches!(value, Value::Array(_) | Value::Object(_)) {
            continue;
        }
        if let Value::Object(object) = value
            && is_reference_object(object)
        {
            let original_len = slot.len();
            write!(slot, "/{}:{name}", name.len()).expect("writing to a String cannot fail");
            let target_id = object
                .get("settingsId")
                .or_else(|| object.get("instanceId"))
                .and_then(Value::as_str);
            output.push(RawReferenceEdge {
                source,
                slot: std::sync::Arc::from(slot.as_str()),
                target_id,
                value,
            });
            slot.truncate(original_len);
            continue;
        }
        if !reconciliation_value_contains_reference(value) {
            continue;
        }
        let original_len = slot.len();
        write!(slot, "/{}:{name}", name.len()).expect("writing to a String cannot fail");
        collect_value_raw_references(value, slot, source, output);
        slot.truncate(original_len);
    }
}

fn collect_value_raw_references<'a>(
    value: &'a Value,
    slot: &mut String,
    source: u32,
    output: &mut Vec<RawReferenceEdge<'a>>,
) {
    match value {
        Value::Array(values) => {
            for (index, value) in values.iter().enumerate() {
                if !matches!(value, Value::Array(_) | Value::Object(_))
                    || !reconciliation_value_contains_reference(value)
                {
                    continue;
                }
                let original_len = slot.len();
                write!(slot, "[{index}]").expect("writing to a String cannot fail");
                collect_value_raw_references(value, slot, source, output);
                slot.truncate(original_len);
            }
        }
        Value::Object(object) if is_reference_object(object) => {
            let target_id = object
                .get("settingsId")
                .or_else(|| object.get("instanceId"))
                .and_then(Value::as_str);
            output.push(RawReferenceEdge {
                source,
                slot: std::sync::Arc::from(slot.as_str()),
                target_id,
                value,
            });
        }
        Value::Object(object) => {
            collect_object_raw_references(object, slot, source, output);
        }
        _ => {}
    }
}

fn matching_reference_evidence(
    reference_index: usize,
    observed_index: usize,
    reference_graph: &ReferenceGraph,
    observed_graph: &ReferenceGraph,
    assigned_reference: &[Option<usize>],
    assigned_observed: &[Option<usize>],
) -> Option<usize> {
    let reference_outgoing = reference_graph.outgoing(reference_index);
    let observed_outgoing = observed_graph.outgoing(observed_index);
    if reference_outgoing.len() != observed_outgoing.len() {
        return None;
    }

    let mut evidence = 0usize;
    for observed_edge in observed_outgoing {
        let reference_edge = reference_outgoing
            .iter()
            .find(|edge| edge.slot == observed_edge.slot)?;
        match (&reference_edge.target, &observed_edge.target) {
            (ReferenceTarget::External(reference), ReferenceTarget::External(observed)) => {
                if !reconciliation_values_equal(reference, observed, false) {
                    return None;
                }
                evidence += 1;
            }
            (
                ReferenceTarget::Internal(reference_target),
                ReferenceTarget::Internal(observed_target),
            ) => {
                let expected_reference = if *observed_target == observed_index {
                    Some(reference_index)
                } else {
                    assigned_reference[*observed_target]
                };
                let expected_observed = if *reference_target == reference_index {
                    Some(observed_index)
                } else {
                    assigned_observed[*reference_target]
                };
                if expected_reference.is_some_and(|target| target != *reference_target)
                    || expected_observed.is_some_and(|target| target != *observed_target)
                {
                    return None;
                }
                if expected_reference.is_some() || expected_observed.is_some() {
                    evidence += 1;
                }
            }
            _ => return None,
        }
    }

    let observed_incoming = observed_graph.incoming(observed_index);
    let reference_incoming = reference_graph.incoming(reference_index);
    for observed_edge in observed_incoming {
        let expected_source = if observed_edge.source == observed_index {
            Some(reference_index)
        } else {
            assigned_reference[observed_edge.source]
        };
        if let Some(expected_source) = expected_source {
            if !reference_incoming
                .iter()
                .any(|edge| edge.source == expected_source && edge.slot == observed_edge.slot)
            {
                return None;
            }
            evidence += 1;
        }
    }
    for reference_edge in reference_incoming {
        let expected_source = if reference_edge.source == reference_index {
            Some(observed_index)
        } else {
            assigned_observed[reference_edge.source]
        };
        if let Some(expected_source) = expected_source
            && !observed_incoming
                .iter()
                .any(|edge| edge.source == expected_source && edge.slot == reference_edge.slot)
        {
            return None;
        }
    }
    Some(evidence)
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct IdentityScore {
    has_reference_evidence: bool,
    reference_evidence: usize,
    content_matches: bool,
    subtree_matches: bool,
}

#[cfg(test)]
#[derive(Hash, PartialEq, Eq)]
struct IdentitySubtreeKey<'a> {
    name: &'a str,
    class_name: &'a str,
    properties: Vec<(&'a str, &'a Value)>,
    attributes: Vec<(&'a str, &'a Value)>,
    children: Vec<usize>,
}

#[inline]
fn fixed_identity_hasher() -> ahash::AHasher {
    use std::hash::BuildHasher as _;
    ahash::RandomState::with_seeds(
        0x243f_6a88_85a3_08d3,
        0x1319_8a2e_0370_7344,
        0xa409_3822_299f_31d0,
        0x082e_fa98_ec4e_6c89,
    )
    .build_hasher()
}

#[inline]
fn hash_str_fast(text: &str, hasher: &mut ahash::AHasher) {
    use std::hash::Hash as _;
    let bytes = text.as_bytes();
    bytes.len().hash(hasher);
    if bytes.len() <= 256 {
        bytes.hash(hasher);
    } else {
        bytes[..64].hash(hasher);
        let mid = bytes.len() / 2;
        bytes[mid - 32..mid + 32].hash(hasher);
        bytes[bytes.len() - 64..].hash(hasher);
    }
}

fn hash_value_fast(value: &Value, hasher: &mut ahash::AHasher, mut reflexive: Option<&mut bool>) {
    use std::hash::Hash as _;
    match value {
        Value::Null => 0u8.hash(hasher),
        Value::Bool(flag) => {
            1u8.hash(hasher);
            flag.hash(hasher);
        }
        Value::Number(number) => {
            2u8.hash(hasher);
            number.hash(hasher);
        }
        Value::String(text) => {
            3u8.hash(hasher);
            hash_str_fast(text, hasher);
        }
        Value::Array(items) => {
            4u8.hash(hasher);
            items.len().hash(hasher);
            for item in items {
                hash_value_fast(item, hasher, reflexive.as_deref_mut());
            }
        }
        Value::Object(map) => {
            5u8.hash(hasher);
            map.len().hash(hasher);
            let check_refl = reflexive.as_deref().is_some_and(|r| *r);
            let mut need_cframe_components = false;
            let mut saw_cframe_components = false;
            let mut need_enum_field = false;
            let mut saw_enum_field = false;
            let single_key = map.len() == 1;
            for (k, v) in map {
                if check_refl {
                    let ks = k.as_str();
                    if ks == "_type" {
                        if let Some(type_name) = v.as_str() {
                            match type_name {
                                "CFrame" => need_cframe_components = true,
                                "EnumItem" => need_enum_field = true,
                                "NumberSequence" | "ColorSequence" | "Font" => {
                                    if let Some(refl) = reflexive.as_deref_mut() {
                                        *refl = false;
                                    }
                                }
                                _ => {}
                            }
                        }
                    } else if single_key && matches!(ks, "NumberSequence" | "ColorSequence" | "Ref")
                    {
                        if let Some(refl) = reflexive.as_deref_mut() {
                            *refl = false;
                        }
                    } else if need_cframe_components && ks == "components" {
                        saw_cframe_components = matches!(
                            v,
                            Value::Array(arr) if arr.len() == 12 && arr.iter().all(Value::is_number)
                        );
                    } else if need_enum_field
                        && ((ks == "value" && v.is_u64()) || (ks == "name" && v.is_string()))
                    {
                        saw_enum_field = true;
                    }
                }
                k.hash(hasher);
                hash_value_fast(v, hasher, reflexive.as_deref_mut());
            }
            if check_refl
                && ((need_cframe_components && !saw_cframe_components)
                    || (need_enum_field && !saw_enum_field))
                && let Some(refl) = reflexive
            {
                *refl = false;
            }
        }
    }
}

struct CandidateRefKey<'a> {
    instance: &'a SettingsBytecodeInstance,
    subtree: usize,
    reference_identity: Option<usize>,
    hash: u64,
}

impl<'a> CandidateRefKey<'a> {
    fn new(
        instance: &'a SettingsBytecodeInstance,
        subtree: usize,
        reference_identity: Option<usize>,
    ) -> Self {
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = fixed_identity_hasher();
        subtree.hash(&mut hasher);
        reference_identity.hash(&mut hasher);
        instance.properties.len().hash(&mut hasher);
        for (k, v) in &instance.properties {
            k.hash(&mut hasher);
            hash_value_fast(v, &mut hasher, None);
        }
        instance.attributes.len().hash(&mut hasher);
        for (k, v) in &instance.attributes {
            k.hash(&mut hasher);
            hash_value_fast(v, &mut hasher, None);
        }
        Self {
            instance,
            subtree,
            reference_identity,
            hash: hasher.finish(),
        }
    }
}

impl PartialEq for CandidateRefKey<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.hash == other.hash
            && self.subtree == other.subtree
            && self.reference_identity == other.reference_identity
            && self.instance.properties == other.instance.properties
            && self.instance.attributes == other.instance.attributes
    }
}

impl Eq for CandidateRefKey<'_> {}

impl std::hash::Hash for CandidateRefKey<'_> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.hash.hash(state);
    }
}

fn identity_candidate_representatives(
    rows: RowSource<'_>,
    graph: &ReferenceGraph,
    subtree_keys: Option<&[usize]>,
    candidates: &[usize],
) -> (Vec<usize>, AHashMap<usize, usize>) {
    let mut groups = AHashMap::with_capacity(candidates.len());
    let mut representatives = Vec::new();
    let mut multiplicities = AHashMap::with_capacity(candidates.len());
    for &candidate in candidates {
        let instance = rows.get(candidate);
        let key = CandidateRefKey::new(
            instance,
            subtree_keys.map_or(0, |keys| keys[candidate]),
            graph.has_edges(candidate).then_some(candidate),
        );
        let representative = *groups.entry(key).or_insert_with(|| {
            representatives.push(candidate);
            candidate
        });
        *multiplicities.entry(representative).or_default() += 1;
    }
    (representatives, multiplicities)
}

fn identity_candidate_representatives_exact(
    rows: RowSource<'_>,
    graph: &ReferenceGraph,
    exact: &ExactSubtreeKeys,
    candidates: &[usize],
) -> (Vec<usize>, AHashMap<usize, usize>) {
    let mut by_exact_key: AHashMap<usize, usize> = AHashMap::new();
    let mut fallback_groups: AHashMap<CandidateRefKey<'_>, usize> = AHashMap::new();
    let mut representatives = Vec::new();
    let mut multiplicities = AHashMap::with_capacity(candidates.len());
    for &candidate in candidates {
        let subtree = exact.keys.0[candidate];
        let representative = if subtree != 0 && !graph.has_edges(candidate) {
            *by_exact_key.entry(subtree).or_insert_with(|| {
                representatives.push(candidate);
                candidate
            })
        } else {
            let instance = rows.get(candidate);
            let key = CandidateRefKey::new(
                instance,
                subtree,
                graph.has_edges(candidate).then_some(candidate),
            );
            *fallback_groups.entry(key).or_insert_with(|| {
                representatives.push(candidate);
                candidate
            })
        };
        *multiplicities.entry(representative).or_default() += 1;
    }
    (representatives, multiplicities)
}

/// Compact equivalent of `identity_candidate_representatives` / `_exact` that
/// requires zero row hydration: unreferenced candidates are deduplicated by
/// exact subtree key (when available) or by exact non-ref content digest, and
/// referenced candidates are kept individually (matching `CandidateRefKey`,
/// which distinguishes every referenced candidate by its own index).
fn compact_candidate_representatives(
    graph: &ReferenceGraph,
    exact: Option<&ExactSubtreeKeys>,
    ref_meta: &[CompactRowMeta],
    candidates: &[usize],
) -> (Vec<usize>, AHashMap<usize, usize>) {
    let mut by_exact_key: AHashMap<usize, usize> = AHashMap::new();
    let mut by_full_digest: AHashMap<([u8; 16], [u8; 16]), usize> = AHashMap::new();
    let mut representatives = Vec::new();
    let mut multiplicities = AHashMap::with_capacity(candidates.len());
    for &candidate in candidates {
        let representative = if graph.has_edges(candidate) {
            representatives.push(candidate);
            candidate
        } else if let Some(exact) = exact
            && exact.keys.0[candidate] != 0
        {
            *by_exact_key
                .entry(exact.keys.0[candidate])
                .or_insert_with(|| {
                    representatives.push(candidate);
                    candidate
                })
        } else {
            let m = ref_meta[candidate];
            *by_full_digest
                .entry((m.full_digest, m.unique_id_digest))
                .or_insert_with(|| {
                    representatives.push(candidate);
                    candidate
                })
        };
        *multiplicities.entry(representative).or_default() += 1;
    }
    (representatives, multiplicities)
}

struct DocTree {
    child_offsets: Vec<u32>,
    child_indices: Vec<u32>,
}

impl DocTree {
    fn build(document: &SettingsBytecode) -> Self {
        let count = document.instances.len();
        let mut counts = vec![0u32; count];
        for instance in &document.instances {
            if let Some(parent) = instance.parent_index
                && parent < count
            {
                counts[parent] += 1;
            }
        }
        let mut child_offsets = Vec::with_capacity(count + 1);
        let mut total = 0u32;
        for &c in &counts {
            child_offsets.push(total);
            total += c;
        }
        child_offsets.push(total);
        let mut child_indices = vec![0u32; total as usize];
        counts.copy_from_slice(&child_offsets[..count]);
        for (index, instance) in document.instances.iter().enumerate() {
            if let Some(parent) = instance.parent_index
                && parent < count
            {
                let slot = counts[parent] as usize;
                child_indices[slot] = index as u32;
                counts[parent] += 1;
            }
        }
        Self {
            child_offsets,
            child_indices,
        }
    }

    #[inline]
    fn children(&self, index: usize) -> &[u32] {
        let start = self.child_offsets[index] as usize;
        let end = self.child_offsets[index + 1] as usize;
        &self.child_indices[start..end]
    }
}

struct ExactSubtreeKeys {
    keys: (Vec<usize>, Vec<usize>),
    /// True when `holds_same_content(ref[i], ref[i])` is guaranteed true.
    ref_reflexive: Vec<bool>,
}

fn prepare_subtree_levels(
    document: &SettingsBytecode,
    tree: &DocTree,
    mut required: Vec<bool>,
) -> (Vec<bool>, Vec<Vec<u32>>) {
    let count = document.instances.len();
    let mut pending = required
        .iter()
        .enumerate()
        .filter_map(|(index, &needed)| needed.then_some(index as u32))
        .collect::<Vec<_>>();
    while let Some(index) = pending.pop() {
        for &child in tree.children(index as usize) {
            let child_idx = child as usize;
            if !required[child_idx] {
                required[child_idx] = true;
                pending.push(child);
            }
        }
    }
    let mut remaining = Vec::with_capacity(count);
    let mut ready = Vec::new();
    for (index, &is_required) in required.iter().enumerate() {
        let deg = tree.child_offsets[index + 1] - tree.child_offsets[index];
        remaining.push(deg);
        if deg == 0 && is_required {
            ready.push(index as u32);
        }
    }
    let mut height = vec![0u32; count];
    let mut in_levels = vec![false; count];
    let mut levels: Vec<Vec<u32>> = Vec::new();
    while let Some(node) = ready.pop() {
        let idx = node as usize;
        in_levels[idx] = true;
        let h = height[idx] as usize;
        if h >= levels.len() {
            levels.resize_with(h + 1, Vec::new);
        }
        levels[h].push(node);
        if let Some(parent) = document.instances[idx].parent_index
            && parent < count
            && required[parent]
        {
            let next_h = height[idx] + 1;
            if next_h > height[parent] {
                height[parent] = next_h;
            }
            remaining[parent] -= 1;
            if remaining[parent] == 0 {
                ready.push(parent as u32);
            }
        }
    }
    (in_levels, levels)
}

#[inline]
fn property_name_is_stable_no_ref(name: &str, value: &Value) -> bool {
    // Studio adds the last two to a mesh the files made, once it has loaded,
    // and an empty Content where a place it opens has none.
    let is_no_content =
        name.ends_with("Content") && value["_type"] == "Content" && value["value"] == "";
    !is_no_content
        && !matches!(name, "ScriptGuid" | "MeshSize" | "PhysicalConfigData")
        && !reconciliation_property_is_derived(name)
        && !reconciliation_property_is_metadata(name, value)
}

fn hash_instance_self_content(
    instance: &SettingsBytecodeInstance,
    no_refs: bool,
    check_reflexive: bool,
) -> (u64, bool) {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = fixed_identity_hasher();
    let mut reflexive = check_reflexive;
    instance.name.hash(&mut hasher);
    instance.class_name.hash(&mut hasher);
    0x11u8.hash(&mut hasher);
    for (name, value) in &instance.properties {
        if !property_name_is_stable_no_ref(name, value) {
            continue;
        }
        if !no_refs && reconciliation_value_contains_reference(value) {
            continue;
        }
        name.hash(&mut hasher);
        hash_value_fast(
            value,
            &mut hasher,
            check_reflexive.then_some(&mut reflexive),
        );
    }
    0x22u8.hash(&mut hasher);
    for (name, value) in &instance.attributes {
        if !no_refs && reconciliation_value_contains_reference(value) {
            continue;
        }
        name.hash(&mut hasher);
        hash_value_fast(
            value,
            &mut hasher,
            check_reflexive.then_some(&mut reflexive),
        );
    }
    (hasher.finish(), reflexive)
}

fn exact_stable_map_eq(
    left: &Map<String, Value>,
    right: &Map<String, Value>,
    ignore_transient: bool,
    left_no_refs: bool,
    right_no_refs: bool,
) -> bool {
    if !ignore_transient && left_no_refs && right_no_refs {
        return left == right;
    }
    let mut left_iter = left.iter().filter(|(name, value)| {
        (!ignore_transient || property_name_is_stable_no_ref(name, value))
            && (left_no_refs || !reconciliation_value_contains_reference(value))
    });
    let mut right_iter = right.iter().filter(|(name, value)| {
        (!ignore_transient || property_name_is_stable_no_ref(name, value))
            && (right_no_refs || !reconciliation_value_contains_reference(value))
    });
    loop {
        match (left_iter.next(), right_iter.next()) {
            (Some((lk, lv)), Some((rk, rv))) => {
                if lk != rk || lv != rv {
                    return false;
                }
            }
            (None, None) => return true,
            _ => return false,
        }
    }
}

/// What a row of either document holds itself, apart from its name, class and children.
/// A row is named by its side (`true` for the observed document) and its index.
trait SubtreeContent: Sync {
    /// The hash of a reference row's content, and whether that content equals itself.
    fn reference(&self, index: usize) -> (u64, bool);
    fn observed(&self, index: usize) -> u64;
    fn same(&self, left: (bool, usize), right: (bool, usize)) -> bool;
}

/// The rows of two decoded documents, told apart by their values.
struct DecodedContent<'a> {
    reference: &'a SettingsBytecode,
    ref_graph: &'a ReferenceGraph,
    observed: &'a SettingsBytecode,
    obs_graph: &'a ReferenceGraph,
}

impl DecodedContent<'_> {
    /// The row and whether it names no other instance.
    fn row(&self, (observed, index): (bool, usize)) -> (&SettingsBytecodeInstance, bool) {
        if observed {
            (
                &self.observed.instances[index],
                !self.obs_graph.has_outgoing(index),
            )
        } else {
            (
                &self.reference.instances[index],
                !self.ref_graph.has_outgoing(index),
            )
        }
    }
}

impl SubtreeContent for DecodedContent<'_> {
    fn reference(&self, index: usize) -> (u64, bool) {
        let (instance, no_refs) = self.row((false, index));
        hash_instance_self_content(instance, no_refs, true)
    }

    fn observed(&self, index: usize) -> u64 {
        let (instance, no_refs) = self.row((true, index));
        hash_instance_self_content(instance, no_refs, false).0
    }

    fn same(&self, left: (bool, usize), right: (bool, usize)) -> bool {
        let ((left, left_no_refs), (right, right_no_refs)) = (self.row(left), self.row(right));
        exact_stable_map_eq(
            &left.properties,
            &right.properties,
            true,
            left_no_refs,
            right_no_refs,
        ) && exact_stable_map_eq(
            &left.attributes,
            &right.attributes,
            false,
            left_no_refs,
            right_no_refs,
        )
    }
}

fn compute_subtree_keys(
    reference: &SettingsBytecode,
    ref_required: Vec<bool>,
    observed: &SettingsBytecode,
    obs_tree: &DocTree,
    obs_required: Vec<bool>,
    content: &impl SubtreeContent,
) -> ExactSubtreeKeys {
    use std::hash::{Hash as _, Hasher as _};
    const OBS_BIT: u32 = 1 << 31;
    const IDX_MASK: u32 = !OBS_BIT;

    let ref_count = reference.instances.len();
    let obs_count = observed.instances.len();
    assert!(ref_count < (OBS_BIT as usize) && obs_count < (OBS_BIT as usize));

    let ((ref_tree, (ref_in_levels, ref_levels)), (obs_in_levels, obs_levels)) = rayon::join(
        || {
            let tree = DocTree::build(reference);
            let prepared = prepare_subtree_levels(reference, &tree, ref_required);
            (tree, prepared)
        },
        || prepare_subtree_levels(observed, obs_tree, obs_required),
    );

    let parallel = ref_count + obs_count >= 512 && rayon::current_num_threads() > 1;
    let ((ref_self_hash, ref_reflexive), obs_self_hash) = rayon::join(
        || {
            let compute = |index: usize| {
                if !ref_in_levels[index] {
                    (0u64, false)
                } else {
                    content.reference(index)
                }
            };
            let pairs: Vec<(u64, bool)> = if parallel {
                (0..ref_count).into_par_iter().map(compute).collect()
            } else {
                (0..ref_count).map(compute).collect()
            };
            let mut hashes = Vec::with_capacity(ref_count);
            let mut refl = Vec::with_capacity(ref_count);
            for (h, r) in pairs {
                hashes.push(h);
                refl.push(r);
            }
            (hashes, refl)
        },
        || {
            let compute = |index: usize| {
                if !obs_in_levels[index] {
                    0u64
                } else {
                    content.observed(index)
                }
            };
            if parallel {
                (0..obs_count)
                    .into_par_iter()
                    .map(compute)
                    .collect::<Vec<_>>()
            } else {
                (0..obs_count).map(compute).collect::<Vec<_>>()
            }
        },
    );
    drop(ref_in_levels);
    drop(obs_in_levels);

    let max_height = ref_levels.len().max(obs_levels.len());
    let mut ref_result = vec![0usize; ref_count];
    let mut obs_result = vec![0usize; obs_count];
    let mut ref_child_keys = if max_height > 1 {
        vec![0u32; ref_tree.child_indices.len()]
    } else {
        Vec::new()
    };
    let mut obs_child_keys = if max_height > 1 {
        vec![0u32; obs_tree.child_indices.len()]
    } else {
        Vec::new()
    };

    let mut next_id = 1usize;
    for height in 0..max_height {
        let r_nodes = ref_levels.get(height).map_or(&[][..], Vec::as_slice);
        let o_nodes = obs_levels.get(height).map_or(&[][..], Vec::as_slice);
        let total = r_nodes.len() + o_nodes.len();
        if total == 0 {
            continue;
        }
        if height > 0 {
            for &node in r_nodes {
                let idx = node as usize;
                let start = ref_tree.child_offsets[idx] as usize;
                let end = ref_tree.child_offsets[idx + 1] as usize;
                for (slot, &child) in ref_child_keys[start..end]
                    .iter_mut()
                    .zip(&ref_tree.child_indices[start..end])
                {
                    *slot = ref_result[child as usize] as u32;
                }
                ref_child_keys[start..end].sort_unstable();
            }
            for &node in o_nodes {
                let idx = node as usize;
                let start = obs_tree.child_offsets[idx] as usize;
                let end = obs_tree.child_offsets[idx + 1] as usize;
                for (slot, &child) in obs_child_keys[start..end]
                    .iter_mut()
                    .zip(&obs_tree.child_indices[start..end])
                {
                    *slot = obs_result[child as usize] as u32;
                }
                obs_child_keys[start..end].sort_unstable();
            }
        }

        let full_hash_ref = |node: u32| {
            let idx = node as usize;
            let base = ref_self_hash[idx];
            if height == 0 {
                base
            } else {
                let start = ref_tree.child_offsets[idx] as usize;
                let end = ref_tree.child_offsets[idx + 1] as usize;
                let mut h = fixed_identity_hasher();
                base.hash(&mut h);
                ref_child_keys[start..end].hash(&mut h);
                h.finish()
            }
        };
        let full_hash_obs = |node: u32| {
            let idx = node as usize;
            let base = obs_self_hash[idx];
            if height == 0 {
                base
            } else {
                let start = obs_tree.child_offsets[idx] as usize;
                let end = obs_tree.child_offsets[idx + 1] as usize;
                let mut h = fixed_identity_hasher();
                base.hash(&mut h);
                obs_child_keys[start..end].hash(&mut h);
                h.finish()
            }
        };

        let num_shards = if total >= 512 && rayon::current_num_threads() > 1 {
            64usize
        } else {
            1usize
        };
        let mut shards: Vec<Vec<(u64, u32)>> = if num_shards == 1 {
            vec![Vec::with_capacity(total)]
        } else {
            let per = (total / num_shards).saturating_add(16);
            (0..num_shards).map(|_| Vec::with_capacity(per)).collect()
        };
        if num_shards == 1 {
            let shard = &mut shards[0];
            for &node in r_nodes {
                shard.push((full_hash_ref(node), node));
            }
            for &node in o_nodes {
                shard.push((full_hash_obs(node), node | OBS_BIT));
            }
        } else {
            for &node in r_nodes {
                let h = full_hash_ref(node);
                shards[(h >> 58) as usize].push((h, node));
            }
            for &node in o_nodes {
                let h = full_hash_obs(node);
                shards[(h >> 58) as usize].push((h, node | OBS_BIT));
            }
        }

        let nodes_equal = |left_packed: u32, right_packed: u32| -> bool {
            let (left_obs, left_idx) = (
                (left_packed & OBS_BIT) != 0,
                (left_packed & IDX_MASK) as usize,
            );
            let (right_obs, right_idx) = (
                (right_packed & OBS_BIT) != 0,
                (right_packed & IDX_MASK) as usize,
            );
            let left_inst = if left_obs {
                &observed.instances[left_idx]
            } else {
                &reference.instances[left_idx]
            };
            let right_inst = if right_obs {
                &observed.instances[right_idx]
            } else {
                &reference.instances[right_idx]
            };
            if left_inst.name != right_inst.name || left_inst.class_name != right_inst.class_name {
                return false;
            }
            if height > 0 {
                let left_kids = if left_obs {
                    let s = obs_tree.child_offsets[left_idx] as usize;
                    let e = obs_tree.child_offsets[left_idx + 1] as usize;
                    &obs_child_keys[s..e]
                } else {
                    let s = ref_tree.child_offsets[left_idx] as usize;
                    let e = ref_tree.child_offsets[left_idx + 1] as usize;
                    &ref_child_keys[s..e]
                };
                let right_kids = if right_obs {
                    let s = obs_tree.child_offsets[right_idx] as usize;
                    let e = obs_tree.child_offsets[right_idx + 1] as usize;
                    &obs_child_keys[s..e]
                } else {
                    let s = ref_tree.child_offsets[right_idx] as usize;
                    let e = ref_tree.child_offsets[right_idx + 1] as usize;
                    &ref_child_keys[s..e]
                };
                if left_kids != right_kids {
                    return false;
                }
            }
            content.same((left_obs, left_idx), (right_obs, right_idx))
        };

        let intern_shard = |shard: &mut Vec<(u64, u32)>| -> usize {
            shard.sort_unstable_by_key(|&(h, _)| h);
            let mut local_next = 0usize;
            let mut reps: Vec<(u32, usize)> = Vec::new();
            let mut pos = 0usize;
            while pos < shard.len() {
                let h = shard[pos].0;
                let mut end = pos + 1;
                while end < shard.len() && shard[end].0 == h {
                    end += 1;
                }
                if end == pos + 1 {
                    shard[pos].0 = local_next as u64;
                    local_next += 1;
                } else {
                    reps.clear();
                    for item in &mut shard[pos..end] {
                        let packed = item.1;
                        let found = reps
                            .iter()
                            .find(|&&(rep, _)| nodes_equal(packed, rep))
                            .map(|&(_, id)| id);
                        let id = match found {
                            Some(id) => id,
                            None => {
                                let id = local_next;
                                local_next += 1;
                                reps.push((packed, id));
                                id
                            }
                        };
                        item.0 = id as u64;
                    }
                }
                pos = end;
            }
            local_next
        };

        let counts: Vec<usize> = if num_shards > 1 {
            shards.par_iter_mut().map(intern_shard).collect()
        } else {
            shards.iter_mut().map(intern_shard).collect()
        };

        for (shard, count) in shards.into_iter().zip(counts) {
            let base = next_id;
            next_id += count;
            for (local_id, packed) in shard {
                let id = base + local_id as usize;
                let idx = (packed & IDX_MASK) as usize;
                if (packed & OBS_BIT) != 0 {
                    obs_result[idx] = id;
                } else {
                    ref_result[idx] = id;
                }
            }
        }
    }

    ExactSubtreeKeys {
        keys: (ref_result, obs_result),
        ref_reflexive,
    }
}

// Intern exact content, not hashes used as identity. Children are an unordered multiset;
// references remain separate, stronger evidence in identity_score. A non-match here
// never excludes a candidate (float rounding or an actual edit may change its key).
#[cfg(test)]
fn identity_subtree_keys<'a>(
    document: &'a SettingsBytecode,
    keys: &mut AHashMap<IdentitySubtreeKey<'a>, usize>,
    mut required: Vec<bool>,
) -> Vec<usize> {
    let mut children = vec![Vec::new(); document.instances.len()];
    for (index, instance) in document.instances.iter().enumerate() {
        if let Some(parent) = instance.parent_index {
            children[parent].push(index);
        }
    }
    // Already-assigned instances cannot be candidates. Only hash unresolved
    // subtrees, including every descendant needed to distinguish their roots.
    let mut pending = required
        .iter()
        .enumerate()
        .filter_map(|(index, needed)| needed.then_some(index))
        .collect::<Vec<_>>();
    while let Some(index) = pending.pop() {
        for &child in &children[index] {
            if !required[child] {
                required[child] = true;
                pending.push(child);
            }
        }
    }
    let mut remaining = children.iter().map(Vec::len).collect::<Vec<_>>();
    let mut ready = remaining
        .iter()
        .enumerate()
        .filter_map(|(index, count)| (*count == 0 && required[index]).then_some(index))
        .collect::<Vec<_>>();
    let mut result = vec![0; document.instances.len()];
    while let Some(index) = ready.pop() {
        let instance = &document.instances[index];
        let mut child_keys = std::mem::take(&mut children[index]);
        for child in &mut child_keys {
            *child = result[*child];
        }
        child_keys.sort_unstable();
        let stable = |values: &'a Map<String, Value>, properties| {
            values
                .iter()
                .filter(|(name, value)| identity_value_is_stable(name, value, properties))
                .map(|(name, value)| (name.as_str(), value))
                .collect()
        };
        let key = IdentitySubtreeKey {
            name: &instance.name,
            class_name: &instance.class_name,
            properties: stable(&instance.properties, true),
            attributes: stable(&instance.attributes, false),
            children: child_keys,
        };
        let next = keys.len() + 1;
        let id = *keys.entry(key).or_insert(next);
        result[index] = id;
        if let Some(parent) = instance.parent_index.filter(|parent| required[*parent]) {
            remaining[parent] -= 1;
            if remaining[parent] == 0 {
                ready.push(parent);
            }
        }
    }
    result
}

#[derive(Clone, Copy)]
enum RowSource<'a> {
    Full(&'a [SettingsBytecodeInstance]),
    Hydrated(&'a AHashMap<usize, SettingsBytecodeInstance>),
}

impl<'a> RowSource<'a> {
    #[inline]
    fn get(self, index: usize) -> &'a SettingsBytecodeInstance {
        match self {
            Self::Full(instances) => &instances[index],
            Self::Hydrated(rows) => &rows[&index],
        }
    }
}

struct IdentityScoreContext<'a> {
    reference: RowSource<'a>,
    observed: RowSource<'a>,
    reference_graph: &'a ReferenceGraph,
    observed_graph: &'a ReferenceGraph,
    assigned_reference: &'a [Option<usize>],
    assigned_observed: &'a [Option<usize>],
    subtree_keys: Option<&'a (Vec<usize>, Vec<usize>)>,
}

fn identity_score(
    context: &IdentityScoreContext<'_>,
    reference_index: usize,
    observed_index: usize,
) -> Option<IdentityScore> {
    let reference_instance = context.reference.get(reference_index);
    let observed_instance = context.observed.get(observed_index);
    let reference_evidence = matching_reference_evidence(
        reference_index,
        observed_index,
        context.reference_graph,
        context.observed_graph,
        context.assigned_reference,
        context.assigned_observed,
    )?;
    let content_matches = holds_same_content_hint(
        reference_instance,
        observed_instance,
        !context.reference_graph.has_outgoing(reference_index),
        !context.observed_graph.has_outgoing(observed_index),
    );
    if reference_evidence == 0 && !content_matches {
        return None;
    }
    Some(IdentityScore {
        has_reference_evidence: reference_evidence != 0,
        reference_evidence,
        content_matches,
        subtree_matches: context.subtree_keys.is_some_and(|(reference, observed)| {
            reference[reference_index] != 0
                && reference[reference_index] == observed[observed_index]
        }),
    })
}

/// Whether two instances hold the same to the matching: what they hold
/// beside the references among it and what Studio keeps for itself.
fn holds_same_content(
    reference: &SettingsBytecodeInstance,
    observed: &SettingsBytecodeInstance,
) -> bool {
    holds_same_content_hint(reference, observed, false, false)
}

fn holds_same_content_hint(
    reference: &SettingsBytecodeInstance,
    observed: &SettingsBytecodeInstance,
    reference_no_refs: bool,
    observed_no_refs: bool,
) -> bool {
    reconciliation_identity_maps_equal_hint(
        &reference.properties,
        &observed.properties,
        true,
        reference_no_refs,
        observed_no_refs,
    ) && reconciliation_identity_maps_equal_hint(
        &reference.attributes,
        &observed.attributes,
        false,
        reference_no_refs,
        observed_no_refs,
    )
}

pub(crate) fn settings_topology_matches(
    reference: &SettingsBytecode,
    observed: &SettingsBytecode,
) -> bool {
    settings_topology_placed(reference, observed, Placed::default())
}

/// Whether each observed instance stands under the name, class and parent of
/// its counterpart (`Placed`).
fn settings_topology_placed(
    reference: &SettingsBytecode,
    observed: &SettingsBytecode,
    placed: Placed,
) -> bool {
    reference.instances.len() == observed.instances.len() + placed.len
        && (observed.instances.iter().enumerate()).all(|(index, observed)| {
            let reference = &reference.instances[placed.at(index)];
            reference.name == observed.name
                && reference.class_name == observed.class_name
                && reference.parent_index == observed.parent_index.map(|parent| placed.at(parent))
        })
}

pub(crate) fn persistent_identity(instance: &SettingsBytecodeInstance) -> Option<&str> {
    persistent_identity_of(&instance.properties)
}

/// The UniqueIds the values of `document` name.
pub(crate) fn persistent_identities(document: &SettingsBytecode) -> AHashSet<Box<str>> {
    (document.instances.iter())
        .filter_map(persistent_identity)
        .map(Box::from)
        .collect()
}

/// `persistent_identity` from an instance's properties alone.
pub(crate) fn persistent_identity_of(properties: &Map<String, Value>) -> Option<&str> {
    let value = properties.get("UniqueId")?.as_object()?;
    if value.get("_type")?.as_str()? != "UniqueId" {
        return None;
    }
    let id = value.get("value")?.as_str()?;
    persistent_identity_text(id)
}

pub(crate) fn persistent_identity_text(id: &str) -> Option<&str> {
    (id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()) && id.bytes().any(|b| b != b'0'))
        .then_some(id)
}

pub(crate) fn persistent_identity_index(
    document: &SettingsBytecode,
) -> AHashMap<&str, Option<usize>> {
    if document.instances.len() >= 8_192 && rayon::current_num_threads() > 1 {
        let chunks: Vec<Vec<(&str, usize)>> = document
            .instances
            .par_chunks(2_048)
            .enumerate()
            .map(|(chunk_idx, chunk)| {
                let base = chunk_idx * 2_048;
                let mut found = Vec::new();
                for (offset, instance) in chunk.iter().enumerate() {
                    if let Some(id) = persistent_identity(instance) {
                        found.push((id, base + offset));
                    }
                }
                found
            })
            .collect();
        let total: usize = chunks.iter().map(Vec::len).sum();
        if total == 0 {
            return AHashMap::new();
        }
        let mut result = AHashMap::with_capacity(total);
        for chunk in chunks {
            for (id, index) in chunk {
                result
                    .entry(id)
                    .and_modify(|value| *value = None)
                    .or_insert(Some(index));
            }
        }
        return result;
    }
    let mut result = AHashMap::new();
    for (index, instance) in document.instances.iter().enumerate() {
        if let Some(id) = persistent_identity(instance) {
            result
                .entry(id)
                .and_modify(|value| *value = None)
                .or_insert(Some(index));
        }
    }
    result
}

fn persistent_identities_follow_mapping(
    reference: &SettingsBytecode,
    observed: &SettingsBytecode,
    reference_position: impl Fn(usize) -> Option<usize>,
) -> bool {
    let reference_ids = persistent_identity_index(reference);
    if reference_ids.is_empty() {
        return true;
    }
    let observed_ids = persistent_identity_index(observed);
    observed_ids.iter().all(|(id, observed_index)| {
        let (Some(reference_index), Some(observed_index)) =
            (reference_ids.get(id).copied().flatten(), *observed_index)
        else {
            return true;
        };
        reference_position(observed_index) == Some(reference_index)
            || is_reconciliation_protected_workspace_camera(reference, reference_index)
                && is_reconciliation_protected_workspace_camera(observed, observed_index)
    })
}

/// Whether the id an observed instance arrives with is one a store gave it:
/// Studio's plugin hands the store id of an instance a push created or
/// matched back with a capture. A debug id is Studio's own and recycled
/// between sessions, and a bare number is the position an import numbers an
/// instance by; neither says which stored instance it is.
pub(crate) fn is_store_identity(id: &str) -> bool {
    !id.starts_with("debug:") && !id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Whether a mapping of observed positions onto reference positions keeps
/// every store identity the observed document arrives with on the reference
/// instance of that identity. A mapping by position or by path that moves
/// such an identity to another instance would hand it to whatever stands
/// where its instance was before a rename or a move.
fn store_identities_follow_mapping(
    reference: &SettingsBytecode,
    observed: &SettingsBytecode,
    reference_position: impl Fn(usize) -> Option<usize>,
) -> bool {
    let mut reference_ids = None;
    observed
        .instances
        .iter()
        .enumerate()
        .all(|(index, instance)| {
            let id = instance.settings_id.as_str();
            if !is_store_identity(id)
                || reference_position(index)
                    .is_some_and(|position| reference.instances[position].settings_id == id)
            {
                return true;
            }
            !reference_ids
                .get_or_insert_with(|| {
                    reference
                        .instances
                        .iter()
                        .map(|instance| instance.settings_id.as_str())
                        .collect::<AHashSet<_>>()
                })
                .contains(id)
        })
}

type IdentityGroupKey<'a> = (Option<usize>, &'a str, &'a str);

enum GroupIndices {
    One(usize),
    Many(Vec<usize>),
}

impl GroupIndices {
    #[inline]
    fn push(&mut self, index: usize) {
        match self {
            Self::One(first) => {
                let first = *first;
                *self = Self::Many(vec![first, index]);
            }
            Self::Many(indices) => indices.push(index),
        }
    }

    #[inline]
    fn as_slice(&self) -> &[usize] {
        match self {
            Self::One(index) => std::slice::from_ref(index),
            Self::Many(indices) => indices.as_slice(),
        }
    }

    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::One(_) => 1,
            Self::Many(indices) => indices.len(),
        }
    }
}

struct IdentityLookup<'a> {
    reference_by_id: AHashMap<&'a str, usize>,
    reference_by_unique_id: AHashMap<&'a str, Option<usize>>,
    observed_by_unique_id: AHashMap<&'a str, Option<usize>>,
    reference_ids_unique: bool,
}

struct ScoreInputs<'a, 'b> {
    reference_groups: &'b AHashMap<IdentityGroupKey<'a>, GroupIndices>,
    reference_graph: &'b ReferenceGraph,
    observed_graph: &'b ReferenceGraph,
    subtree_keys: Option<&'b ExactSubtreeKeys>,
    observed_tree: &'b DocTree,
    /// The matching stops at instances only what they hold tells apart.
    told_alone: bool,
    compact: Option<&'b CompactMatching<'b>>,
}

/// How a matching by order took an observed instance among its namesakes
/// under one parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ByOrder {
    /// Paired, where both copies hold as many of the namesakes.
    Paired,
    /// Paired, where one copy holds more of them.
    BesideMore,
    /// One of those more: it is no instance of the reference.
    More,
}

struct IdentityAssignment<'a> {
    reference: &'a SettingsBytecode,
    observed: &'a SettingsBytecode,
    /// The observed instances without a reference counterpart.
    assigned_fresh: AHashSet<usize>,
    assigned_reference: Vec<Option<usize>>,
    assigned_observed: Vec<Option<usize>>,
    remaining: usize,
    shape_keys: Option<(Vec<u64>, Vec<u64>)>,
    /// A matching that stops at what instances hold reached such a group.
    compares_values: bool,
    /// The observed instances such a matching took by their order among
    /// their namesakes under one parent, where it pairs them so.
    by_order: Option<Vec<(usize, ByOrder)>>,
    /// Ready unassigned observed indices for the frontier loop.
    active_ready: Vec<usize>,
    /// Newly unblocked children collected during a pass.
    newly_ready: Vec<usize>,
    /// Stalled ref-free groups with `key.0.is_some()` waiting for fallback.
    stalled_groups: Vec<(IdentityGroupKey<'a>, Vec<usize>)>,
}

/// Hash of an instance's subtree by names and classes only, so same-named
/// siblings that swapped places pair with the subtree they came from.
fn subtree_shape_keys(document: &SettingsBytecode) -> Vec<u64> {
    use std::hash::{Hash, Hasher};
    let count = document.instances.len();
    let mut counts = vec![0u32; count];
    for (index, instance) in document.instances.iter().enumerate() {
        if let Some(parent) = instance.parent_index
            && parent < index
        {
            counts[parent] += 1;
        }
    }
    let mut offsets = Vec::with_capacity(count + 1);
    let mut total = 0u32;
    for &c in &counts {
        offsets.push(total);
        total += c;
    }
    offsets.push(total);
    let mut children = vec![0u32; total as usize];
    counts.copy_from_slice(&offsets[..count]);
    for (index, instance) in document.instances.iter().enumerate() {
        if let Some(parent) = instance.parent_index
            && parent < index
        {
            let pos = counts[parent] as usize;
            children[pos] = index as u32;
            counts[parent] += 1;
        }
    }
    let mut keys = vec![0u64; count];
    let mut child_keys = Vec::new();
    for index in (0..count).rev() {
        let instance = &document.instances[index];
        let start = offsets[index] as usize;
        let end = offsets[index + 1] as usize;
        child_keys.clear();
        child_keys.extend(
            children[start..end]
                .iter()
                .map(|&child| keys[child as usize]),
        );
        child_keys.sort_unstable();
        let mut hasher = ahash::AHasher::default();
        instance.name.hash(&mut hasher);
        instance.class_name.hash(&mut hasher);
        child_keys.hash(&mut hasher);
        keys[index] = hasher.finish();
    }
    keys
}

enum NumberPointerStep {
    Key(String),
    Index(usize),
}

enum CompiledNumberAccess {
    Direct,
    Field(String),
    ArrayIndex(String, usize),
    Steps(Vec<NumberPointerStep>),
}

impl CompiledNumberAccess {
    fn from_steps(steps: &[NumberPointerStep]) -> Self {
        match steps {
            [] => Self::Direct,
            [NumberPointerStep::Key(k)] => Self::Field(k.clone()),
            [NumberPointerStep::Key(k), NumberPointerStep::Index(i)] => {
                Self::ArrayIndex(k.clone(), *i)
            }
            _ => Self::Steps(
                steps
                    .iter()
                    .map(|step| match step {
                        NumberPointerStep::Key(k) => NumberPointerStep::Key(k.clone()),
                        NumberPointerStep::Index(i) => NumberPointerStep::Index(*i),
                    })
                    .collect(),
            ),
        }
    }

    #[inline]
    fn read<'a>(&self, value: &'a Value) -> Option<&'a Value> {
        match self {
            Self::Direct => Some(value),
            Self::Field(key) => value.as_object()?.get(key),
            Self::ArrayIndex(key, index) => value.as_object()?.get(key)?.as_array()?.get(*index),
            Self::Steps(steps) => {
                let mut current = value;
                for step in steps {
                    current = match step {
                        NumberPointerStep::Key(key) => current.as_object()?.get(key)?,
                        NumberPointerStep::Index(index) => current.as_array()?.get(*index)?,
                    };
                }
                Some(current)
            }
        }
    }
}

struct IdentityNumberField {
    attribute: bool,
    property: String,
    #[allow(dead_code)]
    pointer: String,
    access: CompiledNumberAccess,
}

impl IdentityNumberField {
    #[inline]
    fn read(&self, instance: &SettingsBytecodeInstance) -> Option<f64> {
        let values = if self.attribute {
            &instance.attributes
        } else {
            &instance.properties
        };
        let value = values.get(&self.property)?;
        // Enum equality can use either name or number, so its number is not a safe filter.
        if !matches!(self.access, CompiledNumberAccess::Direct) && contains_identity_enum(value) {
            return None;
        }
        self.access
            .read(value)?
            .as_f64()
            .filter(|value| value.is_finite())
    }
}

fn contains_identity_enum(value: &Value) -> bool {
    match value {
        Value::Object(values) => values.iter().any(|(key, val)| {
            (key == "_type" && val.as_str() == Some("EnumItem"))
                || (matches!(val, Value::Object(_) | Value::Array(_))
                    && contains_identity_enum(val))
        }),
        Value::Array(values) => values.iter().any(|val| {
            matches!(val, Value::Object(_) | Value::Array(_)) && contains_identity_enum(val)
        }),
        _ => false,
    }
}

fn identity_number_pointers(
    value: &Value,
    pointer: &mut String,
    steps: &mut Vec<NumberPointerStep>,
    output: &mut Vec<(String, CompiledNumberAccess)>,
) {
    match value {
        Value::Number(_) => {
            output.push((pointer.clone(), CompiledNumberAccess::from_steps(steps)));
        }
        Value::Object(values) => {
            for (name, value) in values {
                let length = pointer.len();
                pointer.push('/');
                if name.contains('~') || name.contains('/') {
                    pointer.push_str(&name.replace('~', "~0").replace('/', "~1"));
                } else {
                    pointer.push_str(name);
                }
                steps.push(NumberPointerStep::Key(name.clone()));
                identity_number_pointers(value, pointer, steps, output);
                steps.pop();
                pointer.truncate(length);
            }
        }
        Value::Array(values) => {
            for (index, value) in values.iter().enumerate() {
                let length = pointer.len();
                write!(pointer, "/{index}").expect("writing to a String cannot fail");
                steps.push(NumberPointerStep::Index(index));
                identity_number_pointers(value, pointer, steps, output);
                steps.pop();
                pointer.truncate(length);
            }
        }
        _ => {}
    }
}

struct IdentityCandidateIndex {
    field: IdentityNumberField,
    values: Vec<(f64, usize)>,
    secondary: Option<(IdentityNumberField, Vec<f64>)>,
}

#[inline]
fn identity_number_radius(value: f64) -> f64 {
    let epsilon = 4.0 * f64::from(f32::EPSILON);
    ((epsilon + 4.0 * f64::EPSILON) / (1.0 - epsilon) * value.abs().max(1.0)).max(
        CFRAME_ROTATION_EPSILON
            .max(CFRAME_ROTATION_NOISE)
            .max(CFRAME_POSITION_NOISE)
            + 4.0 * f64::EPSILON,
    )
}

impl IdentityCandidateIndex {
    fn build(rows: RowSource<'_>, candidates: &[usize]) -> Option<Self> {
        if candidates.len() < 32 {
            return None;
        }
        let first = rows.get(candidates[0]);
        let mut fields = Vec::new();
        let mut pointer_buf = String::new();
        let mut steps_buf = Vec::new();
        for (attribute, properties) in [(false, &first.properties), (true, &first.attributes)] {
            for (property, value) in properties {
                if !identity_value_is_stable(property, value, !attribute)
                    || contains_identity_enum(value)
                {
                    continue;
                }
                let mut pointers = Vec::new();
                pointer_buf.clear();
                steps_buf.clear();
                identity_number_pointers(value, &mut pointer_buf, &mut steps_buf, &mut pointers);
                for (pointer, access) in pointers {
                    fields.push(IdentityNumberField {
                        attribute,
                        property: property.clone(),
                        pointer,
                        access,
                    });
                }
            }
        }
        if fields.is_empty() {
            return None;
        }

        let mut seen = AHashSet::with_capacity(candidates.len().min(256));
        let (chosen_primary, chosen_secondary) = if candidates.len() > 256 {
            let sample_len = 128usize;
            let step = candidates.len() / sample_len;
            let sample = (0..sample_len)
                .map(|i| candidates[i * step])
                .collect::<Vec<_>>();
            let mut best_idx = None;
            let mut best_distinct = 1usize;
            let mut second_idx = None;
            let mut second_distinct = 1usize;
            for (idx, field) in fields.iter().enumerate() {
                seen.clear();
                for &cand in &sample {
                    if let Some(v) = field.read(rows.get(cand)) {
                        seen.insert(v.to_bits());
                    }
                }
                let distinct = seen.len();
                if distinct > best_distinct {
                    second_distinct = best_distinct;
                    second_idx = best_idx;
                    best_distinct = distinct;
                    best_idx = Some(idx);
                } else if distinct > second_distinct {
                    second_distinct = distinct;
                    second_idx = Some(idx);
                }
                if best_distinct == sample_len && second_distinct >= sample_len / 2 {
                    break;
                }
            }
            (best_idx, second_idx)
        } else {
            (None, None)
        };

        let mut secondary_field: Option<IdentityNumberField> = None;
        let mut best = if let Some(primary_idx) = chosen_primary {
            let mut fields = fields.into_iter().map(Some).collect::<Vec<_>>();
            let field = fields[primary_idx].take().unwrap();
            secondary_field = chosen_secondary.and_then(|idx| fields[idx].take());
            let values: Vec<(f64, usize)> =
                if candidates.len() >= 2_048 && rayon::current_num_threads() > 1 {
                    candidates
                        .par_iter()
                        .filter_map(|&index| field.read(rows.get(index)).map(|v| (v, index)))
                        .collect()
                } else {
                    candidates
                        .iter()
                        .filter_map(|&index| field.read(rows.get(index)).map(|v| (v, index)))
                        .collect()
                };
            Some(Self {
                field,
                values,
                secondary: None,
            })
        } else {
            let mut best: Option<Self> = None;
            let mut best_distinct = 1usize;
            for field in fields {
                seen.clear();
                let mut values = Vec::with_capacity(candidates.len());
                for &index in candidates {
                    if let Some(value) = field.read(rows.get(index)) {
                        seen.insert(value.to_bits());
                        values.push((value, index));
                    }
                }
                let distinct = seen.len();
                if distinct > best_distinct {
                    best_distinct = distinct;
                    best = Some(Self {
                        field,
                        values,
                        secondary: None,
                    });
                    if best_distinct == candidates.len() {
                        break;
                    }
                }
            }
            best
        };

        if let Some(index) = best.as_mut() {
            if index.values.len() >= 4_096 && rayon::current_num_threads() > 1 {
                index
                    .values
                    .par_sort_unstable_by(|left, right| left.0.total_cmp(&right.0));
            } else {
                index
                    .values
                    .sort_unstable_by(|left, right| left.0.total_cmp(&right.0));
            }
            if let Some(sec_field) = secondary_field {
                let sec_values: Vec<f64> =
                    if index.values.len() >= 2_048 && rayon::current_num_threads() > 1 {
                        index
                            .values
                            .par_iter()
                            .map(|&(_, cand)| sec_field.read(rows.get(cand)).unwrap_or(f64::NAN))
                            .collect()
                    } else {
                        index
                            .values
                            .iter()
                            .map(|&(_, cand)| sec_field.read(rows.get(cand)).unwrap_or(f64::NAN))
                            .collect()
                    };
                index.secondary = Some((sec_field, sec_values));
            }
        }
        best
    }

    fn matching_range(
        &self,
        instance: &SettingsBytecodeInstance,
    ) -> Option<std::ops::Range<usize>> {
        let value = self.field.read(instance)?;
        let radius = identity_number_radius(value);
        let start = self
            .values
            .partition_point(|(candidate, _)| *candidate < value - radius);
        let end = self
            .values
            .partition_point(|(candidate, _)| *candidate <= value + radius);
        Some(start..end)
    }

    fn matching(&self, instance: &SettingsBytecodeInstance) -> Option<&[(f64, usize)]> {
        let range = self.matching_range(instance)?;
        Some(&self.values[range])
    }
}

#[cfg(test)]
fn identity_group_proposals(
    context: &IdentityScoreContext<'_>,
    observed_group: &[usize],
    candidates: &[usize],
) -> Vec<(usize, usize)> {
    identity_group_proposals_with_exact(context, observed_group, candidates, None)
}

/// References tell twins apart until one is given another of them for its
/// target, which would have the two change places. So where one of `proposals`
/// pairs twins that do not hold the same, a twin of the two that holds what
/// the one at its own place does goes with that one.
fn paired_in_place(
    mut proposals: Vec<(usize, usize)>,
    (observed, candidates): (&[usize], &[usize]),
    exact_subtree: Option<&ExactSubtreeKeys>,
    content: &impl SubtreeContent,
) -> Vec<(usize, usize)> {
    let same = |&(index, candidate): &(usize, usize)| match exact_subtree {
        Some(exact) => {
            exact.keys.0[candidate] != 0 && exact.keys.0[candidate] == exact.keys.1[index]
        }
        None => content.same((false, candidate), (true, index)),
    };
    let place = |rows: &[usize], row: usize| rows.iter().position(|other| *other == row);
    let in_place = (proposals.iter().filter(|pair| !same(pair)))
        .flat_map(|(index, candidate)| {
            [place(observed, *index), place(candidates, *candidate)]
                .map(|at| Some((*observed.get(at?)?, *candidates.get(at?)?)))
        })
        .flatten()
        .filter(same)
        .collect::<BTreeMap<_, _>>();
    if !in_place.is_empty() {
        let taken = in_place.values().copied().collect::<AHashSet<_>>();
        proposals.retain(|(index, candidate)| {
            !in_place.contains_key(index) && !taken.contains(candidate)
        });
        proposals.extend(in_place);
    }
    proposals
}

fn identity_group_proposals_with_exact(
    context: &IdentityScoreContext<'_>,
    observed_group: &[usize],
    candidates: &[usize],
    exact_subtree: Option<&ExactSubtreeKeys>,
) -> Vec<(usize, usize)> {
    let unreferenced = |index: usize| !context.observed_graph.has_edges(index);
    let (mut results, fallback) = if let Some(exact) = exact_subtree {
        exact_subtree_fast_proposals(
            context.reference_graph,
            context.observed_graph,
            context.assigned_observed,
            exact,
            observed_group,
            candidates,
        )
    } else {
        (
            vec![None; observed_group.len()],
            observed_group
                .iter()
                .enumerate()
                .map(|(pos, &idx)| (pos, idx))
                .collect(),
        )
    };
    if !fallback.is_empty() {
        let (representatives, multiplicities) = if let Some(exact) = exact_subtree {
            identity_candidate_representatives_exact(
                context.reference,
                context.reference_graph,
                exact,
                candidates,
            )
        } else {
            identity_candidate_representatives(
                context.reference,
                context.reference_graph,
                context
                    .subtree_keys
                    .map(|(reference, _)| reference.as_slice()),
                candidates,
            )
        };
        let content_index = if representatives.len() > 1
            && fallback.iter().any(|&(_, index)| unreferenced(index))
        {
            IdentityCandidateIndex::build(context.reference, &representatives)
        } else {
            None
        };
        for (pos, candidate) in score_fallback_entries(
            context,
            &representatives,
            &multiplicities,
            content_index.as_ref(),
            &fallback,
        ) {
            results[pos] = Some(candidate);
        }
    }
    observed_group
        .iter()
        .zip(results)
        .filter_map(|(&index, candidate)| candidate.map(|candidate| (index, candidate)))
        .collect()
}

impl<'a> IdentityAssignment<'a> {
    fn new(reference: &'a SettingsBytecode, observed: &'a SettingsBytecode) -> Self {
        Self {
            reference,
            observed,
            assigned_fresh: AHashSet::new(),
            assigned_reference: vec![None; observed.instances.len()],
            assigned_observed: vec![None; reference.instances.len()],
            remaining: observed.instances.len(),
            shape_keys: None,
            compares_values: false,
            by_order: None,
            active_ready: Vec::new(),
            newly_ready: Vec::new(),
            stalled_groups: Vec::new(),
        }
    }

    #[inline]
    fn is_assigned(&self, index: usize) -> bool {
        self.assigned_reference[index].is_some()
            || (!self.assigned_fresh.is_empty() && self.assigned_fresh.contains(&index))
    }

    #[inline]
    fn is_reference_used(&self, candidate: usize) -> bool {
        self.assigned_observed[candidate].is_some()
    }

    fn assign(&mut self, index: usize, candidate: usize) {
        self.assigned_reference[index] = Some(candidate);
        self.assigned_observed[candidate] = Some(index);
        self.remaining -= 1;
    }

    fn assign_and_unblock(&mut self, index: usize, candidate: usize, observed_tree: &DocTree) {
        self.assign(index, candidate);
        for &child in observed_tree.children(index) {
            let child = child as usize;
            if !self.is_assigned(child) {
                self.newly_ready.push(child);
            }
        }
    }

    fn assign_fresh(&mut self, index: usize) {
        self.assigned_fresh.insert(index);
        self.remaining -= 1;
    }

    fn assign_fresh_and_unblock(&mut self, index: usize, observed_tree: &DocTree) {
        self.assign_fresh(index);
        for &child in observed_tree.children(index) {
            let child = child as usize;
            if !self.is_assigned(child) {
                self.newly_ready.push(child);
            }
        }
    }

    fn init_frontier(&mut self) {
        self.active_ready.clear();
        self.newly_ready.clear();
        self.stalled_groups.clear();
        let count = self.observed.instances.len();
        for (index, instance) in self.observed.instances.iter().enumerate() {
            if self.is_assigned(index) {
                continue;
            }
            let parent_ready = match instance.parent_index {
                Some(parent) => parent < count && self.is_assigned(parent),
                None => true,
            };
            if parent_ready {
                self.active_ready.push(index);
            }
        }
    }

    fn flush_frontier(&mut self) {
        let assigned_ref = &self.assigned_reference;
        let assigned_fresh = &self.assigned_fresh;
        self.active_ready.retain(|&index| {
            assigned_ref[index].is_none()
                && (assigned_fresh.is_empty() || !assigned_fresh.contains(&index))
        });
        self.active_ready.append(&mut self.newly_ready);
    }

    fn active_groups(&self) -> Vec<(IdentityGroupKey<'a>, GroupIndices)> {
        let mut by_key: AHashMap<IdentityGroupKey<'a>, GroupIndices> =
            AHashMap::with_capacity((self.active_ready.len() / 2).clamp(16, 4_096));
        for &index in &self.active_ready {
            if self.is_assigned(index) {
                continue;
            }
            let instance = &self.observed.instances[index];
            let reference_parent = instance
                .parent_index
                .and_then(|parent| self.assigned_reference[parent]);
            let key = (
                reference_parent,
                instance.name.as_str(),
                instance.class_name.as_str(),
            );
            match by_key.entry(key) {
                std::collections::hash_map::Entry::Occupied(mut entry) => {
                    entry.get_mut().push(index);
                }
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(GroupIndices::One(index));
                }
            }
        }
        let mut groups: Vec<(IdentityGroupKey<'a>, GroupIndices)> = by_key.into_iter().collect();
        for (_, indices) in &mut groups {
            if let GroupIndices::Many(vec) = indices {
                vec.sort_unstable();
            }
        }
        groups.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        groups
    }

    fn run_exact(
        &mut self,
        lookup: &IdentityLookup<'a>,
        initial_camera_ref: Option<usize>,
        obs_unique_ids: Option<&[Option<Box<str>>]>,
    ) {
        let reference = self.reference;
        let observed = self.observed;
        let mut used_exact_ids = (!lookup.reference_ids_unique).then(|| {
            let mut set = AHashSet::new();
            if let Some(cam) = initial_camera_ref {
                set.insert(reference.instances[cam].settings_id.as_str());
            }
            set
        });
        for (index, instance) in observed.instances.iter().enumerate() {
            if self.is_assigned(index) {
                continue;
            }
            let persistent_id = match obs_unique_ids {
                Some(ids) => ids[index].as_deref(),
                None => persistent_identity(instance),
            };
            let persistent = persistent_id
                .filter(|id| lookup.observed_by_unique_id.get(id) == Some(&Some(index)))
                .and_then(|id| lookup.reference_by_unique_id.get(id).copied().flatten())
                .filter(|candidate| {
                    let held = &reference.instances[*candidate];
                    held.class_name == instance.class_name || held.name == instance.name
                });
            let Some(candidate) = persistent
                .or_else(|| {
                    (!instance.settings_id.starts_with("debug:"))
                        .then(|| {
                            lookup
                                .reference_by_id
                                .get(instance.settings_id.as_str())
                                .copied()
                        })
                        .flatten()
                })
                .filter(|candidate| {
                    !self.is_reference_used(*candidate)
                        && used_exact_ids.as_ref().is_none_or(|used| {
                            !used.contains(reference.instances[*candidate].settings_id.as_str())
                        })
                })
            else {
                continue;
            };
            if let Some(used) = &mut used_exact_ids {
                used.insert(reference.instances[candidate].settings_id.as_str());
            }
            self.assign(index, candidate);
        }
    }

    fn run_unique(&mut self, reference_groups: &AHashMap<IdentityGroupKey<'a>, GroupIndices>) {
        let observed = self.observed;
        let mut first_obs = AHashMap::with_capacity(observed.instances.len() / 4);
        let mut obs_unique = vec![true; observed.instances.len()];
        for (index, instance) in observed.instances.iter().enumerate() {
            let key = (
                instance.parent_index,
                instance.name.as_str(),
                instance.class_name.as_str(),
            );
            if let Some(prev) = first_obs.insert(key, index) {
                obs_unique[prev] = false;
                obs_unique[index] = false;
            }
        }
        drop(first_obs);
        // Resolve parent-before-child singleton groups in one pass. The scored
        // path makes the same decision, but builds a Vec for every unique child
        // and revisits the entire document at each depth after a reorder.
        for (index, instance) in observed.instances.iter().enumerate() {
            if self.is_assigned(index) || !obs_unique[index] {
                continue;
            }
            let parent = match instance.parent_index {
                Some(parent) => match self.assigned_reference.get(parent).copied().flatten() {
                    Some(parent) => Some(parent),
                    None => continue,
                },
                None => None,
            };
            let Some(GroupIndices::One(candidate)) = reference_groups.get(&(
                parent,
                instance.name.as_str(),
                instance.class_name.as_str(),
            )) else {
                continue;
            };
            if !self.is_reference_used(*candidate) {
                self.assign(index, *candidate);
            }
        }
    }

    fn run_scored(
        &mut self,
        inputs: &ScoreInputs<'a, '_>,
        unchanged_content_groups: &mut AHashMap<usize, (Vec<usize>, Vec<usize>)>,
    ) -> Result<bool> {
        let reference = self.reference;
        let observed = self.observed;
        let groups = self.active_groups();
        if groups.is_empty() {
            return Ok(false);
        }

        enum PreparedGroup {
            Empty,
            Singleton(usize),
            ToldAlone(Vec<usize>),
            Skipped,
            RefFree { slot: usize },
            RefBearing { candidates: Vec<usize> },
        }

        let mut prepared = Vec::with_capacity(groups.len());
        let mut ref_free_jobs: Vec<(usize, Vec<usize>)> = Vec::new();

        for (group_idx, (key, observed_group)) in groups.iter().enumerate() {
            let observed_slice = observed_group.as_slice();
            match inputs.reference_groups.get(key) {
                None => {
                    prepared.push(PreparedGroup::Empty);
                    continue;
                }
                Some(GroupIndices::One(candidate)) => {
                    if self.is_reference_used(*candidate) {
                        prepared.push(PreparedGroup::Empty);
                        continue;
                    }
                    if observed_slice.len() == 1 {
                        prepared.push(PreparedGroup::Singleton(*candidate));
                        continue;
                    }
                }
                Some(GroupIndices::Many(_)) => {}
            }
            let candidates = inputs
                .reference_groups
                .get(key)
                .map(GroupIndices::as_slice)
                .into_iter()
                .flatten()
                .copied()
                .filter(|candidate| !self.is_reference_used(*candidate))
                .collect::<Vec<_>>();
            if candidates.is_empty() {
                prepared.push(PreparedGroup::Empty);
                continue;
            }
            if observed_slice.len() == 1 && candidates.len() == 1 {
                prepared.push(PreparedGroup::Singleton(candidates[0]));
                continue;
            }
            if inputs.told_alone {
                prepared.push(PreparedGroup::ToldAlone(candidates));
                continue;
            }
            let group_index = observed_slice[0];
            if key.0.is_none()
                && unchanged_content_groups.get(&group_index).is_some_and(
                    |(previous_observed, previous_candidates)| {
                        previous_observed.as_slice() == observed_slice
                            && previous_candidates == &candidates
                    },
                )
            {
                prepared.push(PreparedGroup::Skipped);
                continue;
            }
            let ref_free = observed_slice
                .iter()
                .all(|&index| !inputs.observed_graph.has_edges(index))
                && candidates
                    .iter()
                    .all(|&index| !inputs.reference_graph.has_edges(index));
            if ref_free {
                let slot = ref_free_jobs.len();
                ref_free_jobs.push((group_idx, candidates));
                prepared.push(PreparedGroup::RefFree { slot });
            } else {
                prepared.push(PreparedGroup::RefBearing { candidates });
            }
        }

        let mut ref_free_results: Vec<Option<ScoredProposals>> =
            if let Some(compact) = inputs.compact {
                score_compact_ref_free_jobs(
                    &groups,
                    &ref_free_jobs,
                    inputs,
                    &self.assigned_reference,
                    &self.assigned_observed,
                    compact,
                )?
                .into_iter()
                .map(Some)
                .collect()
            } else {
                let score_context_shared = IdentityScoreContext {
                    reference: RowSource::Full(&reference.instances),
                    observed: RowSource::Full(&observed.instances),
                    reference_graph: inputs.reference_graph,
                    observed_graph: inputs.observed_graph,
                    assigned_reference: &self.assigned_reference,
                    assigned_observed: &self.assigned_observed,
                    subtree_keys: inputs.subtree_keys.map(|exact| &exact.keys),
                };
                let score_job = |&(group_idx, ref candidates): &(usize, Vec<usize>)| {
                    let group_started = Instant::now();
                    let proposals = identity_group_proposals_with_exact(
                        &score_context_shared,
                        groups[group_idx].1.as_slice(),
                        candidates,
                        inputs.subtree_keys,
                    );
                    (proposals, group_started.elapsed())
                };
                let results: Vec<ScoredProposals> =
                    if ref_free_jobs.len() >= 2 && rayon::current_num_threads() > 1 {
                        ref_free_jobs.par_iter().map(score_job).collect()
                    } else {
                        ref_free_jobs.iter().map(score_job).collect()
                    };
                results.into_iter().map(Some).collect()
            };
        let mut ref_free_candidates: Vec<Vec<usize>> =
            ref_free_jobs.into_iter().map(|(_, c)| c).collect();

        let mut ref_bearing_cache = inputs.compact.map(|compact| {
            let ref_bearing_groups: Vec<(usize, &[usize])> = prepared
                .iter()
                .enumerate()
                .filter_map(|(idx, item)| match item {
                    PreparedGroup::RefBearing { candidates } => Some((idx, candidates.as_slice())),
                    _ => None,
                })
                .collect();
            CompactRefBearingCache::plan(&groups, &ref_bearing_groups, inputs, compact)
        });

        let mut progressed = false;
        let mut stalled_indices: Vec<usize> = Vec::new();
        for (group_idx, ((key, observed_group), item)) in
            groups.into_iter().zip(prepared).enumerate()
        {
            match item {
                PreparedGroup::Empty => {
                    for &index in observed_group.as_slice() {
                        self.assign_fresh_and_unblock(index, inputs.observed_tree);
                    }
                    progressed = true;
                }
                PreparedGroup::Singleton(candidate) => {
                    self.assign_and_unblock(
                        observed_group.as_slice()[0],
                        candidate,
                        inputs.observed_tree,
                    );
                    progressed = true;
                }
                PreparedGroup::ToldAlone(candidates) => {
                    let Some(by_order) = &mut self.by_order else {
                        self.compares_values = true;
                        self.flush_frontier();
                        return Ok(progressed);
                    };
                    let observed_slice = observed_group.as_slice();
                    let how = if observed_slice.len() == candidates.len() {
                        ByOrder::Paired
                    } else {
                        ByOrder::BesideMore
                    };
                    by_order.extend(
                        observed_slice
                            .iter()
                            .skip(candidates.len())
                            .map(|index| (*index, ByOrder::More)),
                    );
                    let pairs = observed_slice
                        .iter()
                        .copied()
                        .zip(candidates)
                        .collect::<Vec<_>>();
                    by_order.extend(pairs.iter().map(|(index, _)| (*index, how)));
                    for (index, candidate) in pairs {
                        self.assign_and_unblock(index, candidate, inputs.observed_tree);
                    }
                    progressed = true;
                }
                PreparedGroup::Skipped => {}
                PreparedGroup::RefFree { slot } => {
                    let observed_count = observed_group.len();
                    let candidates = std::mem::take(&mut ref_free_candidates[slot]);
                    let (proposals, elapsed) = ref_free_results[slot].take().unwrap();
                    let assigned = self.apply_unique_proposals(proposals, inputs.observed_tree);
                    progressed |= assigned;
                    log_slow_identity_group(key, observed_count, candidates.len(), elapsed);
                    if !assigned {
                        let observed_vec = match observed_group {
                            GroupIndices::One(i) => vec![i],
                            GroupIndices::Many(v) => v,
                        };
                        if key.0.is_some() {
                            stalled_indices.extend_from_slice(&observed_vec);
                            self.stalled_groups.push((key, observed_vec));
                        } else {
                            let group_index = observed_vec[0];
                            unchanged_content_groups
                                .insert(group_index, (observed_vec, candidates));
                        }
                    }
                }
                PreparedGroup::RefBearing { candidates } => {
                    let group_started = Instant::now();
                    let observed_slice = observed_group.as_slice();
                    let observed_count = observed_slice.len();
                    let twins = (observed_slice, &candidates[..]);
                    let proposals = if let Some(compact) = inputs.compact {
                        let proposals = score_compact_single_group(
                            observed_slice,
                            &candidates,
                            inputs,
                            (&self.assigned_reference, &self.assigned_observed),
                            compact,
                            ref_bearing_cache.as_mut().map(|c| (c, group_idx)),
                        )?;
                        let content = CompactContent {
                            reference,
                            ref_meta: compact.ref_meta,
                            observed,
                            obs_meta: compact.obs_meta,
                        };
                        paired_in_place(proposals, twins, inputs.subtree_keys, &content)
                    } else {
                        let score_context = IdentityScoreContext {
                            reference: RowSource::Full(&reference.instances),
                            observed: RowSource::Full(&observed.instances),
                            reference_graph: inputs.reference_graph,
                            observed_graph: inputs.observed_graph,
                            assigned_reference: &self.assigned_reference,
                            assigned_observed: &self.assigned_observed,
                            subtree_keys: inputs.subtree_keys.map(|exact| &exact.keys),
                        };
                        let proposals = identity_group_proposals_with_exact(
                            &score_context,
                            observed_slice,
                            &candidates,
                            inputs.subtree_keys,
                        );
                        let content = DecodedContent {
                            reference,
                            ref_graph: inputs.reference_graph,
                            observed,
                            obs_graph: inputs.observed_graph,
                        };
                        paired_in_place(proposals, twins, inputs.subtree_keys, &content)
                    };
                    progressed |= self.apply_unique_proposals(proposals, inputs.observed_tree);
                    log_slow_identity_group(
                        key,
                        observed_count,
                        candidates.len(),
                        group_started.elapsed(),
                    );
                }
            }
        }
        if !stalled_indices.is_empty() {
            let mut stalled_mask = AHashSet::with_capacity(stalled_indices.len());
            stalled_mask.extend(stalled_indices);
            self.active_ready.retain(|idx| !stalled_mask.contains(idx));
        }
        self.flush_frontier();
        Ok(progressed)
    }

    fn apply_unique_proposals(
        &mut self,
        proposals: Vec<(usize, usize)>,
        observed_tree: &DocTree,
    ) -> bool {
        let mut proposal_counts = AHashMap::<usize, usize>::with_capacity(proposals.len());
        for &(_, candidate) in &proposals {
            *proposal_counts.entry(candidate).or_default() += 1;
        }
        let mut assigned = false;
        for (index, candidate) in proposals {
            if proposal_counts.get(&candidate) != Some(&1) || self.is_reference_used(candidate) {
                continue;
            }
            self.assign_and_unblock(index, candidate, observed_tree);
            assigned = true;
        }
        assigned
    }

    fn run_fallback(
        &mut self,
        reference_groups: &AHashMap<IdentityGroupKey<'a>, GroupIndices>,
        observed_tree: &DocTree,
    ) -> bool {
        let mut progressed = false;
        let shapes = self.shape_keys.take().unwrap_or_else(|| {
            rayon::join(
                || subtree_shape_keys(self.reference),
                || subtree_shape_keys(self.observed),
            )
        });
        let mut groups = self.active_groups();
        if !self.stalled_groups.is_empty() {
            for (key, indices) in self.stalled_groups.drain(..) {
                let group = if indices.len() == 1 {
                    GroupIndices::One(indices[0])
                } else {
                    GroupIndices::Many(indices)
                };
                groups.push((key, group));
            }
            groups.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        }
        for (key, observed_group) in groups {
            let mut candidates = reference_groups
                .get(&key)
                .map(GroupIndices::as_slice)
                .into_iter()
                .flatten()
                .copied()
                .filter(|candidate| !self.is_reference_used(*candidate))
                .collect::<Vec<_>>();
            // A child its own identity tells says which one holds it.
            if candidates.len() > 1 {
                for &index in observed_group.as_slice() {
                    let holder = observed_tree.children(index).iter().find_map(|child| {
                        let child = self.assigned_reference[*child as usize]?;
                        let holder = self.reference.instances[child].parent_index?;
                        let held = &self.reference.instances[holder];
                        let held = (
                            held.parent_index,
                            held.name.as_str(),
                            held.class_name.as_str(),
                        );
                        (held == key && !self.is_reference_used(holder)).then_some(holder)
                    });
                    if let Some(holder) = holder {
                        self.assign_and_unblock(index, holder, observed_tree);
                        progressed = true;
                    }
                }
                candidates.retain(|candidate| !self.is_reference_used(*candidate));
            }
            let mut taken = vec![false; candidates.len()];
            // Of twins that hold the same each goes with the one at its place:
            // what stands beside them may have changed in one alone.
            let open = (observed_group.as_slice().iter().copied())
                .filter(|index| !self.is_assigned(*index))
                .collect::<Vec<_>>();
            if open.len() == candidates.len() {
                for (position, (index, candidate)) in open.into_iter().zip(&candidates).enumerate()
                {
                    if shapes.1[index] == shapes.0[*candidate] {
                        taken[position] = true;
                        self.assign_and_unblock(index, *candidate, observed_tree);
                        progressed = true;
                    }
                }
            }
            let mut by_shape: AHashMap<u64, std::collections::VecDeque<usize>> =
                AHashMap::with_capacity(candidates.len());
            for (position, candidate) in candidates.iter().enumerate() {
                if taken[position] {
                    continue;
                }
                by_shape
                    .entry(shapes.0[*candidate])
                    .or_default()
                    .push_back(position);
            }
            let mut unpaired = Vec::new();
            for &index in observed_group.as_slice() {
                if self.is_assigned(index) {
                    continue;
                }
                match by_shape
                    .get_mut(&shapes.1[index])
                    .and_then(std::collections::VecDeque::pop_front)
                {
                    Some(position) => {
                        taken[position] = true;
                        self.assign_and_unblock(index, candidates[position], observed_tree);
                        progressed = true;
                    }
                    None => unpaired.push(index),
                }
            }
            let mut leftovers = candidates
                .iter()
                .zip(&taken)
                .filter(|(_, taken)| !**taken)
                .map(|(candidate, _)| *candidate);
            for index in unpaired {
                match leftovers.next() {
                    Some(candidate) => self.assign_and_unblock(index, candidate, observed_tree),
                    None => self.assign_fresh_and_unblock(index, observed_tree),
                }
                progressed = true;
            }
        }
        self.flush_frontier();
        self.shape_keys = Some(shapes);
        progressed
    }
}

pub(crate) fn align_settings_ids_to_reference(
    reference: &SettingsBytecode,
    observed: &mut SettingsBytecode,
) -> bool {
    // A store read back after it was aligned once: matching would leave
    // each instance where it stands.
    if identities_already_aligned(reference, observed, Placed::default())
        && settings_topology_matches(reference, observed)
    {
        return true;
    }
    // Where one copy holds one run of instances the other lacks, and its
    // place tells that run, the instances beside it stand where their
    // places say, as a push of the instances that differ aligns them. A
    // fresh destination holds its retained containers alone, which the
    // matching finds without indexing the rest (`match_settings_ids`).
    let run = (observed.instances.len() >= reference.instances.len() / 4)
        .then(|| {
            super::bytecode::property_edit::Moved::between_copies(
                &observed.instances,
                &reference.instances,
            )
        })
        .flatten()
        .flatten()
        .and_then(|moved| moved.run())
        .filter(|run| run_is_told(run.clone(), &reference.instances, &observed.instances));
    if let Some((run, of_reference)) = run
        && align_settings_ids_beside_run(reference, observed, run, !of_reference)
    {
        return true;
    }
    align_settings_ids_by_matching(reference, observed)
}

/// Whether the run of instances one copy of a store alone holds is the one
/// its place gives. Where the instance ahead of it is a namesake of its last,
/// the run could as well start earlier, and only a UniqueId both copies hold
/// for the instance ahead says it does not. An instance of the run under a
/// UniqueId the other copy holds was moved, not added. A UniqueId is one
/// `persistent_identity` reads.
pub(crate) fn run_is_told(
    (run, of_reference): (std::ops::Range<usize>, bool),
    reference: &[SettingsBytecodeInstance],
    observed: &[SettingsBytecodeInstance],
) -> bool {
    let (longer, shorter) = if of_reference {
        (reference, observed)
    } else {
        (observed, reference)
    };
    let of_run = longer[run.clone()]
        .iter()
        .filter_map(persistent_identity)
        .collect::<HashSet<_>>();
    if !of_run.is_empty()
        && shorter
            .iter()
            .filter_map(persistent_identity)
            .any(|held| of_run.contains(held))
    {
        return false;
    }
    let (Some(ahead), Some(last)) = (run.start.checked_sub(1), run.end.checked_sub(1)) else {
        return true;
    };
    if longer[ahead].name != longer[last].name
        || longer[ahead].class_name != longer[last].class_name
    {
        return true;
    }
    matches!(
        (
            persistent_identity(&longer[ahead]),
            shorter.get(ahead).and_then(persistent_identity)
        ),
        (Some(one), Some(other)) if one == other
    )
}

/// `align_settings_ids_to_reference` where it leaves every instance at its
/// place: the identities are aligned as they stand, or the observed instances
/// take the ids of the reference by position. `false` where it would match
/// the instances by what tells them apart, with `observed` as it was. The
/// conditions are those of `align_settings_ids_to_reference` and of the
/// start of `align_settings_ids_by_matching`.
pub(crate) fn align_settings_ids_by_place(
    reference: &SettingsBytecode,
    observed: &mut SettingsBytecode,
) -> bool {
    align_settings_ids_placed(reference, observed, Placed::default())
}

/// `align_settings_ids_by_place` with each observed instance taken for the
/// reference's at the place `placed` gives it.
fn align_settings_ids_placed(
    reference: &SettingsBytecode,
    observed: &mut SettingsBytecode,
    placed: Placed,
) -> bool {
    if !settings_topology_placed(reference, observed, placed) {
        return false;
    }
    if identities_already_aligned(reference, observed, placed) {
        return true;
    }
    let camera_positions_match =
        paired_views(reference, observed, None).is_none_or(|(held, seen)| held == placed.at(seen));
    if camera_positions_match && positional_identity_preserved(reference, observed, placed) {
        remap_positional_ids(reference, observed, placed);
        return true;
    }
    false
}

/// Takes the instances at `run` out of a document: the others stand as in
/// a document that never held them. `None`, with the document as it was,
/// where an instance beside the run stands under one of them.
fn take_run(
    document: &mut SettingsBytecode,
    run: &std::ops::Range<usize>,
) -> Option<Vec<SettingsBytecodeInstance>> {
    if run.end > document.instances.len()
        || document
            .instances
            .iter()
            .enumerate()
            .any(|(index, instance)| {
                !run.contains(&index)
                    && instance
                        .parent_index
                        .is_some_and(|parent| run.contains(&parent))
            })
    {
        return None;
    }
    let taken = document.instances.drain(run.clone()).collect();
    for instance in &mut document.instances {
        if let Some(parent) = instance.parent_index.as_mut()
            && *parent >= run.end
        {
            *parent -= run.len();
        }
    }
    Some(taken)
}

/// Puts the instances `take_run` took back where they stood.
fn put_run(
    document: &mut SettingsBytecode,
    run: &std::ops::Range<usize>,
    taken: Vec<SettingsBytecodeInstance>,
) {
    for instance in &mut document.instances {
        if let Some(parent) = instance.parent_index.as_mut()
            && *parent >= run.start
        {
            *parent += run.len();
        }
    }
    document.instances.splice(run.start..run.start, taken);
}

/// `align_settings_ids_by_place` for two copies of a store of which one
/// holds one run of instances the other lacks, every other instance standing
/// as its counterpart stands. The instances beside the run are aligned by
/// their places. An instance of a run `observed` holds has no counterpart:
/// it keeps its id, or takes a new one where the reference holds that id for
/// another instance, as the matching gives one. `false` where the instances
/// beside the run are not aligned by place, where the matching may pair them
/// otherwise by the viewport cameras, by their ids (`ids_paired_elsewhere`)
/// or by what twins hold (`twins_paired_otherwise`), or where more than one
/// instance of the run needs a new id; `observed` is then as it was.
pub(crate) fn align_settings_ids_beside_run(
    reference: &SettingsBytecode,
    observed: &mut SettingsBytecode,
    run: std::ops::Range<usize>,
    observed_holds_run: bool,
) -> bool {
    #[cfg(test)]
    let before = observed.clone();
    let aligned = aligned_beside_run(reference, observed, run, observed_holds_run);
    #[cfg(test)]
    if aligned {
        paired_as_the_matching_pairs(reference, before, observed);
    }
    aligned
}

fn aligned_beside_run(
    reference: &SettingsBytecode,
    observed: &mut SettingsBytecode,
    run: std::ops::Range<usize>,
    observed_holds_run: bool,
) -> bool {
    let placed = Placed {
        start: run.start,
        len: run.len(),
    };
    let (longer, shorter) = if observed_holds_run {
        (&*observed, reference)
    } else {
        (reference, &*observed)
    };
    if run.end > longer.instances.len()
        || shorter.instances.len() + run.len() != longer.instances.len()
        || paired_views(reference, observed, None)
            .is_some_and(|(held, seen)| placed.counterpart(seen, observed_holds_run) != Some(held))
        || ids_paired_elsewhere(reference, observed, placed, observed_holds_run)
        || twins_paired_otherwise(reference, observed, placed, observed_holds_run)
    {
        return false;
    }
    if !observed_holds_run {
        // An identity of the store's own that the other copy holds as well
        // is no instance this copy alone holds.
        let held = observed
            .instances
            .iter()
            .map(|instance| instance.settings_id.as_str())
            .collect::<AHashSet<_>>();
        return !reference.instances[run].iter().any(|instance| {
            !instance.settings_id.starts_with("debug:")
                && held.contains(instance.settings_id.as_str())
        }) && align_settings_ids_placed(reference, observed, placed);
    }
    let service = store_service(observed).map(str::to_string);
    // The id of an instance of the run that the reference holds for another
    // instance is renamed while every reference to it still says the old one.
    let renamed = {
        let reserved = reference
            .instances
            .iter()
            .map(|instance| instance.settings_id.as_str())
            .collect::<AHashSet<_>>();
        let mut colliding = run
            .clone()
            .filter(|index| reserved.contains(observed.instances[*index].settings_id.as_str()));
        let first = colliding.next();
        // Studio numbers its instances anew when it opens a place: only an
        // id of that kind is another instance's by chance.
        if colliding.next().is_some()
            || first
                .is_some_and(|index| !observed.instances[index].settings_id.starts_with("debug:"))
        {
            return false;
        }
        first.and_then(|index| {
            let own = observed.instances[index].settings_id.as_str();
            let fresh = ids_of_added(&reserved, settings_ids(observed), std::iter::once(own));
            Some((index, fresh.into_iter().next()?))
        })
    };
    let rename = |observed: &mut SettingsBytecode, index: usize, id: String| {
        let old = std::mem::replace(&mut observed.instances[index].settings_id, id.clone());
        let remap = HashMap::from([(old.clone(), id)]);
        for instance in &mut observed.instances {
            remap_record_reference_ids(&mut instance.properties, &remap, service.as_deref());
            remap_record_reference_ids(&mut instance.attributes, &remap, service.as_deref());
        }
        old
    };
    let renamed = renamed.map(|(index, fresh)| (index, rename(observed, index, fresh)));
    let Some(mut taken) = take_run(observed, &run) else {
        if let Some((index, old)) = renamed {
            rename(observed, index, old);
        }
        return false;
    };
    let before = observed
        .instances
        .iter()
        .map(|instance| instance.settings_id.clone())
        .collect::<Vec<_>>();
    let aligned = align_settings_ids_by_place(reference, observed);
    if aligned {
        let remap = before
            .into_iter()
            .zip(&observed.instances)
            .filter(|(before, instance)| *before != instance.settings_id)
            .map(|(before, instance)| (before, instance.settings_id.clone()))
            .collect::<HashMap<_, _>>();
        if !remap.is_empty() {
            for instance in &mut taken {
                remap_record_reference_ids(&mut instance.properties, &remap, service.as_deref());
                remap_record_reference_ids(&mut instance.attributes, &remap, service.as_deref());
            }
        }
    }
    put_run(observed, &run, taken);
    if !aligned && let Some((index, old)) = renamed {
        rename(observed, index, old);
    }
    aligned
}

/// The most comparisons of what twins hold the alignment beside a run makes;
/// past that it leaves the copies to the matching.
const TWINS_WEIGHED: usize = 1 << 16;

/// Whether the matching pairs an instance beside the run by its id with
/// another than its counterpart: it takes every id the reference holds that
/// is not Studio's own (`IdentityAssignment::run_exact`), a bare number too.
fn ids_paired_elsewhere(
    reference: &SettingsBytecode,
    observed: &SettingsBytecode,
    placed: Placed,
    observed_holds_run: bool,
) -> bool {
    let mut held = None;
    (observed.instances.iter().enumerate()).any(|(index, instance)| {
        let id = instance.settings_id.as_str();
        !id.starts_with("debug:")
            && placed
                .counterpart(index, observed_holds_run)
                .is_some_and(|at| reference.instances[at].settings_id != id)
            && held
                .get_or_insert_with(|| {
                    (reference.instances.iter())
                        .map(|instance| instance.settings_id.as_str())
                        .collect::<AHashSet<_>>()
                })
                .contains(id)
    })
}

/// Whether the matching (`match_settings_ids`) may pair some twins,
/// namesakes under one parent, otherwise than the places of `placed` do
/// (the run the observed copy's with `observed_holds_run`): an alignment by
/// those places stands for the matching only where this is false. The
/// matching pairs the viewport cameras and the instances an id or a
/// UniqueId tells first, at their places where `align_settings_ids_beside_run`
/// goes on. Twins the run leaves as they stood, down to their descendants,
/// it takes for their counterparts whatever else holds the same, once each
/// instance beside the run holds the references its counterpart does at
/// their places, as `positional_identity_preserved` requires before the
/// alignment by places goes on; that check refuses namesakes beside the run
/// that changed, and so does this one. That check leaves out what the
/// viewport cameras name, which the matching weighs, so cameras that name
/// otherwise than the places do leave the copies to the matching. Of a group
/// the run touches, with a twin or under one, it pairs a twin that holds
/// what its counterpart holds, and no other twin of the other copy does, in
/// its first round, where the twin holds and receives the references its
/// counterpart does at their places; twins that hold what none of those
/// holds, and hold and receive no reference, it leaves to `run_fallback`,
/// which pairs them by their shapes in their order. A twin left unread says
/// nothing of what it holds, so a group the run touches with one is left to
/// the matching.
fn twins_paired_otherwise(
    reference: &SettingsBytecode,
    observed: &SettingsBytecode,
    placed: Placed,
    observed_holds_run: bool,
) -> bool {
    let (longer, shorter) = if observed_holds_run {
        (observed, reference)
    } else {
        (reference, observed)
    };
    fn key(
        instance: &SettingsBytecodeInstance,
        parent: Option<usize>,
    ) -> (Option<usize>, &str, &str) {
        (parent, instance.name.as_str(), instance.class_name.as_str())
    }
    let mut counts = AHashMap::with_capacity(longer.instances.len());
    for instance in &longer.instances {
        *counts
            .entry(key(instance, instance.parent_index))
            .or_insert(0_usize) += 1;
    }
    let mut groups = AHashMap::<_, (Vec<usize>, Vec<usize>)>::new();
    for (index, instance) in longer.instances.iter().enumerate() {
        let key = key(instance, instance.parent_index);
        if counts[&key] > 1 && (instance.parent_index).is_none_or(|parent| !placed.passes(parent)) {
            groups.entry(key).or_default().0.push(index);
        }
    }
    if groups.is_empty() {
        return false;
    }
    for (index, instance) in shorter.instances.iter().enumerate() {
        let parent = instance.parent_index.map(|parent| placed.at(parent));
        if let Some((_, twins)) = groups.get_mut(&key(instance, parent)) {
            twins.push(index);
        }
    }
    let twins = Twins::new(reference, observed, placed, observed_holds_run);
    !twins.cameras_name_alike()
        || groups.into_values().any(|(longer_twins, shorter_twins)| {
            let (observed_twins, reference_twins) = if observed_holds_run {
                (longer_twins, shorter_twins)
            } else {
                (shorter_twins, longer_twins)
            };
            twins.paired_otherwise(observed_twins, reference_twins)
        })
}

/// The copies `twins_paired_otherwise` weighs, with what it reads of them
/// once a group of twins asks for it, each of the reference and then of the
/// observed copy.
struct Twins<'a> {
    reference: &'a SettingsBytecode,
    observed: &'a SettingsBytecode,
    placed: Placed,
    observed_holds_run: bool,
    cameras: Option<(usize, usize)>,
    /// The instances beside the run that hold one of its instances, at any
    /// depth, in the copy that holds it.
    run_holders: AHashSet<usize>,
    /// The comparisons of what twins hold made so far (`TWINS_WEIGHED`).
    weighed: std::cell::Cell<usize>,
    unique_ids: std::cell::OnceCell<[AHashMap<&'a str, Option<usize>>; 2]>,
    graphs: std::cell::OnceCell<[ReferenceGraph; 2]>,
    shapes: std::cell::OnceCell<[Vec<u64>; 2]>,
    children: std::cell::OnceCell<Vec<Vec<usize>>>,
}

impl<'a> Twins<'a> {
    fn new(
        reference: &'a SettingsBytecode,
        observed: &'a SettingsBytecode,
        placed: Placed,
        observed_holds_run: bool,
    ) -> Self {
        let longer = if observed_holds_run {
            observed
        } else {
            reference
        };
        let mut run_holders = AHashSet::new();
        for index in placed.start..placed.start + placed.len {
            let mut parent = longer.instances[index].parent_index;
            while let Some(at) = parent.filter(|at| !placed.passes(*at)) {
                if !run_holders.insert(at) {
                    break;
                }
                parent = (longer.instances.get(at)).and_then(|holder| holder.parent_index);
            }
        }
        Twins {
            reference,
            observed,
            placed,
            observed_holds_run,
            cameras: paired_views(reference, observed, None),
            run_holders,
            weighed: std::cell::Cell::new(0),
            unique_ids: std::cell::OnceCell::new(),
            graphs: std::cell::OnceCell::new(),
            shapes: std::cell::OnceCell::new(),
            children: std::cell::OnceCell::new(),
        }
    }

    fn counterpart(&self, index: usize) -> Option<usize> {
        self.placed.counterpart(index, self.observed_holds_run)
    }

    /// The observed instance a reference instance stands for.
    fn observed_of(&self, index: usize) -> Option<usize> {
        if self.observed_holds_run {
            Some(self.placed.at(index))
        } else if self.placed.passes(index) {
            None
        } else if index < self.placed.start {
            Some(index)
        } else {
            Some(index - self.placed.len)
        }
    }

    /// Whether the matching pairs an observed twin with its counterpart
    /// before the others: the viewport camera, and one whose id, or whose
    /// UniqueId each copy holds once, its counterpart holds as well.
    fn paired_first(&self, index: usize) -> bool {
        let Some(at) = self.counterpart(index) else {
            return false;
        };
        let (held, other) = (
            &self.observed.instances[index],
            &self.reference.instances[at],
        );
        if self.cameras == Some((at, index))
            || !held.settings_id.starts_with("debug:") && held.settings_id == other.settings_id
        {
            return true;
        }
        let (Some(id), Some(other_id)) = (persistent_identity(held), persistent_identity(other))
        else {
            return false;
        };
        let [of_reference, of_observed] = self.unique_ids.get_or_init(|| {
            [
                persistent_identity_index(self.reference),
                persistent_identity_index(self.observed),
            ]
        });
        id == other_id
            && of_reference.get(id) == Some(&Some(at))
            && of_observed.get(id) == Some(&Some(index))
    }

    /// Whether the matching may pair a group of twins otherwise than their
    /// places, the observed ones and the reference's each in their order.
    fn paired_otherwise(
        &self,
        mut observed_twins: Vec<usize>,
        mut reference_twins: Vec<usize>,
    ) -> bool {
        let mut taken = Vec::new();
        observed_twins.retain(|index| {
            let first = self.paired_first(*index);
            if first {
                taken.extend(self.counterpart(*index));
            }
            !first
        });
        if observed_twins.is_empty() {
            return false;
        }
        let mut taken = taken.into_iter().peekable();
        reference_twins.retain(|index| taken.next_if_eq(index).is_none());
        let longer_twins = if self.observed_holds_run {
            &observed_twins
        } else {
            &reference_twins
        };
        let touched = (observed_twins.iter()).any(|index| self.counterpart(*index).is_none())
            || !self.observed_holds_run
                && (reference_twins.iter()).any(|index| self.placed.passes(*index))
            || (longer_twins.iter()).any(|index| self.run_holders.contains(index));
        if !touched {
            return !(observed_twins.iter()).all(|index| self.unchanged(*index));
        }
        let stands_in = |document: &SettingsBytecode, index: &usize| {
            crate::settings::held::stands_unchanged(&document.instances[*index].properties)
        };
        if (observed_twins.iter()).any(|index| stands_in(self.observed, index))
            || (reference_twins.iter()).any(|index| stands_in(self.reference, index))
        {
            return true;
        }
        let beside = (reference_twins.iter())
            .filter(|index| self.observed_of(**index).is_some())
            .count();
        if beside > 1
            && (observed_twins.iter())
                .any(|index| self.counterpart(*index).is_some() && !self.unchanged(*index))
        {
            return true;
        }
        self.told_otherwise(&observed_twins, &reference_twins)
    }

    fn graphs(&self) -> &[ReferenceGraph; 2] {
        self.graphs.get_or_init(|| {
            let (reference, observed) = rayon::join(
                || build_reference_graph(self.reference),
                || build_reference_graph(self.observed),
            );
            [reference, observed]
        })
    }

    /// Whether an observed twin holds a reference or another instance names
    /// it by its id: either weighs in the matching
    /// (`matching_reference_evidence`).
    fn named(&self, index: usize) -> bool {
        let [_, observed] = self.graphs();
        observed.has_edges(index)
    }

    /// Whether an observed twin holds and receives the references its
    /// counterpart `at` does, at their places: whatever the matching paired
    /// at their places before, it then weighs that counterpart for the twin
    /// (`matching_reference_evidence`). A reference from an instance of the
    /// run weighs nothing there; one to an instance of the run may.
    fn named_alike(&self, index: usize, at: usize) -> bool {
        let [reference, observed] = self.graphs();
        self.name_alike(reference.outgoing(at), observed.outgoing(index))
            && observed.incoming(index).iter().all(|edge| {
                self.counterpart(edge.source).is_none_or(|source| {
                    reference
                        .incoming(at)
                        .iter()
                        .any(|other| other.source == source && other.slot == edge.slot)
                })
            })
            && reference.incoming(at).iter().all(|edge| {
                self.observed_of(edge.source).is_none_or(|source| {
                    observed
                        .incoming(index)
                        .iter()
                        .any(|other| other.source == source && other.slot == edge.slot)
                })
            })
    }

    /// Whether the references of a reference instance, `held`, and of an
    /// observed one, `edges`, name slot for slot instances that stand at
    /// each other's places, or the same beyond the copies.
    fn name_alike(&self, held: &[ReferenceEdge], edges: &[ReferenceEdge]) -> bool {
        edges.len() == held.len()
            && edges.iter().all(|edge| {
                let other = held.iter().find(|other| other.slot == edge.slot);
                other.is_some_and(|other| match (&other.target, &edge.target) {
                    (ReferenceTarget::Internal(other), ReferenceTarget::Internal(target)) => {
                        self.counterpart(*target) == Some(*other)
                    }
                    (ReferenceTarget::External(other), ReferenceTarget::External(value)) => {
                        reconciliation_values_equal(other, value, false)
                    }
                    _ => false,
                })
            })
    }

    /// Whether the viewport cameras name what stands at each other's places
    /// (`name_alike`): the matching pairs them first and weighs what they
    /// name for the instances they name (`matching_reference_evidence`),
    /// which the comparison by places leaves out
    /// (`positional_values_equivalent`).
    fn cameras_name_alike(&self) -> bool {
        let Some((reference_camera, observed_camera)) = self.cameras else {
            return true;
        };
        let named = |document: &SettingsBytecode, camera: usize| {
            let camera = &document.instances[camera];
            let mut ids = AHashSet::new();
            collect_text_reference_ids(&camera.properties, &mut ids);
            collect_text_reference_ids(&camera.attributes, &mut ids);
            let by_id = if ids.is_empty() {
                AHashMap::new()
            } else {
                (document.instances.iter().enumerate())
                    .filter(|(_, instance)| ids.contains(&instance.settings_id))
                    .map(|(index, instance)| (instance.settings_id.as_str(), index))
                    .collect()
            };
            let mut edges = Vec::new();
            collect_map_references(&camera.properties, "properties", &by_id, &mut edges);
            collect_map_references(&camera.attributes, "attributes", &by_id, &mut edges);
            edges
        };
        let held = named(self.reference, reference_camera);
        self.name_alike(&held, &named(self.observed, observed_camera))
    }

    /// Whether an observed twin and each of its descendants beside the run
    /// hold, value for value, what the matching keys their counterparts by
    /// (`identity_subtree_keys`). An instance that stands for its
    /// counterpart unread holds what that one holds.
    fn unchanged(&self, index: usize) -> bool {
        let children = self.children.get_or_init(|| {
            let mut children = vec![Vec::new(); self.observed.instances.len()];
            for (index, instance) in self.observed.instances.iter().enumerate() {
                if let Some(children) = instance.parent_index.and_then(|at| children.get_mut(at)) {
                    children.push(index);
                }
            }
            children
        });
        let mut pending = vec![index];
        let mut seen = 0;
        while let Some(index) = pending.pop() {
            seen += 1;
            if seen > children.len() {
                return false;
            }
            let Some(at) = self.counterpart(index) else {
                continue;
            };
            if !holds_exactly(
                &self.reference.instances[at],
                &self.observed.instances[index],
            ) {
                return false;
            }
            pending.extend(&children[index]);
        }
        true
    }

    /// Whether the matching may pair a group of twins otherwise where each
    /// observed twin holds what its counterpart holds and no other twin of
    /// the reference does, which pairs it first, or what none of them does
    /// and no reference names, which leaves it to `run_fallback`.
    fn told_otherwise(&self, observed_twins: &[usize], reference_twins: &[usize]) -> bool {
        let content_index = IdentityCandidateIndex::build(
            RowSource::Full(&self.reference.instances),
            reference_twins,
        );
        let narrowed = (observed_twins.iter())
            .map(|index| {
                (content_index.as_ref())
                    .and_then(|lookup| lookup.matching(&self.observed.instances[*index]))
            })
            .collect::<Vec<_>>();
        let count_of = |narrowed: Option<&[_]>| narrowed.map_or(reference_twins.len(), <[_]>::len);
        let weighed: usize = narrowed.iter().map(|each| count_of(*each)).sum();
        self.weighed.set(self.weighed.get() + weighed);
        if self.weighed.get() > TWINS_WEIGHED {
            return true;
        }
        let mut told = AHashSet::new();
        let mut untold = Vec::new();
        for (&index, narrowed) in observed_twins.iter().zip(narrowed) {
            let instance = &self.observed.instances[index];
            let at = self.counterpart(index);
            let count = count_of(narrowed);
            let mut holds_counterpart = false;
            for offset in 0..count {
                let candidate =
                    narrowed.map_or_else(|| reference_twins[offset], |values| values[offset].1);
                if holds_same_content(&self.reference.instances[candidate], instance) {
                    if Some(candidate) != at {
                        return true;
                    }
                    holds_counterpart = true;
                }
            }
            match at {
                Some(at) if holds_counterpart => {
                    if !self.named_alike(index, at) {
                        return true;
                    }
                    told.insert(at);
                }
                _ if self.named(index) => return true,
                _ => untold.push(index),
            }
        }
        if untold.is_empty() {
            return false;
        }
        let left = (reference_twins.iter())
            .copied()
            .filter(|index| !told.contains(index))
            .collect::<Vec<_>>();
        self.left_otherwise(&untold, &left)
    }

    /// Whether `run_fallback` pairs the observed twins `untold` otherwise
    /// than their places among the reference twins `left`: by their shapes,
    /// each in their order, and the rest in order.
    fn left_otherwise(&self, untold: &[usize], left: &[usize]) -> bool {
        let [reference_shapes, observed_shapes] = self.shapes.get_or_init(|| {
            let (reference, observed) = rayon::join(
                || subtree_shape_keys(self.reference),
                || subtree_shape_keys(self.observed),
            );
            [reference, observed]
        });
        let mut by_shape = AHashMap::<u64, VecDeque<usize>>::new();
        for (position, candidate) in left.iter().enumerate() {
            (by_shape.entry(reference_shapes[*candidate]))
                .or_default()
                .push_back(position);
        }
        let mut taken = vec![false; left.len()];
        let mut unpaired = Vec::new();
        for &index in untold {
            match (by_shape.get_mut(&observed_shapes[index])).and_then(VecDeque::pop_front) {
                Some(position) => {
                    taken[position] = true;
                    if self.counterpart(index) != Some(left[position]) {
                        return true;
                    }
                }
                None => unpaired.push(index),
            }
        }
        let mut leftovers = (left.iter().zip(&taken))
            .filter(|(_, taken)| !**taken)
            .map(|(candidate, _)| *candidate);
        (unpaired.into_iter()).any(|index| leftovers.next() != self.counterpart(index))
    }
}

/// Whether two instances hold, exactly, the values the matching keys an
/// instance by (`identity_subtree_keys`). One that stands for its
/// counterpart unread holds what that one holds.
pub(crate) fn holds_exactly(
    reference: &SettingsBytecodeInstance,
    observed: &SettingsBytecodeInstance,
) -> bool {
    fn stable(
        values: &Map<String, Value>,
        properties: bool,
    ) -> impl Iterator<Item = (&String, &Value)> {
        (values.iter())
            .filter(move |(name, value)| identity_value_is_stable(name, value, properties))
    }
    crate::settings::held::stands_unchanged(&reference.properties)
        || crate::settings::held::stands_unchanged(&observed.properties)
        || stable(&reference.properties, true).eq(stable(&observed.properties, true))
            && stable(&reference.attributes, false).eq(stable(&observed.attributes, false))
}

/// Panics where the matching pairs an observed instance with another
/// reference instance than an alignment beside a run did: that alignment
/// stands for the matching. Copies with instances left unread are the
/// matching's only once those are read, so they are not weighed here.
#[cfg(test)]
fn paired_as_the_matching_pairs(
    reference: &SettingsBytecode,
    matched: SettingsBytecode,
    aligned: &SettingsBytecode,
) {
    if holds_unread_instances(reference) || holds_unread_instances(&matched) {
        return;
    }
    paired_as_the_whole_matching_pairs(reference, matched, reference, aligned);
}

/// Panics where the matching of two whole copies, `whole_reference` and
/// `whole_observed`, pairs an observed instance with another reference
/// instance than an alignment beside a run of the same copies read in part,
/// `reference` and `aligned`, did. Each instance stands at the same place in
/// a copy read whole and in part.
#[cfg(test)]
pub(crate) fn paired_as_the_whole_matching_pairs(
    whole_reference: &SettingsBytecode,
    mut whole_observed: SettingsBytecode,
    reference: &SettingsBytecode,
    aligned: &SettingsBytecode,
) {
    assert!(
        align_settings_ids_by_matching(whole_reference, &mut whole_observed),
        "the matching aligns no ids"
    );
    let pairs = |reference: &SettingsBytecode, document: &SettingsBytecode| {
        let ids = (reference.instances.iter().enumerate())
            .map(|(index, instance)| (instance.settings_id.as_str(), index))
            .collect::<AHashMap<_, _>>();
        (document.instances.iter())
            .map(|instance| ids.get(instance.settings_id.as_str()).copied())
            .collect::<Vec<_>>()
    };
    let (by_run, by_matching) = (
        pairs(reference, aligned),
        pairs(whole_reference, &whole_observed),
    );
    let count = by_run.len().max(by_matching.len());
    if let Some(index) = (0..count).find(|index| by_run.get(*index) != by_matching.get(*index)) {
        let instance = (whole_observed.instances.get(index))
            .map(|instance| (instance.class_name.as_str(), instance.name.as_str()));
        panic!(
            "beside a run {instance:?} ({index}) takes {:?}, in the matching {:?}",
            by_run.get(index),
            by_matching.get(index)
        );
    }
}

fn align_settings_ids_by_matching(
    reference: &SettingsBytecode,
    observed: &mut SettingsBytecode,
) -> bool {
    let camera_positions_match =
        paired_views(reference, observed, None).is_none_or(|(held, seen)| held == seen);
    let positional_topology_matches =
        camera_positions_match && settings_topology_matches(reference, observed);
    if positional_topology_matches
        && positional_identity_preserved(reference, observed, Placed::default())
    {
        remap_positional_ids(reference, observed, Placed::default());
        return true;
    }
    let Some((ids, ..)) = match_settings_ids(reference, observed, false, false) else {
        return false;
    };
    take_settings_ids(observed, ids);
    true
}

/// The id `align_settings_ids_to_reference` gives each observed instance of
/// a store whose instances stand at other places than the reference's, and
/// the reference instance it takes each for, where an id, a UniqueId or the
/// place under its parent tells every one of them by itself. `None` where
/// the alignment compares what two instances hold: that takes the whole
/// documents. Nothing an instance holds but its UniqueId, and the camera a
/// root names, is read here.
pub(crate) fn settings_ids_told_alone(
    reference: &SettingsBytecode,
    observed: &SettingsBytecode,
) -> Option<(Vec<String>, Vec<Option<usize>>)> {
    match_settings_ids(reference, observed, true, false).map(|(ids, places, _)| (ids, places))
}

pub(crate) fn settings_ids_told_alone_with_unique_ids(
    reference: &SettingsBytecode,
    observed: &SettingsBytecode,
    ref_unique_ids: &[Option<Box<str>>],
    obs_unique_ids: &[Option<Box<str>>],
) -> Option<(Vec<String>, Vec<Option<usize>>)> {
    match_settings_ids_inner(
        reference,
        observed,
        true,
        false,
        None,
        Some((ref_unique_ids, obs_unique_ids)),
    )
    .expect("in-memory identity matching cannot fail")
    .map(|(ids, places, _)| (ids, places))
}

/// `settings_ids_told_alone` where namesakes under one parent that nothing
/// else tells apart are paired by their order, and with it the observed
/// instances taken so. Such a pair is one instance only where both hold the
/// same, which is the caller's to see.
#[allow(clippy::type_complexity)]
pub(crate) fn settings_ids_told_in_order(
    reference: &SettingsBytecode,
    observed: &SettingsBytecode,
) -> Option<(Vec<String>, Vec<Option<usize>>, Vec<(usize, ByOrder)>)> {
    match_settings_ids(reference, observed, true, true)
}

/// Gives the observed instances the ids a matching assigned them, in every
/// reference among them as well.
pub(crate) fn take_settings_ids(observed: &mut SettingsBytecode, ids: Vec<String>) {
    let phase = Instant::now();
    let any_changed = observed
        .instances
        .iter()
        .zip(&ids)
        .any(|(instance, id)| instance.settings_id != *id);
    if !any_changed {
        return;
    }
    let has_any_ref = if observed.instances.len() >= 2_048 && rayon::current_num_threads() > 1 {
        observed.instances.par_iter().any(|instance| {
            instance.properties.values().any(|value| {
                matches!(value, Value::Array(_) | Value::Object(_))
                    && reconciliation_value_contains_reference(value)
            }) || instance.attributes.values().any(|value| {
                matches!(value, Value::Array(_) | Value::Object(_))
                    && reconciliation_value_contains_reference(value)
            })
        })
    } else {
        true
    };
    if !has_any_ref {
        for (instance, id) in observed.instances.iter_mut().zip(ids) {
            instance.settings_id = id;
        }
        log_global(
            4,
            format_args!(
                "[renium] identity reference remap: {:.1}ms",
                phase.elapsed().as_secs_f64() * 1000.0
            ),
        );
        return;
    }
    let mut remap = HashMap::with_capacity(observed.instances.len());
    for (instance, id) in observed.instances.iter_mut().zip(ids) {
        let old_id = std::mem::replace(&mut instance.settings_id, id);
        remap.insert(old_id, instance.settings_id.clone());
    }
    let service = store_service(observed).map(str::to_string);
    let apply = |instance: &mut SettingsBytecodeInstance| {
        remap_record_reference_ids(&mut instance.properties, &remap, service.as_deref());
        remap_record_reference_ids(&mut instance.attributes, &remap, service.as_deref());
    };
    if observed.instances.len() >= 2_048 && rayon::current_num_threads() > 1 {
        observed.instances.par_iter_mut().for_each(apply);
    } else {
        observed.instances.iter_mut().for_each(apply);
    }
    log_global(
        4,
        format_args!(
            "[renium] identity reference remap: {:.1}ms",
            phase.elapsed().as_secs_f64() * 1000.0
        ),
    );
}

/// The matching of `align_settings_ids_by_matching`: for each observed
/// instance its id and the reference instance it is. With `told_alone` it
/// stops where two instances are told apart by what they hold, or with
/// `in_order` pairs those by their order and says which.
#[allow(clippy::type_complexity)]
fn match_settings_ids(
    reference: &SettingsBytecode,
    observed: &SettingsBytecode,
    told_alone: bool,
    in_order: bool,
) -> Option<(Vec<String>, Vec<Option<usize>>, Vec<(usize, ByOrder)>)> {
    match_settings_ids_with_compact(reference, observed, told_alone, in_order, None)
        .expect("in-memory identity matching cannot fail")
}

#[allow(clippy::type_complexity)]
fn match_settings_ids_with_compact(
    reference: &SettingsBytecode,
    observed: &SettingsBytecode,
    told_alone: bool,
    in_order: bool,
    compact: Option<&CompactMatching<'_>>,
) -> Result<Option<(Vec<String>, Vec<Option<usize>>, Vec<(usize, ByOrder)>)>> {
    match_settings_ids_inner(reference, observed, told_alone, in_order, compact, None)
}

#[allow(clippy::type_complexity)]
fn match_settings_ids_inner(
    reference: &SettingsBytecode,
    observed: &SettingsBytecode,
    told_alone: bool,
    in_order: bool,
    compact: Option<&CompactMatching<'_>>,
    unique_ids_override: Option<(UniqueIds<'_>, UniqueIds<'_>)>,
) -> Result<Option<(Vec<String>, Vec<Option<usize>>, Vec<(usize, ByOrder)>)>> {
    let preparation_started = Instant::now();
    let obs_has_non_debug_id = observed
        .instances
        .iter()
        .any(|instance| !instance.settings_id.starts_with("debug:"));
    // A fresh destination has only its retained containers. Index candidates
    // it can actually match rather than allocating a group for every incoming
    // descendant. Full comparisons keep the direct index construction.
    let candidate_filters = (observed.instances.len() < reference.instances.len() / 4).then(|| {
        (
            observed
                .instances
                .iter()
                .map(|instance| instance.settings_id.as_str())
                .collect::<AHashSet<_>>(),
            observed
                .instances
                .iter()
                .map(|instance| (instance.name.as_str(), instance.class_name.as_str()))
                .collect::<AHashSet<_>>(),
        )
    });
    let ref_uids_slice = unique_ids_override
        .map(|(r, _)| r)
        .or_else(|| compact.map(|c| c.ref_unique_ids));
    let obs_uids_slice = unique_ids_override
        .map(|(_, o)| o)
        .or_else(|| compact.map(|c| c.obs_unique_ids));
    let ((reference_by_id, reference_groups), (reference_by_unique_id, observed_by_unique_id)) =
        rayon::join(
            || {
                let cap = if candidate_filters.is_some() {
                    observed.instances.len()
                } else {
                    reference.instances.len()
                };
                let mut reference_by_id = if obs_has_non_debug_id {
                    AHashMap::with_capacity(cap)
                } else {
                    AHashMap::new()
                };
                let mut reference_groups =
                    AHashMap::<IdentityGroupKey, GroupIndices>::with_capacity(cap / 4);
                for (index, instance) in reference.instances.iter().enumerate() {
                    if obs_has_non_debug_id
                        && candidate_filters
                            .as_ref()
                            .is_none_or(|(ids, _)| ids.contains(instance.settings_id.as_str()))
                    {
                        reference_by_id.insert(instance.settings_id.as_str(), index);
                    }
                    if candidate_filters.as_ref().is_some_and(|(_, names)| {
                        !names.contains(&(instance.name.as_str(), instance.class_name.as_str()))
                    }) {
                        continue;
                    }
                    let key = (
                        instance.parent_index,
                        instance.name.as_str(),
                        instance.class_name.as_str(),
                    );
                    match reference_groups.entry(key) {
                        std::collections::hash_map::Entry::Occupied(mut entry) => {
                            entry.get_mut().push(index);
                        }
                        std::collections::hash_map::Entry::Vacant(entry) => {
                            entry.insert(GroupIndices::One(index));
                        }
                    }
                }
                (reference_by_id, reference_groups)
            },
            || {
                rayon::join(
                    || match ref_uids_slice {
                        Some(uids) => persistent_identity_index_from_slice(uids),
                        None => persistent_identity_index(reference),
                    },
                    || match obs_uids_slice {
                        Some(uids) => persistent_identity_index_from_slice(uids),
                        None => persistent_identity_index(observed),
                    },
                )
            },
        );
    let reference_ids_unique = obs_has_non_debug_id
        && candidate_filters.is_none()
        && reference_by_id.len() == reference.instances.len();
    drop(candidate_filters);
    let lookup = IdentityLookup {
        reference_by_id,
        reference_by_unique_id,
        observed_by_unique_id,
        reference_ids_unique,
    };
    let mut state = IdentityAssignment::new(reference, observed);
    state.by_order = in_order.then(Vec::new);
    let initial_camera_ref = paired_views(reference, observed, ref_uids_slice.zip(obs_uids_slice))
        .map(|(held, seen)| {
            state.assign(seen, held);
            held
        });
    state.run_exact(&lookup, initial_camera_ref, obs_uids_slice);
    drop(lookup);
    state.run_unique(&reference_groups);
    log_global(
        4,
        format_args!(
            "[renium] identity preparation: {:.1}ms remaining={}",
            preparation_started.elapsed().as_secs_f64() * 1000.0,
            state.remaining
        ),
    );

    if state.remaining > 0 {
        let phase = Instant::now();
        let ((reference_graph, observed_graph), observed_tree) = rayon::join(
            || {
                rayon::join(
                    || build_reference_graph(reference),
                    || build_reference_graph(observed),
                )
            },
            || DocTree::build(observed),
        );
        log_global(
            4,
            format_args!(
                "[renium] identity reference graphs: {:.1}ms",
                phase.elapsed().as_secs_f64() * 1000.0
            ),
        );
        let phase = Instant::now();
        let needs_subtree_keys = !told_alone && {
            let mut is_parent = vec![false; reference.instances.len()];
            for instance in &reference.instances {
                if let Some(parent) = instance.parent_index
                    && parent < is_parent.len()
                {
                    is_parent[parent] = true;
                }
            }
            reference_groups.values().any(|group| {
                group.len() > 1 && group.as_slice().iter().any(|&index| is_parent[index])
            })
        };
        let subtree_keys = needs_subtree_keys.then(|| {
            let ref_required = state
                .assigned_observed
                .iter()
                .map(Option::is_none)
                .collect();
            let obs_required = (0..observed.instances.len())
                .map(|index| !state.is_assigned(index))
                .collect();
            match compact {
                Some(compact) => compute_subtree_keys(
                    reference,
                    ref_required,
                    observed,
                    &observed_tree,
                    obs_required,
                    &CompactContent {
                        reference,
                        ref_meta: compact.ref_meta,
                        observed,
                        obs_meta: compact.obs_meta,
                    },
                ),
                None => compute_subtree_keys(
                    reference,
                    ref_required,
                    observed,
                    &observed_tree,
                    obs_required,
                    &DecodedContent {
                        reference,
                        ref_graph: &reference_graph,
                        observed,
                        obs_graph: &observed_graph,
                    },
                ),
            }
        });
        log_global(
            4,
            format_args!(
                "[renium] identity subtree keys: {:.1}ms",
                phase.elapsed().as_secs_f64() * 1000.0
            ),
        );
        let phase = Instant::now();
        let inputs = ScoreInputs {
            reference_groups: &reference_groups,
            reference_graph: &reference_graph,
            observed_graph: &observed_graph,
            subtree_keys: subtree_keys.as_ref(),
            observed_tree: &observed_tree,
            told_alone,
            compact,
        };
        state.init_frontier();
        let mut unchanged_content_groups = AHashMap::new();
        // `run_exact` paired what ids pair before this: an instance it left
        // has no counterpart by id, or one that is taken for good.
        while state.remaining > 0 {
            let progressed = state.run_scored(&inputs, &mut unchanged_content_groups)?;
            if state.compares_values {
                return Ok(None);
            }
            if progressed || !told_alone && state.run_fallback(&reference_groups, &observed_tree) {
                continue;
            }
            return Ok(None);
        }
        log_global(
            4,
            format_args!(
                "[renium] identity matching passes: {:.1}ms",
                phase.elapsed().as_secs_f64() * 1000.0
            ),
        );
    }
    let IdentityAssignment {
        assigned_fresh,
        assigned_reference,
        by_order,
        ..
    } = state;
    let mut added = if assigned_fresh.is_empty() {
        Vec::new()
    } else {
        ids_of_added(
            &settings_ids(reference).collect(),
            settings_ids(observed),
            (settings_ids(observed).zip(&assigned_reference))
                .filter(|(_, counterpart)| counterpart.is_none())
                .map(|(id, _)| id),
        )
    }
    .into_iter();
    let ids = assigned_reference
        .iter()
        .map(|counterpart| match counterpart {
            Some(candidate) => reference.instances[*candidate].settings_id.clone(),
            None => added.next().unwrap_or_default(),
        })
        .collect();
    Ok(Some((
        ids,
        assigned_reference,
        by_order.unwrap_or_default(),
    )))
}

/// Where the counterpart of each observed instance stands among the
/// reference's: at the same place, or past a run of `len` instances at
/// `start` that the reference alone holds.
#[derive(Clone, Copy, Default)]
struct Placed {
    start: usize,
    len: usize,
}

impl Placed {
    fn at(self, index: usize) -> usize {
        if index < self.start {
            index
        } else {
            index + self.len
        }
    }

    /// Whether an instance of the copy that holds the run is one of it.
    fn passes(self, index: usize) -> bool {
        (self.start..self.start + self.len).contains(&index)
    }

    /// The reference instance an observed one stands for, where the run is
    /// the reference's or, with `observed_holds_run`, the observed copy's:
    /// none for an instance of the run.
    fn counterpart(self, index: usize, observed_holds_run: bool) -> Option<usize> {
        if !observed_holds_run {
            Some(self.at(index))
        } else if self.passes(index) {
            None
        } else if index < self.start {
            Some(index)
        } else {
            Some(index - self.len)
        }
    }

    /// The reference's viewport camera, where it stands beside the run.
    fn camera(self, reference: &SettingsBytecode) -> Option<usize> {
        workspace_current_camera_index(reference).filter(|index| !self.passes(*index))
    }
}

fn remap_positional_ids(
    reference: &SettingsBytecode,
    observed: &mut SettingsBytecode,
    placed: Placed,
) {
    let counterpart = |index: usize| &reference.instances[placed.at(index)];
    let remap = (observed.instances.iter().enumerate())
        .map(|(index, observed)| {
            let id = counterpart(index).settings_id.clone();
            (observed.settings_id.clone(), id)
        })
        .collect::<HashMap<_, _>>();
    let service = store_service(observed).map(str::to_string);
    let rename = |(index, observed): (usize, &mut SettingsBytecodeInstance)| {
        observed
            .settings_id
            .clone_from(&counterpart(index).settings_id);
        remap_record_reference_ids(&mut observed.properties, &remap, service.as_deref());
        remap_record_reference_ids(&mut observed.attributes, &remap, service.as_deref());
    };
    // Every record is walked for references: seconds on a large store when
    // one thread does it.
    if observed.instances.len() >= 2_048 && rayon::current_num_threads() > 1 {
        observed
            .instances
            .par_iter_mut()
            .enumerate()
            .for_each(rename);
    } else {
        observed.instances.iter_mut().enumerate().for_each(rename);
    }
}

pub(crate) fn settings_documents_positionally_equivalent(
    reference: &SettingsBytecode,
    observed: &SettingsBytecode,
) -> bool {
    if !settings_topology_matches(reference, observed) {
        return false;
    }

    positional_documents_equivalent(reference, observed)
}

fn positional_documents_equivalent(
    reference: &SettingsBytecode,
    observed: &SettingsBytecode,
) -> bool {
    positional_values_equivalent(reference, observed, None, true, Placed::default())
}

fn positional_identity_preserved(
    reference: &SettingsBytecode,
    observed: &SettingsBytecode,
    placed: Placed,
) -> bool {
    let at = |index| Some(placed.at(index));
    if !persistent_identities_follow_mapping(reference, observed, at)
        || !store_identities_follow_mapping(reference, observed, at)
    {
        return false;
    }
    let Some(ambiguous) = below_namesakes(reference, placed) else {
        return false;
    };
    // Unchanged duplicate subtrees may retain their positional identities even
    // when an unrelated unique instance changed. Reference-bearing instances
    // outside those subtrees must still agree, including incoming references.
    !ambiguous.contains(&true)
        || positional_values_equivalent(reference, observed, Some(&ambiguous), true, placed)
}

/// Which instances share their parent, name and class with another or stand
/// below one that does. `None` where there are such and one stands ahead of its
/// parent.
fn below_namesakes(document: &SettingsBytecode, placed: Placed) -> Option<Vec<bool>> {
    let beside =
        || (document.instances.iter().enumerate()).filter(|(index, _)| !placed.passes(*index));
    let mut first_by_key = AHashMap::with_capacity(document.instances.len());
    let mut ambiguous = vec![false; document.instances.len()];
    for (index, instance) in beside() {
        let key = (
            instance.parent_index,
            instance.name.as_str(),
            instance.class_name.as_str(),
        );
        if let Some(first) = first_by_key.insert(key, index) {
            ambiguous[first] = true;
            ambiguous[index] = true;
        }
    }
    if ambiguous.contains(&true) {
        for (index, instance) in beside() {
            if let Some(parent) = instance.parent_index {
                if parent >= index {
                    return None;
                }
                ambiguous[index] |= ambiguous[parent];
            }
        }
    }
    Some(ambiguous)
}

fn positional_values_equivalent(
    reference: &SettingsBytecode,
    observed: &SettingsBytecode,
    identity_checks: Option<&[bool]>,
    preserve_viewport: bool,
    placed: Placed,
) -> bool {
    if placed.camera(reference)
        != workspace_current_camera_index(observed).map(|index| placed.at(index))
    {
        return false;
    }
    let reference_ids = reference
        .instances
        .iter()
        .enumerate()
        .filter(|(index, _)| !placed.passes(*index))
        .map(|(index, instance)| (instance.settings_id.as_str(), index))
        .collect::<AHashMap<_, _>>();
    let observed_ids = observed
        .instances
        .iter()
        .enumerate()
        .map(|(index, instance)| (instance.settings_id.as_str(), placed.at(index)))
        .collect::<AHashMap<_, _>>();
    let ids = PairedStoreIds {
        service: store_service(reference),
        left: &reference_ids,
        right: &observed_ids,
    };
    let equivalent = |(observed_index, observed_instance): (usize, &SettingsBytecodeInstance)| {
        let index = placed.at(observed_index);
        let reference_instance = &reference.instances[index];
        // An instance that stands for its unchanged counterpart holds what
        // the counterpart holds.
        if crate::settings::held::stands_unchanged(&reference_instance.properties)
            || crate::settings::held::stands_unchanged(&observed_instance.properties)
        {
            return true;
        }
        if !preserve_viewport
            && reference_instance.properties.get("UniqueId")
                != observed_instance.properties.get("UniqueId")
        {
            return false;
        }
        if identity_checks.is_some_and(|checks| !checks[index])
            && !reference_instance
                .properties
                .values()
                .chain(reference_instance.attributes.values())
                .chain(observed_instance.properties.values())
                .chain(observed_instance.attributes.values())
                .any(reconciliation_value_contains_reference)
        {
            return true;
        }
        reference_instance.class_name == "PackageLink"
            || preserve_viewport
                && is_reconciliation_protected_workspace_camera(reference, index)
                && is_reconciliation_protected_workspace_camera(observed, observed_index)
            || values_equal_with_ids(reference_instance, observed_instance, ids)
    };
    if observed.instances.len() >= 2_048 && rayon::current_num_threads() > 1 {
        observed.instances.par_iter().enumerate().all(equivalent)
    } else {
        observed.instances.iter().enumerate().all(equivalent)
    }
}

enum ContiguousStructuralAlignment {
    NotApplicable,
    /// With whether every observed instance kept the id it came with.
    Aligned {
        ids_kept: bool,
    },
}

#[derive(Clone, Copy)]
struct ContiguousIndexMap {
    changed_at: usize,
    changed_len: usize,
    added_to_observed: bool,
}

impl ContiguousIndexMap {
    fn observed_to_reference(self, index: usize) -> Option<usize> {
        if !self.added_to_observed {
            return Some(if index < self.changed_at {
                index
            } else {
                index + self.changed_len
            });
        }
        if index < self.changed_at {
            Some(index)
        } else if index < self.changed_at + self.changed_len {
            None
        } else {
            Some(index - self.changed_len)
        }
    }

    fn pair_at(self, position: usize) -> (usize, usize) {
        if position < self.changed_at {
            (position, position)
        } else if self.added_to_observed {
            (position, position + self.changed_len)
        } else {
            (position + self.changed_len, position)
        }
    }
}

fn settings_ids(document: &SettingsBytecode) -> impl Iterator<Item = &str> + Clone {
    document
        .instances
        .iter()
        .map(|instance| instance.settings_id.as_str())
}

/// The ids of the instances one copy of a store holds and the other lacks,
/// in the order they stand in, `added` the ones they came with: each its own,
/// unless the other copy (`held`) or an earlier one of them has it, and else
/// a made-up one that no instance of either copy (`own`) came with.
pub(crate) fn ids_of_added<'a>(
    held: &AHashSet<&str>,
    own: impl Iterator<Item = &'a str>,
    added: impl Iterator<Item = &'a str>,
) -> Vec<String> {
    let mut own = Some(own);
    let mut taken = AHashSet::new();
    let mut used = AHashSet::new();
    let mut made = (0_usize..).map(|made| format!("reconcile:{made:x}"));
    added
        .map(|id| {
            if !held.contains(id) && used.insert(id) {
                return id.to_string();
            }
            taken.extend(own.take().into_iter().flatten());
            made.find(|id| !held.contains(id.as_str()) && !taken.contains(id.as_str()))
                .unwrap_or_default()
        })
        .collect()
}

fn document_text_reference_ids(document: &SettingsBytecode) -> AHashSet<String> {
    if document.instances.len() >= 2_048 && rayon::current_num_threads() > 1 {
        return document
            .instances
            .par_iter()
            .fold(AHashSet::new, |mut ids, instance| {
                collect_text_reference_ids(&instance.properties, &mut ids);
                collect_text_reference_ids(&instance.attributes, &mut ids);
                ids
            })
            .reduce(AHashSet::new, |mut left, right| {
                left.extend(right);
                left
            });
    }
    let mut ids = AHashSet::new();
    for instance in &document.instances {
        collect_text_reference_ids(&instance.properties, &mut ids);
        collect_text_reference_ids(&instance.attributes, &mut ids);
    }
    ids
}

fn align_settings_ids_for_contiguous_structural_change(
    reference: &mut SettingsBytecode,
    observed: &mut SettingsBytecode,
) -> ContiguousStructuralAlignment {
    if reference.instances.len() == observed.instances.len() {
        return ContiguousStructuralAlignment::NotApplicable;
    }
    let common_len = reference.instances.len().min(observed.instances.len());
    let added_to_observed = observed.instances.len() > reference.instances.len();
    let changed_len = reference.instances.len().abs_diff(observed.instances.len());
    let mut changed_at = 0usize;
    while changed_at < common_len {
        let reference = &reference.instances[changed_at];
        let observed = &observed.instances[changed_at];
        if reference.name != observed.name
            || reference.class_name != observed.class_name
            || reference.parent_index != observed.parent_index
        {
            break;
        }
        changed_at += 1;
    }

    let index_map = ContiguousIndexMap {
        changed_at,
        changed_len,
        added_to_observed,
    };
    if paired_views(reference, observed, None)
        .is_some_and(|(held, seen)| index_map.observed_to_reference(seen) != Some(held))
    {
        return ContiguousStructuralAlignment::NotApplicable;
    }
    let topology_matches = (changed_at..common_len).all(|position| {
        let (reference_index, observed_index) = index_map.pair_at(position);
        let reference = &reference.instances[reference_index];
        let observed = &observed.instances[observed_index];
        let parent_matches = match observed.parent_index {
            None => reference.parent_index.is_none(),
            Some(parent) => index_map
                .observed_to_reference(parent)
                .is_some_and(|parent| reference.parent_index == Some(parent)),
        };
        reference.name == observed.name
            && reference.class_name == observed.class_name
            && parent_matches
    });
    if !topology_matches {
        if verbose_timing_logs() {
            println!(
                "[renium] contiguous settings alignment rejected: topology differs at or after index {changed_at}"
            );
        }
        return ContiguousStructuralAlignment::NotApplicable;
    }
    if !persistent_identities_follow_mapping(reference, observed, |index| {
        index_map.observed_to_reference(index)
    }) || !store_identities_follow_mapping(reference, observed, |index| {
        index_map.observed_to_reference(index)
    }) {
        return ContiguousStructuralAlignment::NotApplicable;
    }

    let reserved_ids = reference
        .instances
        .iter()
        .map(|instance| instance.settings_id.as_str())
        .collect::<AHashSet<_>>();
    if reserved_ids.len() != reference.instances.len() {
        return ContiguousStructuralAlignment::NotApplicable;
    }
    let inserted_len = if added_to_observed { changed_len } else { 0 };
    let mut inserted_ids = ids_of_added(
        &reserved_ids,
        settings_ids(observed),
        settings_ids(observed).skip(changed_at).take(inserted_len),
    );

    let text_reference_ids = document_text_reference_ids(observed);
    let mut old_id_counts = AHashMap::<&str, usize>::with_capacity(text_reference_ids.len());
    for instance in &observed.instances {
        if text_reference_ids.contains(instance.settings_id.as_str()) {
            *old_id_counts
                .entry(instance.settings_id.as_str())
                .or_default() += 1;
        }
    }
    let mut remap = HashMap::with_capacity(text_reference_ids.len());
    for (index, instance) in observed.instances.iter().enumerate() {
        let current = instance.settings_id.as_str();
        if old_id_counts.get(current) != Some(&1) {
            continue;
        }
        let desired = if let Some(reference_index) = index_map.observed_to_reference(index) {
            reference.instances[reference_index].settings_id.as_str()
        } else {
            inserted_ids[index - changed_at].as_str()
        };
        if current != desired {
            remap.insert(current.to_string(), desired.to_string());
        }
    }
    let mut own_ids = Vec::with_capacity(observed.instances.len());
    for (index, instance) in observed.instances.iter_mut().enumerate() {
        let id = match index_map.observed_to_reference(index) {
            Some(index) => reference.instances[index].settings_id.clone(),
            None => std::mem::take(&mut inserted_ids[index - changed_at]),
        };
        own_ids.push(std::mem::replace(&mut instance.settings_id, id));
    }
    rayon::join(
        || stabilize_settings_reference_ids_with_remap(reference, None, true),
        || stabilize_settings_reference_ids_with_remap(observed, Some(&remap), true),
    );
    let reference_ids = reference
        .instances
        .iter()
        .enumerate()
        .map(|(index, instance)| (instance.settings_id.as_str(), index))
        .collect::<AHashMap<_, _>>();
    let observed_ids = observed
        .instances
        .iter()
        .enumerate()
        .map(|(index, instance)| {
            (
                instance.settings_id.as_str(),
                index_map
                    .observed_to_reference(index)
                    .unwrap_or(reference.instances.len() + index),
            )
        })
        .collect::<AHashMap<_, _>>();
    let ids = PairedStoreIds {
        service: store_service(reference),
        left: &reference_ids,
        right: &observed_ids,
    };
    let equivalent = |position: usize| {
        let (reference_index, observed_index) = index_map.pair_at(position);
        let reference = &reference.instances[reference_index];
        let observed = &observed.instances[observed_index];
        reference.class_name == "PackageLink" || values_equal_with_ids(reference, observed, ids)
    };
    let common_matches = if common_len >= 2_048 && rayon::current_num_threads() > 1 {
        (0..common_len).into_par_iter().all(equivalent)
    } else {
        (0..common_len).all(equivalent)
    };
    if !common_matches {
        if verbose_timing_logs()
            && let Some(position) = (0..common_len).find(|position| !equivalent(*position))
        {
            let (reference_index, observed_index) = index_map.pair_at(position);
            let reference = &reference.instances[reference_index];
            let observed = &observed.instances[observed_index];
            println!(
                "[renium] contiguous settings alignment rejected: common content differs at reference index {reference_index} ({}/{}) and observed index {observed_index} ({}/{})",
                reference.class_name, reference.name, observed.class_name, observed.name
            );
        }
        // What tells the instances apart then goes by the ids they came with.
        let mut own = HashMap::with_capacity(own_ids.len());
        for (instance, id) in observed.instances.iter_mut().zip(own_ids) {
            let given = std::mem::replace(&mut instance.settings_id, id);
            own.insert(given, instance.settings_id.clone());
        }
        stabilize_settings_reference_ids_with_remap(observed, Some(&own), true);
        return ContiguousStructuralAlignment::NotApplicable;
    }
    let ids = observed.instances.iter().map(|row| &row.settings_id);
    let ids_kept = ids.eq(&own_ids);
    ContiguousStructuralAlignment::Aligned { ids_kept }
}

fn settings_parent_id(document: &SettingsBytecode, index: usize) -> Option<&str> {
    document.instances[index]
        .parent_index
        .and_then(|parent| document.instances.get(parent))
        .map(|parent| parent.settings_id.as_str())
}

// Reflection lists these file-only fields as properties of their own, so a
// record decoded from a model or place file carries them under the serialized
// name while Studio and pulls report the logical one.
pub(crate) fn serialized_only_logical_name(
    database: &rbx_reflection::ReflectionDatabase<'_>,
    class_name: &str,
    name: &str,
) -> Option<&'static str> {
    use crate::rbx::decode::rbx_reflection_class_is_a;
    match name {
        "WorldPivotData" if rbx_reflection_class_is_a(database, class_name, "Model") => {
            Some("WorldPivot")
        }
        "InitialSize" if rbx_reflection_class_is_a(database, class_name, "TriangleMeshPart") => {
            Some("MeshSize")
        }
        _ => None,
    }
}

/// The refusal of an instance that holds two URIs under the two names of one
/// property.
fn uri_conflict(instance: &SettingsBytecodeInstance, path: &str) -> Option<anyhow::Error> {
    let (modern, legacy) = modern_content_uri_alias(&instance.class_name)?;
    let held = |name: &str| {
        let value = instance.properties.get(name)?;
        let uri = typed_scalar(value).as_str().filter(|uri| !uri.is_empty())?;
        Some((value, uri))
    };
    let ((value, uri), (older, older_uri)) = (held(modern)?, held(legacy)?);
    (!reconciliation_values_equal(older, value, false))
        .then(|| content_uri_conflict(path, (legacy, older_uri), (modern, uri)))
}

/// `error`, or the conflict in `document` it stands for, with the path of the
/// instance.
fn naming_uri_conflict(document: &SettingsBytecode, error: anyhow::Error) -> anyhow::Error {
    let mut rows = document.instances.iter().enumerate();
    let named = rows.find_map(|(row, instance)| {
        uri_conflict(instance, "")?;
        uri_conflict(instance, &document_instance_path(document, row))
    });
    named.unwrap_or(error)
}

pub(crate) fn canonicalize_content_uri_alias(
    instance: &mut SettingsBytecodeInstance,
) -> Result<()> {
    let Some((modern, legacy)) = modern_content_uri_alias(&instance.class_name) else {
        return Ok(());
    };
    let Some(value) = instance
        .properties
        .get(modern)
        .map(typed_scalar)
        .filter(|value| value.is_string())
    else {
        return Ok(());
    };
    // Studio now serializes these URIs through Content, while older files
    // and protected setters use ContentId. Object-backed Content stays typed.
    // An empty mirror under either name is harmless; conflicting authored
    // URIs are not.
    if value.as_str() == Some("") && instance.properties.contains_key(legacy) {
        instance.properties.remove(modern);
        return Ok(());
    }
    if let Some(conflict) = uri_conflict(instance, &instance.name) {
        return Err(conflict);
    }
    let value = value.clone();
    instance.properties.remove(modern);
    instance.properties.insert(legacy.to_string(), value);
    Ok(())
}

/// Whether a document left instances in its store file: each stands there
/// with its UniqueId alone (`held::stand_unchanged`) until it is read.
pub(crate) fn holds_unread_instances(document: &SettingsBytecode) -> bool {
    crate::settings::tree::count_whole_store_pass();
    document
        .instances
        .iter()
        .any(|instance| crate::settings::held::stands_unchanged(&instance.properties))
}

/// The ids of the instances a document left in its store file.
pub(crate) fn unread_ids(document: &SettingsBytecode) -> impl Iterator<Item = &str> {
    (document.instances.iter())
        .filter(|instance| crate::settings::held::stands_unchanged(&instance.properties))
        .map(|instance| instance.settings_id.as_str())
}

const STORE_CHANGED: &str = "A store changed while its push was being prepared; retry the sync";

/// Reads every instance a document left in its store file: afterwards it is
/// the document a whole decode of that file gives, with the instances that
/// were read before as they stand.
pub(crate) fn read_unread_instances(document: &mut SettingsBytecode, store: &[u8]) -> Result<()> {
    if !holds_unread_instances(document) {
        return Ok(());
    }
    let mut whole = crate::settings::bytecode::decode_settings_bytecode_holding(store)?;
    stabilize_settings_reference_ids(&mut whole);
    canonicalize_settings_property_names(&mut whole)?;
    let same_places = whole.instances.len() == document.instances.len()
        && whole
            .instances
            .iter()
            .zip(&document.instances)
            .all(|(read, held)| {
                read.settings_id == held.settings_id
                    && read.name == held.name
                    && read.class_name == held.class_name
                    && read.parent_index == held.parent_index
            });
    anyhow::ensure!(same_places, STORE_CHANGED);
    for (instance, read) in document.instances.iter_mut().zip(whole.instances) {
        if crate::settings::held::stands_unchanged(&instance.properties) {
            *instance = read;
        }
    }
    Ok(())
}

/// Reads the instances at `rows`, which a document left in its store file,
/// each as a whole decode of the file gives it.
pub(crate) fn read_rows(
    document: &mut SettingsBytecode,
    store: &[u8],
    rows: &[usize],
) -> Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let (read, ids) = crate::settings::bytecode::property_edit::decode_rows(store, rows)?;
    let same_place = |(row, read): (&usize, &SettingsBytecodeInstance)| {
        let held = &document.instances[*row];
        read.name == held.name
            && read.class_name == held.class_name
            && read.parent_index == held.parent_index
    };
    let held = document
        .instances
        .iter()
        .map(|instance| &instance.settings_id);
    anyhow::ensure!(
        ids.iter().eq(held) && rows.iter().zip(&read).all(same_place),
        STORE_CHANGED
    );
    let read = crate::automation::reconcile::rows_as_whole(&document.instances, read, false)?;
    for (row, read) in rows.iter().zip(read) {
        document.instances[*row] = read;
    }
    Ok(())
}

/// The document of a store file with only some of its instances read: the
/// ones `document` has read, and the ones at `rows`, each as a whole decode
/// of the file gives it. Every other instance holds no value.
#[cfg(test)]
pub(crate) fn read_instances(
    document: &SettingsBytecode,
    store: &[u8],
    rows: &[usize],
) -> Result<SettingsBytecode> {
    let unread = |instance: &SettingsBytecodeInstance| {
        crate::settings::held::stands_unchanged(&instance.properties)
    };
    let rows = rows
        .iter()
        .copied()
        .filter(|row| document.instances.get(*row).is_some_and(unread))
        .collect::<Vec<_>>();
    let mut partly = SettingsBytecode {
        version: document.version,
        instances: document
            .instances
            .iter()
            .map(|instance| {
                if unread(instance) {
                    SettingsBytecodeInstance::new(
                        instance.settings_id.clone(),
                        instance.name.clone(),
                        instance.class_name.clone(),
                        instance.parent_index,
                    )
                } else {
                    instance.clone()
                }
            })
            .collect(),
    };
    read_rows(&mut partly, store, &rows)?;
    Ok(partly)
}

pub(crate) fn canonicalize_settings_property_names(document: &mut SettingsBytecode) -> Result<()> {
    // A dominant service must not serialize canonicalization after decoding.
    // Bounded chunks retain a small class/name cache without a shared lock.
    document
        .instances
        .par_chunks_mut(4096)
        .try_for_each(canonicalize_instances)
        .map_err(|error| naming_uri_conflict(document, error))
}

/// Canonicalizes property names in place and returns `(index, original_properties)`
/// only for instances whose properties actually changed, so callers can restore
/// `document` to its pre-canonicalized form before encoding.
pub(crate) fn canonicalize_settings_property_names_recording(
    document: &mut SettingsBytecode,
) -> Result<Vec<(usize, Map<String, Value>)>> {
    let chunks = document
        .instances
        .par_chunks_mut(4096)
        .enumerate()
        .map(|(chunk_idx, chunk)| canonicalize_instances_recording(chunk_idx * 4096, chunk))
        .collect::<Result<Vec<_>>>()
        .map_err(|error| naming_uri_conflict(document, error))?;
    Ok(chunks.into_iter().flatten().collect())
}

/// Gives `properties` a value held under `name`, whose logical name is another
/// one where it is `renamed`. Stores of older versions hold some values under
/// both, and every command shows and sets the logical one.
fn give_logical(
    properties: &mut Map<String, Value>,
    (renamed, name): (Option<&str>, String),
    value: Value,
) {
    match renamed {
        Some(logical) => drop(properties.entry(logical).or_insert(value)),
        None => drop(properties.insert(name, value)),
    }
}

fn canonicalize_instances_recording(
    base_index: usize,
    instances: &mut [SettingsBytecodeInstance],
) -> Result<Vec<(usize, Map<String, Value>)>> {
    let database = rbx_reflection_database::get()?;
    let mut names_by_class = AHashMap::<&str, AHashMap<String, Option<&str>>>::new();
    let mut migrations_by_class = AHashMap::<&str, AHashMap<String, bool>>::new();
    let mut restored = Vec::new();
    for (offset, instance) in instances.iter_mut().enumerate() {
        let has_uri_alias =
            matches!(
                instance.class_name.as_str(),
                "PartOperation"
                    | "UnionOperation"
                    | "NegateOperation"
                    | "IntersectOperation"
                    | "Shirt"
                    | "Pants"
            ) || crate::roblox::schema::has_protected_texture_pack(&instance.class_name);
        let mut original = if has_uri_alias {
            let saved = instance.properties.clone();
            canonicalize_content_uri_alias(instance)?;
            Some(saved)
        } else {
            None
        };
        let names = names_by_class.entry(&instance.class_name).or_default();
        let mut renamed_property = |name: &str| {
            if let Some(renamed) = names.get(name) {
                return *renamed;
            }
            let renamed = serialized_only_logical_name(database, &instance.class_name, name)
                .or_else(|| rbx_logical_property_name(database, &instance.class_name, name))
                .filter(|canonical| *canonical != name);
            names.insert(name.to_string(), renamed);
            renamed
        };
        let migrations = migrations_by_class.entry(&instance.class_name).or_default();
        let mut migrated_property = |name: &str| {
            if let Some(migrated) = migrations.get(name) {
                return *migrated;
            }
            let migrated =
                legacy_property_migration(database, &instance.class_name, name).is_some();
            migrations.insert(name.to_string(), migrated);
            migrated
        };
        let legacy_disabled = instance.properties.contains_key("Disabled")
            && crate::rbx::decode::rbx_reflection_class_is_a(
                database,
                &instance.class_name,
                "BaseScript",
            );
        let needs_rewrite = legacy_disabled
            || instance
                .properties
                .keys()
                .any(|name| renamed_property(name).is_some() || migrated_property(name));
        if needs_rewrite {
            if original.is_none() {
                original = Some(instance.properties.clone());
            }
            let mut canonical = Map::new();
            for (name, value) in std::mem::take(&mut instance.properties) {
                give_logical(&mut canonical, (renamed_property(&name), name), value);
            }
            let legacy = canonical
                .keys()
                .filter(|name| migrated_property(name))
                .cloned()
                .collect::<Vec<_>>();
            for name in legacy {
                migrate_legacy_property(database, &instance.class_name, &name, &mut canonical);
            }
            if legacy_disabled
                && let Some(disabled) = canonical.remove("Disabled")
                && !canonical.contains_key("Enabled")
                && let Some(flag) = disabled.as_bool()
            {
                canonical.insert("Enabled".to_string(), Value::Bool(!flag));
            }
            instance.properties = canonical;
        }
        if let Some(original) = original
            && instance.properties != original
        {
            restored.push((base_index + offset, original));
        }
    }
    Ok(restored)
}

/// `canonicalize_settings_property_names` for some instances of a document.
pub(crate) fn canonicalize_instances(instances: &mut [SettingsBytecodeInstance]) -> Result<()> {
    let database = rbx_reflection_database::get()?;
    {
        {
            let mut names_by_class = AHashMap::<&str, AHashMap<String, Option<&str>>>::new();
            let mut migrations_by_class = AHashMap::<&str, AHashMap<String, bool>>::new();
            for instance in instances {
                canonicalize_content_uri_alias(instance)?;
                let names = names_by_class.entry(&instance.class_name).or_default();
                let mut renamed_property = |name: &str| {
                    if let Some(renamed) = names.get(name) {
                        return *renamed;
                    }
                    let renamed =
                        serialized_only_logical_name(database, &instance.class_name, name)
                            .or_else(|| {
                                rbx_logical_property_name(database, &instance.class_name, name)
                            })
                            .filter(|canonical| *canonical != name);
                    names.insert(name.to_string(), renamed);
                    renamed
                };
                let migrations = migrations_by_class.entry(&instance.class_name).or_default();
                let mut migrated_property = |name: &str| {
                    if let Some(migrated) = migrations.get(name) {
                        return *migrated;
                    }
                    let migrated =
                        legacy_property_migration(database, &instance.class_name, name).is_some();
                    migrations.insert(name.to_string(), migrated);
                    migrated
                };
                // Scripts serialize the legacy `Disabled` flag while Studio reports
                // `Enabled`; one fact, two spellings, kept as `Enabled`.
                let legacy_disabled = instance.properties.contains_key("Disabled")
                    && crate::rbx::decode::rbx_reflection_class_is_a(
                        database,
                        &instance.class_name,
                        "BaseScript",
                    );
                if !legacy_disabled
                    && !instance
                        .properties
                        .keys()
                        .any(|name| renamed_property(name).is_some() || migrated_property(name))
                {
                    continue;
                }
                let mut canonical = Map::new();
                for (name, value) in std::mem::take(&mut instance.properties) {
                    give_logical(&mut canonical, (renamed_property(&name), name), value);
                }
                let legacy = canonical
                    .keys()
                    .filter(|name| migrated_property(name))
                    .cloned()
                    .collect::<Vec<_>>();
                for name in legacy {
                    migrate_legacy_property(database, &instance.class_name, &name, &mut canonical);
                }
                if legacy_disabled
                    && let Some(disabled) = canonical.remove("Disabled")
                    && !canonical.contains_key("Enabled")
                    && let Some(flag) = disabled.as_bool()
                {
                    canonical.insert("Enabled".to_string(), Value::Bool(!flag));
                }
                instance.properties = canonical;
            }
            Ok(())
        }
    }
}

pub(crate) fn legacy_property_migration<'db>(
    database: &'db rbx_reflection::ReflectionDatabase<'db>,
    class_name: &str,
    name: &str,
) -> Option<(
    &'db rbx_reflection::PropertyDescriptor<'db>,
    &'db rbx_reflection::PropertyMigration<'db>,
)> {
    let descriptor = rbx_property_descriptor(database, class_name, name)?;
    match &descriptor.kind {
        rbx_reflection::PropertyKind::Canonical {
            serialization: rbx_reflection::PropertySerialization::Migrate(migration),
        } if descriptor.name == name => Some((descriptor, migration)),
        _ => None,
    }
}

// Studio serializes a migrated property under its replacement names only, so
// a document keeps the replacements it has and derives the missing ones from
// the legacy value; the legacy field itself never survives a round trip.
pub(crate) fn migrate_legacy_property(
    database: &rbx_reflection::ReflectionDatabase<'_>,
    class_name: &str,
    name: &str,
    properties: &mut Map<String, Value>,
) {
    let Some((descriptor, migration)) = legacy_property_migration(database, class_name, name)
    else {
        return;
    };
    let targets = migration.new_property_names();
    if targets
        .iter()
        .any(|target| properties.contains_key(*target))
    {
        properties.remove(name);
        return;
    }
    let Some(value) = properties.get(name) else {
        return;
    };
    let Some(variant) = json_to_rbx_property_variant(
        value,
        Some(descriptor),
        database,
        &BytecodeModelExportRefs::default(),
    ) else {
        return;
    };
    let variant = match variant {
        rbx_dom_weak::types::Variant::EnumItem(item) => {
            rbx_dom_weak::types::Variant::Enum(rbx_dom_weak::types::Enum::from_u32(item.value))
        }
        other => other,
    };
    let Ok(migrated) = migration.perform(&variant) else {
        return;
    };
    let mut replacements = Vec::with_capacity(targets.len());
    for target in targets {
        let replacement = if migrated.ty() == variant.ty() {
            value.clone()
        } else {
            let Some(json) = rbx_variant_to_settings_json(
                &migrated,
                rbx_property_descriptor(database, class_name, target),
                database,
                &BytecodeModelImportRefs::default(),
            ) else {
                return;
            };
            json
        };
        replacements.push(((*target).to_string(), replacement));
    }
    properties.remove(name);
    properties.extend(replacements);
}

pub(crate) fn settings_documents_equivalent(
    left: &SettingsBytecode,
    right: &SettingsBytecode,
) -> bool {
    settings_documents_match(left, right, true)
}

// Push protects the user's viewport; a pull must persist its observed values.
pub(crate) fn settings_documents_match(
    left: &SettingsBytecode,
    right: &SettingsBytecode,
    preserve_viewport: bool,
) -> bool {
    if left.instances.len() != right.instances.len() {
        return false;
    }
    let left_ids = left
        .instances
        .iter()
        .map(|instance| instance.settings_id.as_str())
        .collect::<AHashSet<_>>();
    let right_by_id = right
        .instances
        .iter()
        .enumerate()
        .map(|(index, instance)| (instance.settings_id.as_str(), index))
        .collect::<AHashMap<_, _>>();
    if left_ids.len() != left.instances.len() || right_by_id.len() != right.instances.len() {
        return false;
    }
    let no_ids = AHashMap::new();
    let ids = PairedStoreIds {
        service: store_service(left),
        left: &no_ids,
        right: &no_ids,
    };
    // Each instance is compared on its own; a large store uses every core.
    left.instances
        .par_iter()
        .enumerate()
        .all(|(left_index, left_instance)| {
            let Some(right_index) = right_by_id.get(left_instance.settings_id.as_str()).copied()
            else {
                return false;
            };
            let right_instance = &right.instances[right_index];
            // An instance that stands for its unchanged counterpart holds what
            // the counterpart holds.
            if crate::settings::held::stands_unchanged(&left_instance.properties)
                || crate::settings::held::stands_unchanged(&right_instance.properties)
            {
                return true;
            }
            left_instance.name == right_instance.name
                && (preserve_viewport
                    || left_instance.properties.get("UniqueId")
                        == right_instance.properties.get("UniqueId"))
                && left_instance.class_name == right_instance.class_name
                && settings_parent_id(left, left_index) == settings_parent_id(right, right_index)
                && is_reconciliation_protected_workspace_camera(left, left_index)
                    == is_reconciliation_protected_workspace_camera(right, right_index)
                && (left_instance.class_name == "PackageLink"
                    || preserve_viewport
                        && is_reconciliation_protected_workspace_camera(left, left_index)
                        && is_reconciliation_protected_workspace_camera(right, right_index)
                    || values_equal_with_ids(left_instance, right_instance, ids))
        })
}

pub(crate) fn is_reconciliation_protected_workspace_camera(
    document: &SettingsBytecode,
    index: usize,
) -> bool {
    let instance = &document.instances[index];
    if instance.class_name != "Camera" {
        return false;
    }
    let mut root = instance;
    while let Some(parent) = root.parent_index {
        root = &document.instances[parent];
    }
    if root.class_name != "Workspace" {
        return false;
    }
    let Some(reference) = root
        .properties
        .get("CurrentCamera")
        .and_then(Value::as_object)
    else {
        return false;
    };
    if !is_reference_object(reference) {
        return false;
    }
    if let Some(id) = reference.get("settingsId").and_then(Value::as_str) {
        return id == instance.settings_id;
    }
    reference.get("instanceIndex").and_then(Value::as_u64) == Some(index as u64 + 1)
}

/// The camera a Workspace store's root names as the viewport's.
pub(crate) fn workspace_current_camera_index(document: &SettingsBytecode) -> Option<usize> {
    document
        .instances
        .iter()
        .enumerate()
        .find_map(|(index, _)| {
            is_reconciliation_protected_workspace_camera(document, index).then_some(index)
        })
}

/// The UniqueId of each instance of a store read without them.
type UniqueIds<'a> = &'a [Option<Box<str>>];

/// The viewport cameras of two copies, where they can be one camera: not
/// where somebody looks through another one than before, as the UniqueIds tell
/// or, without them, the names.
fn paired_views(
    reference: &SettingsBytecode,
    observed: &SettingsBytecode,
    unique_ids: Option<(UniqueIds<'_>, UniqueIds<'_>)>,
) -> Option<(usize, usize)> {
    let held = workspace_current_camera_index(reference)?;
    let seen = workspace_current_camera_index(observed)?;
    let (held_ids, seen_ids) = unique_ids.unzip();
    let sides = [(reference, held, held_ids), (observed, seen, seen_ids)];
    let [held_id, seen_id] = sides.map(|(side, at, ids)| match ids {
        Some(ids) => ids[at].as_deref(),
        None => persistent_identity(&side.instances[at]),
    });
    let [held_name, seen_name] = sides.map(|(side, at, _)| side.instances[at].name.as_str());
    let cameras = |side: usize| {
        let (side, _, ids) = sides[side];
        let rows = side.instances.iter().enumerate();
        rows.filter(|(_, row)| row.class_name == "Camera")
            .map(move |(at, row)| {
                let id = ids.map_or_else(|| persistent_identity(row), |ids| ids[at].as_deref());
                (row.name.as_str(), id)
            })
    };
    let told = |side: usize, id: Option<&str>| {
        id.is_some() && cameras(side).filter(|(_, other)| *other == id).count() == 1
    };
    let named = |side: usize, name: &str| cameras(side).any(|(other, _)| other == name);
    let differ = held_id.is_none() || held_id != seen_id;
    let is_other = differ
        && (told(1, held_id)
            || told(0, seen_id)
            || held_name != seen_name && named(1, held_name) && named(0, seen_name));
    (!is_other).then_some((held, seen))
}

pub(crate) fn align_reconciliation_protected_workspace_cameras(
    reference: &SettingsBytecode,
    observed: &mut SettingsBytecode,
) {
    let (Some(reference_index), Some(observed_index)) = (
        workspace_current_camera_index(reference),
        workspace_current_camera_index(observed),
    ) else {
        return;
    };
    let reference_instance = &reference.instances[reference_index];
    let observed_instance = &mut observed.instances[observed_index];
    if observed_instance.settings_id == reference_instance.settings_id {
        observed_instance
            .properties
            .clone_from(&reference_instance.properties);
        observed_instance
            .attributes
            .clone_from(&reference_instance.attributes);
    }
}

/// The cameras of a Workspace store as it stood before alignment, for the
/// values its viewport camera keeps through a pull.
pub(crate) struct ReferenceViewportCamera {
    root_names_camera: bool,
    current: Option<String>,
    /// Each with its place in the store.
    cameras: Vec<(usize, SettingsBytecodeInstance)>,
}

impl ReferenceViewportCamera {
    /// The camera with this id, where it can be the viewport camera. Ids that
    /// were not aligned yet can be of two sessions of Studio, which give one id
    /// to two cameras: then it is that one only `at` the same place.
    fn saved(&self, id: &str, at: Option<usize>) -> Option<&SettingsBytecodeInstance> {
        if self.root_names_camera && self.current.as_deref() != Some(id) {
            return None;
        }
        let (place, saved) = (self.cameras.iter()).find(|(_, camera)| camera.settings_id == id)?;
        at.is_none_or(|at| at == *place).then_some(saved)
    }

    /// Names what the cameras of `reference` refer to by its id, which it
    /// keeps where the alignment gives it another place.
    pub(crate) fn naming_by_ids(mut self, reference: &SettingsBytecode) -> Self {
        if self.has_references() {
            let ids = (reference.instances.iter())
                .map(|instance| instance.settings_id.clone())
                .collect::<Vec<_>>();
            for (_, camera) in &mut self.cameras {
                stabilize_record_references(&mut camera.properties, &ids);
                stabilize_record_references(&mut camera.attributes, &ids);
            }
        }
        self
    }

    fn has_references(&self) -> bool {
        (self.cameras.iter()).any(|(_, camera)| refers_to_instances(camera))
    }
}

fn refers_to_instances(instance: &SettingsBytecodeInstance) -> bool {
    let mut values = (instance.properties.values()).chain(instance.attributes.values());
    values.any(reconciliation_value_contains_reference)
}

pub(crate) fn reference_viewport_camera(
    reference: &SettingsBytecode,
) -> Option<ReferenceViewportCamera> {
    let root = reference
        .instances
        .iter()
        .find(|instance| instance.parent_index.is_none() && instance.class_name == "Workspace")?;
    Some(ReferenceViewportCamera {
        root_names_camera: root.properties.contains_key("CurrentCamera"),
        current: workspace_current_camera_index(reference)
            .map(|index| reference.instances[index].settings_id.clone()),
        cameras: reference
            .instances
            .iter()
            .enumerate()
            .filter(|(_, instance)| instance.class_name == "Camera")
            .map(|(place, instance)| (place, instance.clone()))
            .collect(),
    })
}

/// Gives the observed viewport camera the values the reference holds for the
/// same identity; says whether that changed it. A reference that names no
/// current camera takes the observed one for it when it holds a camera of
/// that identity (see `inherit_workspace_viewport_reference`). `is_aligned`:
/// whether the observed ids are those of the reference.
pub(crate) fn keep_reference_viewport_camera(
    reference: &ReferenceViewportCamera,
    observed: &mut SettingsBytecode,
    is_aligned: bool,
) -> bool {
    let Some(index) = workspace_current_camera_index(observed) else {
        return false;
    };
    let observed = &mut observed.instances[index];
    let Some(saved) = reference.saved(&observed.settings_id, (!is_aligned).then_some(index)) else {
        return false;
    };
    if observed.properties == saved.properties && observed.attributes == saved.attributes {
        return false;
    }
    observed.properties.clone_from(&saved.properties);
    observed.attributes.clone_from(&saved.attributes);
    true
}

/// Upgrade old stores only after identity alignment has matched the live
/// viewport to an existing saved camera. Never infer the role from its name.
pub(crate) fn inherit_workspace_viewport_reference(
    desired: &mut SettingsBytecode,
    observed: &SettingsBytecode,
) {
    let Some(root) = desired
        .instances
        .iter()
        .position(|instance| instance.parent_index.is_none() && instance.class_name == "Workspace")
    else {
        return;
    };
    if desired.instances[root]
        .properties
        .contains_key("CurrentCamera")
    {
        return;
    }
    let Some(viewport) = workspace_current_camera_index(observed) else {
        return;
    };
    let id = &observed.instances[viewport].settings_id;
    if desired
        .instances
        .iter()
        .any(|instance| instance.settings_id == *id && instance.class_name == "Camera")
    {
        desired.instances[root].properties.insert(
            "CurrentCamera".into(),
            serde_json::json!({"_type": "Ref", "settingsId": id}),
        );
    }
}

/// The settings ids of two copies of one store, by position, with the
/// service the store is of. A reference into the store is the same in both
/// copies when it names the same position, whatever id each copy gives it.
/// Without positions the ids themselves compare, and the service still says
/// which store a reference without a path is of.
#[derive(Clone, Copy)]
struct PairedStoreIds<'a> {
    service: Option<&'a str>,
    left: &'a AHashMap<&'a str, usize>,
    right: &'a AHashMap<&'a str, usize>,
}

impl PairedStoreIds<'_> {
    /// Whether a reference with this path names an instance of the store.
    /// Settings ids are unique within one store only, so an id of the store
    /// says nothing about a reference whose path leads into another service.
    fn hold(&self, path_service: Option<&str>) -> bool {
        match (path_service, self.service) {
            (Some(target), Some(own)) => target == own,
            _ => true,
        }
    }
}

/// The service a reference's path leads into, when it has a path.
fn reference_path_service(reference: &Map<String, Value>) -> Option<&str> {
    reference
        .get("pathSegments")
        .and_then(Value::as_array)
        .and_then(|segments| segments.first())
        .and_then(Value::as_str)
}

pub(crate) fn reconciliation_maps_equal(
    class_name: &str,
    left: &Map<String, Value>,
    right: &Map<String, Value>,
) -> bool {
    reconciliation_store_maps_equal(None, class_name, left, right)
}

/// `reconciliation_maps_equal` for two records of the store of `service`. A
/// reference without a path names an instance of that store, so it is not
/// the one a reference into another service names, also when both carry one
/// id.
pub(crate) fn reconciliation_store_maps_equal(
    service: Option<&str>,
    class_name: &str,
    left: &Map<String, Value>,
    right: &Map<String, Value>,
) -> bool {
    let no_ids = AHashMap::new();
    let ids = PairedStoreIds {
        service,
        left: &no_ids,
        right: &no_ids,
    };
    reconciliation_maps_equal_with_ids(class_name, left, right, ids)
}

/// Fast self-equality check for identical JSON values when no store-id
/// remapping tables are active (`ids.left.is_empty() && ids.right.is_empty()`).
#[inline]
fn value_trivially_self_equal(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => true,
        Value::Object(map) => match map.get("_type").and_then(Value::as_str) {
            Some(
                "Vector2" | "Vector3" | "Color3" | "UDim" | "UDim2" | "Rect" | "UniqueId"
                | "SharedString" | "BinaryString" | "BrickColor" | "Ref",
            ) => true,
            Some("EnumItem") => map.get("name").and_then(Value::as_str).is_some(),
            Some("CFrame") => {
                map.get("components")
                    .and_then(Value::as_array)
                    .is_some_and(|components| {
                        components.len() == 12 && components.iter().all(Value::is_number)
                    })
            }
            _ => false,
        },
        Value::Array(_) => false,
    }
}

/// Whether two instances hold the same properties and attributes, a
/// reference read as the instance its id is paired with.
fn values_equal_with_ids(
    left: &SettingsBytecodeInstance,
    right: &SettingsBytecodeInstance,
    ids: PairedStoreIds<'_>,
) -> bool {
    reconciliation_maps_equal_with_ids(&left.class_name, &left.properties, &right.properties, ids)
        && reconciliation_values_map_equal_with_ids(&left.attributes, &right.attributes, ids)
}

fn reconciliation_maps_equal_with_ids(
    class_name: &str,
    left: &Map<String, Value>,
    right: &Map<String, Value>,
    ids: PairedStoreIds<'_>,
) -> bool {
    let database = rbx_reflection_database::get().ok();
    let empty_ids = ids.left.is_empty() && ids.right.is_empty();
    let stable = |name: &str, value: &Value| {
        reconciliation_property_compares(
            database,
            class_name,
            name,
            value,
            left.contains_key(name),
            right.contains_key(name),
        )
    };
    for (name, value) in left {
        let other = right.get(name);
        if empty_ids
            && let Some(other) = other
            && value == other
            && value_trivially_self_equal(value)
        {
            continue;
        }
        if !stable(name, value) {
            continue;
        }
        match other {
            Some(other) if name == "Tags" && tags_equal(value, other) => {}
            Some(other) if solid_fidelities_match(class_name, name, value, other) => {}
            Some(other)
                if hulls_match(name, value, other)
                    && geometry_sources_equal(class_name, left, right) => {}
            Some(other)
                if class_name == "Terrain"
                    && name == "SmoothGrid"
                    && terrain_grids_match(Some(value), Some(other)) => {}
            Some(_)
                if name == "PhysicsGrid"
                    && terrain_physics_caches_match(class_name, left, right) => {}
            Some(other)
                if is_asset_reference_property(class_name, name)
                    && asset_texts_equal(value, other) => {}
            Some(other)
                if reconciliation_values_equal_with_ids(
                    value,
                    other,
                    reconciliation_property_uses_f32(class_name, name, value, other),
                    Some(ids),
                ) => {}
            Some(other)
                if studio_recomputed_values_match(class_name, name, value, other)
                    || byte_colors_match(class_name, name, value, other)
                    || studio_rewritten_values_match(class_name, name, value, other)
                    || cframes_match_when_rederived(value, other) => {}
            None if reconciliation_property_value_is_default(class_name, name, value)
                || clock_gives(class_name, name, value, right) => {}
            _ => return false,
        }
    }
    right.iter().all(|(name, value)| {
        left.contains_key(name)
            || !stable(name, value)
            || reconciliation_property_value_is_default(class_name, name, value)
            || clock_gives(class_name, name, value, left)
    })
}

/// Whether `value` is a `TimeOfDay` that `given` has as `ClockTime` alone, as
/// a place that Rojo built does.
pub(crate) fn clock_gives(
    class_name: &str,
    name: &str,
    value: &Value,
    given: &Map<String, Value>,
) -> bool {
    if (class_name, name) != ("Lighting", "TimeOfDay") || given.contains_key(name) {
        return false;
    }
    let hours = given.get("ClockTime").map(typed_scalar);
    let time = hours.and_then(|hours| crate::bytecode::edit::time_of_day_from_hours(hours).ok());
    time.is_some_and(|time| studio_rewritten_values_match(class_name, name, value, &time))
}

/// Whether two SmoothGrid values hold the same voxels; none is all air.
pub(crate) fn terrain_grids_match(left: Option<&Value>, right: Option<&Value>) -> bool {
    let grid = |value: Option<&Value>| {
        let Some(value) = value else {
            return Some(Vec::new());
        };
        let value = crate::settings::held::resolve(value);
        base64::decode(value.get("base64")?.as_str()?).ok()
    };
    left == right
        || matches!((grid(left), grid(right)), (Some(left), Some(right))
            if crate::editor::native_roots::smooth_grids_match(&left, &right))
}

/// Studio rebuilds Terrain's collision cache after loading voxels. Preserve
/// the stored cache only when both records carry the same voxel grid;
/// absent grids and property-only comparisons provide no such proof.
pub(crate) fn terrain_physics_caches_match(
    class_name: &str,
    left: &Map<String, Value>,
    right: &Map<String, Value>,
) -> bool {
    let binary = |value: &Value| {
        let value = crate::settings::held::resolve(value);
        value.get("_type").and_then(Value::as_str) == Some("BinaryString")
            && value.get("base64").is_some_and(Value::is_string)
    };
    class_name == "Terrain"
        && left
            .get("SmoothGrid")
            .zip(right.get("SmoothGrid"))
            .is_some_and(|(grid, other)| {
                binary(grid) && terrain_grids_match(Some(grid), Some(other))
            })
        && left.get("PhysicsGrid").is_some_and(binary)
        && right.get("PhysicsGrid").is_some_and(binary)
}

/// What a part's collision hull says about its authored fidelity: byte 10 of a
/// version-8 `CSGPHS` blob, or Box for the old BLOCK placeholder. The hull
/// bytes themselves are the engine's and differ from one cook to the next, so
/// two hulls that encode one fidelity compare as equal and a pull keeps the
/// bytes the files have; hulls without a readable code compare by bytes.
pub(crate) fn hull_fidelity_code(value: &Value) -> Option<u8> {
    let value = crate::settings::held::resolve(value);
    let bytes = base64::decode(value.get("base64")?.as_str()?).ok()?;
    if !bytes.starts_with(b"CSGPHS") || bytes.len() < 10 {
        return None;
    }
    let version = u32::from_le_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]);
    if version == 0 && bytes.ends_with(b"BLOCK") {
        return Some(2);
    }
    // Studio 0.745 still cooks version 7 hulls for places saved by older
    // builds; the fidelity byte sits where versions 8 and up keep it.
    (version >= 7 && bytes.len() >= 12).then(|| bytes[10])
}

/// Returns `true` when two finite numbers match under f32 reconciliation tolerance.
#[inline]
pub(crate) fn f32_values_match(a: f64, b: f64) -> bool {
    a == b
        || (a.is_finite()
            && b.is_finite()
            && (a - b).abs() <= 4.0 * f64::from(f32::EPSILON) * a.abs().max(b.abs()).max(1.0))
}

/// Returns `true` when two finite CFrames match under either `reconciliation_values_equal_with_ids`
/// or `cframes_match_when_rederived`.
#[inline]
pub(crate) fn cframes_match_reconciliation(a: &[f64; 12], b: &[f64; 12]) -> bool {
    if a.iter().chain(b.iter()).any(|v| !v.is_finite()) {
        return false;
    }
    let pos_ok = (0..3)
        .all(|i| f32_values_match(a[i], b[i]) || (a[i] - b[i]).abs() <= CFRAME_POSITION_NOISE);
    if !pos_ok {
        return false;
    }
    let rot_tol = CFRAME_ROTATION_EPSILON.max(CFRAME_ROTATION_NOISE);
    if (3..12).all(|i| (a[i] - b[i]).abs() <= rot_tol) {
        return true;
    }
    if !(0..3).all(|i| (a[i] - b[i]).abs() <= CFRAME_POSITION_NOISE) {
        return false;
    }
    let (Some(rot_a), Some(rot_b)) = (rederived_rotation(a), rederived_rotation(b)) else {
        return false;
    };
    (third_axis_rewritten(a, &rot_a) || third_axis_rewritten(b, &rot_b))
        && rot_a
            .iter()
            .zip(&rot_b)
            .all(|(x, y)| (x - y).abs() <= CFRAME_ROTATION_NOISE)
}
/// Values Studio issues itself and rewrites on every save or load: the
/// packed texture asset of a SurfaceAppearance (a new `rbxassetid://` each
/// time it repacks) and a union's triangle count (recounted when its mesh
/// loads). Two issued values are one authored state; an empty pack is not.
fn studio_recomputed_values_match(
    class_name: &str,
    name: &str,
    left: &Value,
    right: &Value,
) -> bool {
    match (class_name, name) {
        ("SurfaceAppearance", "TexturePack") => [left, right].iter().all(|value| {
            value
                .as_str()
                .is_some_and(|text| text.starts_with("rbxassetid://") && text.len() > 13)
        }),
        ("UnionOperation" | "NegateOperation" | "IntersectOperation", "TriangleCount") => {
            left.is_number() && right.is_number()
        }
        _ => false,
    }
}

/// Values Studio rewrites while loading a place, or that an older store spells
/// otherwise, so that the saved form and Studio's are one value: no edit can be
/// told apart from the rewrite.
pub(crate) fn studio_rewritten_values_match(
    class_name: &str,
    name: &str,
    left: &Value,
    right: &Value,
) -> bool {
    match (class_name, name) {
        // Studio states the clock within one day: a saved "-10:35:20" loads
        // as 13:24:40.
        ("Lighting", "TimeOfDay") => match (
            left.as_str().and_then(time_of_day_seconds),
            right.as_str().and_then(time_of_day_seconds),
        ) {
            (Some(left), Some(right)) => left == right,
            _ => false,
        },
        // It holds the angle of a half turn as -180 degrees.
        ("DragDetector", "Orientation") => ["x", "y", "z"].iter().all(|axis| {
            let turns = [left, right].map(|value| Some(value.get(axis)?.as_f64()? / 360.0));
            matches!(turns, [Some(one), Some(other)]
                if (one - other - (one - other).round()).abs() < 1e-6)
        }),
        ("AnimationRigData", _) => rig_tables_match(left, right),
        ("LocalizationTable", "Contents") => {
            crate::project::localization::same_entries(left, right)
        }
        ("HumanoidDescription", "EmotesDataInternal" | "EquippedEmotesDataInternal") => {
            emote_tables_equal(left, right)
        }
        ("HumanoidDescription", name) if name.ends_with("Accessory") => {
            accessory_lists_match(left, right)
        }
        _ => numbered_items_match(class_name, name, left, right),
    }
}

/// The seconds past midnight a `TimeOfDay` text states: hours, minutes and
/// seconds separated by colons, a leading minus counting back from midnight,
/// and any overflow wrapping around the day as Studio wraps it.
pub(crate) fn time_of_day_seconds(text: &str) -> Option<f64> {
    let text = text.trim();
    let (negative, body) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let mut parts = body.split(':').map(|part| part.trim().parse::<f64>().ok());
    let hours = parts.next()??;
    let minutes = parts.next().unwrap_or(Some(0.0))?;
    let seconds = parts.next().unwrap_or(Some(0.0))?;
    if parts.next().is_some() {
        return None;
    }
    let total = hours * 3600.0 + minutes * 60.0 + seconds;
    let total = if negative { -total } else { total };
    total.is_finite().then(|| total.rem_euclid(86_400.0))
}

/// A `TimeOfDay` text as Studio keeps it: `HH:MM:SS` within one day.
pub(crate) fn canonical_time_of_day(text: &str) -> Option<String> {
    let seconds = time_of_day_seconds(text)?.round() as i64 % 86_400;
    Some(format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds % 3600 / 60,
        seconds % 60
    ))
}

/// Studio regenerates every AnimationRigData table when it loads a rig (the
/// version word that leads each one and the transforms it recomputes), and no
/// plugin API writes one, so two tables are the engine's single value.
fn rig_tables_match(left: &Value, right: &Value) -> bool {
    [left, right]
        .iter()
        .all(|value| value.get("_type").and_then(Value::as_str) == Some("BinaryString"))
}

/// A HumanoidDescription's accessory lists name the same asset ids in
/// whichever order Studio last wrote them.
fn accessory_lists_match(left: &Value, right: &Value) -> bool {
    match (accessory_ids(left), accessory_ids(right)) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

fn accessory_ids(value: &Value) -> Option<Vec<&str>> {
    let mut ids = value
        .as_str()?
        .split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .collect::<Vec<_>>();
    ids.sort_unstable();
    Some(ids)
}

/// A HumanoidDescription's emote tables name the same entries in whichever
/// order Studio last wrote them.
fn emote_tables_equal(left: &Value, right: &Value) -> bool {
    match (emote_entries(left), emote_entries(right)) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

fn emote_entries(value: &Value) -> Option<Vec<&str>> {
    let mut entries = value
        .as_str()?
        .split('\\')
        .filter(|entry| !entry.is_empty())
        .collect::<Vec<_>>();
    entries.sort_unstable();
    Some(entries)
}

/// Studio keeps a saved rotation's first two axes and re-derives the third
/// from them, so a matrix saved with a mirrored or skewed third axis loads as
/// the matrix those two axes span. A matrix whose third axis already is that
/// one is compared as saved, so an edit of a few millionths still counts.
fn cframes_match_when_rederived(left: &Value, right: &Value) -> bool {
    let components = |value: &Value| -> Option<[f64; 12]> {
        if value.get("_type").and_then(Value::as_str) != Some("CFrame") {
            return None;
        }
        let values = value.get("components")?.as_array()?;
        if values.len() != 12 {
            return None;
        }
        let mut out = [0.0; 12];
        for (slot, value) in out.iter_mut().zip(values) {
            *slot = value.as_f64().filter(|value| value.is_finite())?;
        }
        Some(out)
    };
    let (Some(left), Some(right)) = (components(left), components(right)) else {
        return false;
    };
    let (Some(left_rotation), Some(right_rotation)) =
        (rederived_rotation(&left), rederived_rotation(&right))
    else {
        return false;
    };
    (third_axis_rewritten(&left, &left_rotation) || third_axis_rewritten(&right, &right_rotation))
        && left[..3]
            .iter()
            .zip(&right[..3])
            .all(|(a, b)| (a - b).abs() <= CFRAME_POSITION_NOISE)
        && left_rotation
            .iter()
            .zip(&right_rotation)
            .all(|(a, b)| (a - b).abs() <= CFRAME_ROTATION_NOISE)
}

/// Whether a saved matrix's third axis is far from the one its first two
/// axes span: a mirrored axis is two units away, float drift and small edits
/// stay within millionths.
fn third_axis_rewritten(components: &[f64; 12], rederived: &[f64; 9]) -> bool {
    const REWRITTEN_AXIS_DISTANCE: f64 = 1e-3;
    [5, 8, 11].iter().zip([2, 5, 8]).any(|(saved, derived)| {
        (components[*saved] - rederived[derived]).abs() > REWRITTEN_AXIS_DISTANCE
    })
}

/// The rotation Studio builds from a saved matrix: the first axis
/// normalized, the second made perpendicular to it, the third their cross
/// product; row-major like the saved components.
fn rederived_rotation(components: &[f64; 12]) -> Option<[f64; 9]> {
    let column = |index: usize| {
        [
            components[3 + index],
            components[6 + index],
            components[9 + index],
        ]
    };
    let normalize = |v: [f64; 3]| -> Option<[f64; 3]> {
        let length = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        (length > 1e-9).then(|| [v[0] / length, v[1] / length, v[2] / length])
    };
    let x = normalize(column(0))?;
    let up = column(1);
    let along = x[0] * up[0] + x[1] * up[1] + x[2] * up[2];
    let y = normalize([
        up[0] - x[0] * along,
        up[1] - x[1] * along,
        up[2] - x[2] * along,
    ])?;
    let z = [
        x[1] * y[2] - x[2] * y[1],
        x[2] * y[0] - x[0] * y[2],
        x[0] * y[1] - x[1] * y[0],
    ];
    Some([x[0], y[0], z[0], x[1], y[1], z[1], x[2], y[2], z[2]])
}

/// A font value, typed or spelled by its fields alone as stores keep it.
fn is_font_value(value: &Map<String, Value>) -> bool {
    match value.get("_type").and_then(Value::as_str) {
        Some(type_name) => type_name == "Font",
        None => {
            value.len() <= 4
                && ["family", "weight", "style"]
                    .iter()
                    .all(|field| value.get(*field).is_some_and(Value::is_string))
        }
    }
}

/// The fields of a font value that are the font: Studio's cached face file
/// is its own lookup and changes from one build to the next.
fn authored_font_fields(font: &Map<String, Value>) -> impl Iterator<Item = (&String, &Value)> {
    font.iter()
        .filter(|(name, _)| !matches!(name.as_str(), "cachedFaceId" | "_type"))
}

/// Hulls that say the same thing: both encode one fidelity, or one is the
/// box placeholder Studio writes before a mesh has cooked, which the engine
/// replaces by the cooked hull of that very mesh once it loads.
fn hulls_match(name: &str, left: &Value, right: &Value) -> bool {
    name == crate::rbx::encode::COLLISION_HULL_PROPERTY
        && (hull_is_placeholder(left)
            || hull_is_placeholder(right)
            || match (hull_fidelity(left), hull_fidelity(right)) {
                (Some(left), Some(right)) => left == right,
                // A hull in a format whose fidelity cannot be read (version 6
                // from older saves) is still the engine's cook of the same
                // mesh; nothing authored can differ between two of them.
                _ => is_cooked_hull(left) && is_cooked_hull(right),
            })
}

/// The fidelity a hull record states: a `CollisionHullFidelity` marker the
/// first comparison stands in for a readable hull, or the hull's own byte.
fn hull_fidelity(value: &Value) -> Option<u8> {
    if value.get("_type").and_then(Value::as_str) == Some("CollisionHullFidelity") {
        return value
            .get("code")
            .and_then(Value::as_u64)
            .and_then(|code| u8::try_from(code).ok());
    }
    hull_fidelity_code(value)
}

fn is_cooked_hull(value: &Value) -> bool {
    let value = crate::settings::held::resolve(value);
    value.get("_type").and_then(Value::as_str) == Some("CollisionHullFidelity")
        || value
            .get("base64")
            .and_then(Value::as_str)
            .and_then(|text| base64::decode(text).ok())
            .is_some_and(|bytes| bytes.starts_with(b"CSGPHS") && bytes.len() >= 10)
}

/// The engine reports a solid operation's fidelity as Box while its mesh is
/// a placeholder and as Default once its hull is cooked, and honours neither
/// write; the two are one authored value. Hull and PreciseConvexDecomposition
/// stay real choices.
fn solid_fidelities_match(class_name: &str, name: &str, left: &Value, right: &Value) -> bool {
    fn box_or_default(value: &Value) -> bool {
        match value.get("name").and_then(Value::as_str) {
            Some(name) => matches!(name, "Box" | "Default"),
            None => matches!(value.get("value").and_then(Value::as_u64), Some(0 | 2)),
        }
    }
    name == "CollisionFidelity"
        && crate::rbx::encode::is_solid_model_operation(class_name)
        && box_or_default(left)
        && box_or_default(right)
}

/// A hull is cooked from the mesh an instance names or carries; two hulls
/// compare by fidelity only while both records hold the same mesh: the asset
/// selectors and, for a solid operation, its CSG tree and mesh data.
fn geometry_sources_equal(
    class_name: &str,
    left: &Map<String, Value>,
    right: &Map<String, Value>,
) -> bool {
    let hull = crate::rbx::encode::COLLISION_HULL_PROPERTY;
    ["MeshId", "MeshContent", "AssetId"]
        .iter()
        .copied()
        .chain(
            crate::rbx::encode::engine_geometry_properties(class_name)
                .iter()
                .copied()
                .filter(|name| *name != hull && *name != "AeroMeshData"),
        )
        .all(|name| {
            reconciliation_property_values_equal(class_name, name, left.get(name), right.get(name))
        })
}

pub(crate) fn hull_is_placeholder(value: &Value) -> bool {
    crate::settings::held::resolve(value)
        .get("base64")
        .and_then(Value::as_str)
        .and_then(|text| base64::decode(text).ok())
        .is_some_and(|bytes| {
            bytes.starts_with(b"CSGPHS")
                && bytes.len() >= 10
                && u32::from_le_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]) == 0
                && bytes.ends_with(b"BLOCK")
        })
}

/// Tags are a set: Studio and the store may list them in any order.
fn tags_equal(left: &Value, right: &Value) -> bool {
    let (Some(left), Some(right)) = (left.as_array(), right.as_array()) else {
        return false;
    };
    let mut left: Vec<&str> = left.iter().filter_map(Value::as_str).collect();
    let mut right: Vec<&str> = right.iter().filter_map(Value::as_str).collect();
    left.sort_unstable();
    left.dedup();
    right.sort_unstable();
    right.dedup();
    left == right
}

/// Asset references spell one asset several ways (`rbxassetid://N`,
/// `http://www.roblox.com/asset/?id=N`, `https://...`); Studio hands back the
/// long form for a short one it was given. Only a whole reference in one of
/// those exact forms is rewritten; anything else compares as written.
pub(crate) fn canonical_asset_text(text: &str) -> std::borrow::Cow<'_, str> {
    static FORMS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let forms = FORMS.get_or_init(|| {
        regex::Regex::new(
            r"(?i)^\s*(?:rbxassetid://|https?://(?:www\.)?roblox\.com/asset/?\?id=)(\d+)(\?.*|&.*)?\s*$",
        )
        .expect("asset reference pattern")
    });
    match forms.captures(text) {
        Some(captures) => std::borrow::Cow::Owned(format!(
            "rbxassetid://{}{}",
            &captures[1],
            captures
                .get(2)
                .map_or("", |suffix| suffix.as_str().trim_end())
        )),
        None => std::borrow::Cow::Borrowed(text),
    }
}

/// Properties whose string value names an asset, by reflection type or by
/// the names Studio uses for the Content mirrors the database may not know.
pub(crate) fn is_asset_reference_property(class_name: &str, name: &str) -> bool {
    if let Ok(database) = rbx_reflection_database::get()
        && let Some(descriptor) =
            crate::rbx::encode::rbx_property_descriptor(database, class_name, name)
        && let rbx_reflection::DataType::Value(kind) = &descriptor.data_type
    {
        return matches!(kind, RbxVariantType::Content | RbxVariantType::ContentId);
    }
    name.ends_with("Content")
        || matches!(
            name,
            "TextureId" | "TextureID" | "MeshId" | "SoundId" | "Image" | "Texture"
        )
}

fn asset_texts_equal(left: &Value, right: &Value) -> bool {
    let (left, right) = (typed_scalar(left), typed_scalar(right));
    match (left.as_str(), right.as_str()) {
        (Some(left), Some(right)) => canonical_asset_text(left) == canonical_asset_text(right),
        _ => false,
    }
}

pub(crate) fn reconciliation_values_map_equal(
    left: &Map<String, Value>,
    right: &Map<String, Value>,
) -> bool {
    reconciliation_store_values_map_equal(None, left, right)
}

/// `reconciliation_values_map_equal` for two records of the store of
/// `service`, as `reconciliation_store_maps_equal` compares properties.
pub(crate) fn reconciliation_store_values_map_equal(
    service: Option<&str>,
    left: &Map<String, Value>,
    right: &Map<String, Value>,
) -> bool {
    let no_ids = AHashMap::new();
    let ids = PairedStoreIds {
        service,
        left: &no_ids,
        right: &no_ids,
    };
    reconciliation_values_map_equal_with_ids(left, right, ids)
}

// Studio writes RBX_ attributes for itself (reimport ids, migration markers)
// and drops them from synced writes, so they never take part in equivalence.
pub(crate) fn is_engine_managed_attribute(name: &str) -> bool {
    name.starts_with("RBX_")
}

fn reconciliation_values_map_equal_with_ids(
    left: &Map<String, Value>,
    right: &Map<String, Value>,
    ids: PairedStoreIds<'_>,
) -> bool {
    let authored = |(name, _): &(&String, &Value)| !is_engine_managed_attribute(name);
    left.iter().filter(authored).count() == right.iter().filter(authored).count()
        && left.iter().filter(authored).all(|(name, value)| {
            right.get(name).is_some_and(|other| {
                reconciliation_values_equal_with_ids(value, other, false, Some(ids))
            })
        })
}

#[inline]
fn value_has_large_payload(value: &Value) -> bool {
    match value {
        Value::String(text) => text.len() > 256,
        Value::Object(map) => {
            map.len() == 2
                && map
                    .get("base64")
                    .and_then(Value::as_str)
                    .is_some_and(|text| text.len() > 256)
        }
        _ => false,
    }
}

fn reconciliation_identity_maps_equal_hint(
    left: &Map<String, Value>,
    right: &Map<String, Value>,
    ignore_transient_properties: bool,
    left_no_refs: bool,
    right_no_refs: bool,
) -> bool {
    let mut left_iter = left.iter().filter(|(name, value)| {
        (!ignore_transient_properties || property_name_is_stable_no_ref(name, value))
            && (left_no_refs || !reconciliation_value_contains_reference(value))
    });
    let mut right_iter = right.iter().filter(|(name, value)| {
        (!ignore_transient_properties || property_name_is_stable_no_ref(name, value))
            && (right_no_refs || !reconciliation_value_contains_reference(value))
    });
    let mut deferred: [(&Value, &Value); 4] = [(&Value::Null, &Value::Null); 4];
    let mut deferred_len = 0usize;
    loop {
        match (left_iter.next(), right_iter.next()) {
            (Some((lk, lv)), Some((rk, rv))) => {
                if lk != rk {
                    return false;
                }
                if deferred_len < deferred.len()
                    && (value_has_large_payload(lv) || value_has_large_payload(rv))
                {
                    deferred[deferred_len] = (lv, rv);
                    deferred_len += 1;
                } else if !reconciliation_values_equal(lv, rv, false) {
                    return false;
                }
            }
            (None, None) => break,
            _ => return false,
        }
    }
    for &(lv, rv) in &deferred[..deferred_len] {
        if !reconciliation_values_equal(lv, rv, false) {
            return false;
        }
    }
    true
}

pub(crate) fn identity_value_is_stable(
    name: &str,
    value: &Value,
    ignore_transient_properties: bool,
) -> bool {
    (!ignore_transient_properties || property_name_is_stable_no_ref(name, value))
        && !reconciliation_value_contains_reference(value)
}

pub(crate) fn reconciliation_value_contains_reference(value: &Value) -> bool {
    match value {
        Value::Array(values) => values.iter().any(|value| {
            matches!(value, Value::Array(_) | Value::Object(_))
                && reconciliation_value_contains_reference(value)
        }),
        Value::Object(object) => object.iter().any(|(key, value)| match key.as_str() {
            "_type" => {
                value.as_str() == Some("Ref")
                    || (matches!(value, Value::Array(_) | Value::Object(_))
                        && reconciliation_value_contains_reference(value))
            }
            "settingsId" | "instanceId" | "instanceIndex" => true,
            _ => {
                matches!(value, Value::Array(_) | Value::Object(_))
                    && reconciliation_value_contains_reference(value)
            }
        }),
        _ => false,
    }
}

pub(crate) fn reconciliation_values_equal(left: &Value, right: &Value, approximate: bool) -> bool {
    reconciliation_values_equal_with_ids(left, right, approximate, None)
}

/// `reconciliation_values_equal` for two values an instance of the store of
/// `service` holds.
fn reconciliation_store_values_equal(
    service: Option<&str>,
    left: &Value,
    right: &Value,
    approximate: bool,
) -> bool {
    let no_ids = AHashMap::new();
    let ids = service.map(|service| PairedStoreIds {
        service: Some(service),
        left: &no_ids,
        right: &no_ids,
    });
    reconciliation_values_equal_with_ids(left, right, approximate, ids)
}

/// Stores written by older model imports keep scalars typed, as
/// `{"_type":"Float32","value":n}` or `{"_type":"Content","value":"..."}`;
/// pulls store the plain number or string.
fn typed_scalar(value: &Value) -> &Value {
    let Some(object) = value.as_object() else {
        return value;
    };
    let inner = object.get("value");
    match object.get("_type").and_then(Value::as_str) {
        Some("Int32" | "Int64" | "Float32" | "Float64") => inner.filter(|inner| inner.is_number()),
        Some("Content" | "ContentId") => inner.filter(|inner| inner.is_string()),
        _ => None,
    }
    .unwrap_or(value)
}

/// Bridge-shaped values wrap the type as the only key (`{"NumberSequence":
/// {...}}`, `{"Ref": {...}}`, `{"BrickColor": n}`) and spell colour keypoints
/// as arrays; stores merged from such exports carry them verbatim.
fn canonical_wrapped_value(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    if object.len() == 1 {
        for type_name in ["NumberSequence", "ColorSequence"] {
            if let Some(sequence) = object.get(type_name) {
                let normalized =
                    crate::editor::review::normalize_editor_sequence_value(sequence, type_name);
                return (normalized != *value).then_some(normalized);
            }
        }
        if let Some(reference) = object.get("Ref").and_then(Value::as_object) {
            let mut out = reference.clone();
            out.insert("_type".to_string(), Value::String("Ref".to_string()));
            return Some(Value::Object(out));
        }
        if let Some(number) = object.get("BrickColor")
            && number.is_number()
        {
            return Some(serde_json::json!({"_type": "BrickColor", "number": number}));
        }
        return None;
    }
    if let Some(type_name @ ("NumberSequence" | "ColorSequence")) =
        object.get("_type").and_then(Value::as_str)
    {
        let normalized = crate::editor::review::normalize_editor_sequence_value(value, type_name);
        return (normalized != *value).then_some(normalized);
    }
    None
}

#[inline]
fn reconciliation_numbers_equal(
    left: &serde_json::Number,
    right: &serde_json::Number,
    approximate: bool,
) -> bool {
    if !approximate {
        return exact_json_numbers_equal(left, right);
    }
    let (Some(left), Some(right)) = (left.as_f64(), right.as_f64()) else {
        return left == right;
    };
    left == right
        || left.is_finite()
            && right.is_finite()
            && (left - right).abs()
                <= 4.0 * f64::from(f32::EPSILON) * left.abs().max(right.abs()).max(1.0)
}

fn reconciliation_values_equal_with_ids(
    left: &Value,
    right: &Value,
    approximate: bool,
    ids: Option<PairedStoreIds<'_>>,
) -> bool {
    match (left, right) {
        (Value::Null, Value::Null) => return true,
        (Value::Bool(left), Value::Bool(right)) => return left == right,
        (Value::String(left), Value::String(right)) => return left == right,
        (Value::Number(left), Value::Number(right)) => {
            return reconciliation_numbers_equal(left, right, approximate);
        }
        (Value::Object(lo), Value::Object(ro))
            if lo.len() == 2
                && ro.len() == 2
                && let (Some(lid), Some(rid)) = (
                    crate::settings::held::handle_id(lo),
                    crate::settings::held::handle_id(ro),
                )
                && lid == rid =>
        {
            return true;
        }
        _ => {}
    }
    // Two handles of one payload hold one value; any other pair compares
    // as the payloads they stand for.
    let held = (
        crate::settings::held::resolve(left),
        crate::settings::held::resolve(right),
    );
    if held.0.same_payload(&held.1) {
        return true;
    }
    let (left, right): (&Value, &Value) = (&held.0, &held.1);
    let (left, right) = (typed_scalar(left), typed_scalar(right));
    let canonical = (
        canonical_wrapped_value(left),
        canonical_wrapped_value(right),
    );
    let (left, right) = (
        canonical.0.as_ref().unwrap_or(left),
        canonical.1.as_ref().unwrap_or(right),
    );
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => {
            reconciliation_numbers_equal(left, right, approximate)
        }
        // A capture has the text of a property newer than the reflection data
        // as its bytes.
        (Value::String(text), Value::Object(bytes))
        | (Value::Object(bytes), Value::String(text)) => {
            bytes.get("_type").and_then(Value::as_str) == Some("BinaryString")
                && bytes.get("base64").and_then(Value::as_str)
                    == Some(base64::encode(text).as_str())
        }
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left.iter().zip(right).all(|(left, right)| {
                    reconciliation_values_equal_with_ids(left, right, approximate, ids)
                })
        }
        (Value::Object(left), Value::Object(right)) => {
            let type_name = left.get("_type").and_then(Value::as_str);
            if type_name == Some("Ref") && right.get("_type").and_then(Value::as_str) == type_name {
                let left_id = left
                    .get("settingsId")
                    .or_else(|| left.get("instanceId"))
                    .and_then(Value::as_str);
                let right_id = right
                    .get("settingsId")
                    .or_else(|| right.get("instanceId"))
                    .and_then(Value::as_str);
                if let (Some(left_id), Some(right_id)) = (left_id, right_id) {
                    // Settings ids are unique within one store only, and the
                    // path's service says which store an id is of: the same
                    // id under two services names two instances. A reference
                    // without a path is one of the store that holds it.
                    let own_service = ids.and_then(|ids| ids.service);
                    let left_service = reference_path_service(left).or(own_service);
                    let right_service = reference_path_service(right).or(own_service);
                    if let (Some(left_service), Some(right_service)) = (left_service, right_service)
                        && left_service != right_service
                    {
                        return false;
                    }
                    let positions = ids
                        .filter(|ids| ids.hold(left_service) && ids.hold(right_service))
                        .and_then(|ids| ids.left.get(left_id).zip(ids.right.get(right_id)));
                    return match positions {
                        Some((left, right)) => left == right,
                        None => left_id == right_id,
                    };
                }
                let left_path = (left.get("pathSegments"), left.get("pathOrdinals"));
                let right_path = (right.get("pathSegments"), right.get("pathOrdinals"));
                if left_path.0.is_some() && left_path == right_path {
                    return true;
                }
            }
            if type_name == Some("EnumItem")
                && right.get("_type").and_then(Value::as_str) == type_name
            {
                let enum_types_match = match (
                    left.get("enumType").and_then(Value::as_str),
                    right.get("enumType").and_then(Value::as_str),
                ) {
                    (Some(left), Some(right)) => {
                        strip_enum_prefix(left) == strip_enum_prefix(right)
                    }
                    _ => true,
                };
                // A store written before the reflection database knew an enum
                // keeps the item's number as its name.
                let enum_number = |value: &Map<String, Value>| {
                    value.get("value").and_then(Value::as_u64).or_else(|| {
                        value
                            .get("name")
                            .and_then(Value::as_str)
                            .and_then(|name| name.parse::<u64>().ok())
                    })
                };
                let values_match = match (enum_number(left), enum_number(right)) {
                    (Some(left), Some(right)) => left == right,
                    _ => false,
                };
                let names_match = match (
                    left.get("name").and_then(Value::as_str),
                    right.get("name").and_then(Value::as_str),
                ) {
                    (Some(left), Some(right)) => left == right,
                    _ => false,
                };
                return enum_types_match && (values_match || names_match);
            }
            if is_font_value(left) && is_font_value(right) {
                return authored_font_fields(left).count() == authored_font_fields(right).count()
                    && authored_font_fields(left).all(|(name, value)| {
                        right.get(name).is_some_and(|other| {
                            reconciliation_values_equal_with_ids(value, other, approximate, ids)
                        })
                    });
            }
            let approximate = approximate || type_name.is_some_and(reconciliation_value_uses_f32);
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right.iter())
                    .all(|((name, value), (other_name, other))| {
                        if name != other_name {
                            return false;
                        }
                        if type_name == Some("CFrame") && name == "components" {
                            let (Some(left), Some(right)) = (value.as_array(), other.as_array())
                            else {
                                return false;
                            };
                            return left.len() == 12
                                && right.len() == 12
                                && left.iter().zip(right).enumerate().all(
                                    |(index, (left, right))| {
                                        let (Some(a), Some(b)) = (left.as_f64(), right.as_f64())
                                        else {
                                            return left == right
                                                && nonfinite_float_from_json(left).is_some();
                                        };
                                        a.is_finite()
                                            && b.is_finite()
                                            && if index < 3 {
                                                reconciliation_values_equal(left, right, true)
                                                    || (a - b).abs() <= CFRAME_POSITION_NOISE
                                            } else {
                                                (a - b).abs()
                                                    <= CFRAME_ROTATION_EPSILON
                                                        .max(CFRAME_ROTATION_NOISE)
                                            }
                                    },
                                );
                        }
                        if type_name == Some("Ref")
                            && matches!(name.as_str(), "settingsId" | "instanceId")
                        {
                            let (Some(left), Some(right)) = (value.as_str(), other.as_str()) else {
                                return value == other;
                            };
                            return match (
                                ids.and_then(|ids| ids.left.get(left)),
                                ids.and_then(|ids| ids.right.get(right)),
                            ) {
                                (Some(left), Some(right)) => left == right,
                                (None, None) => left == right,
                                _ => false,
                            };
                        }
                        let approximate = approximate
                            && !matches!(
                                (type_name, name.as_str()),
                                (Some("UDim"), "offset") | (Some("UDim2"), "xOffset" | "yOffset")
                            );
                        reconciliation_values_equal_with_ids(value, other, approximate, ids)
                    })
        }
        _ => left == right,
    }
}

fn exact_json_numbers_equal(left: &serde_json::Number, right: &serde_json::Number) -> bool {
    if left == right {
        return true;
    }
    let (float, integer) = if left.is_f64() && !right.is_f64() {
        (left, right)
    } else if right.is_f64() && !left.is_f64() {
        (right, left)
    } else {
        return false;
    };
    let integer = integer
        .as_i64()
        .map(i128::from)
        .or_else(|| integer.as_u64().map(i128::from));
    float.as_f64().is_some_and(|value| {
        value.is_finite() && value.fract() == 0.0 && integer == Some(value as i128)
    })
}

fn reconciliation_value_uses_f32(type_name: &str) -> bool {
    matches!(
        type_name,
        "CFrame"
            | "Color3"
            | "ColorSequence"
            | "NumberRange"
            | "NumberSequence"
            | "PhysicalProperties"
            | "Ray"
            | "Rect"
            | "Region3"
            | "UDim"
            | "UDim2"
            | "Vector2"
            | "Vector3"
    )
}

pub(crate) fn reconciliation_property_is_derived(name: &str) -> bool {
    // Studio recomputes the World* fields from the local ones, flips the
    // migration flags itself while loading a tree, caches a model's mesh
    // bounds after insertion, counts a MeshPart's vertices and integrates a
    // mesh's mass properties once its mesh has loaded, and refreshes a
    // WeldConstraint's cached offset from its parts, so none of them can be
    // authored through a sync.
    SHAPE_MEASURES.contains(&name)
        || matches!(
            name,
            "WorldCFrame"
                | "WorldPosition"
                | "WorldOrientation"
                | "WorldAxis"
                | "WorldSecondaryAxis"
                | "InertiaMigrated"
                | "NeedsPivotMigration"
                | "ModelMeshCFrame"
                | "ModelMeshSize"
                | "ModelMeshData"
                | "SlimNormalizationData"
                | "CanvasPosition"
                | "VertexCount"
                | "CFrame0"
        )
}

// Studio's TextScaled setter turns TextWrapped on and keeps it on, so a saved
// TextWrapped=false next to TextScaled=true cannot survive a Studio write.
pub(crate) fn reconciliation_property_is_forced(
    name: &str,
    properties: &Map<String, Value>,
) -> bool {
    name == "TextWrapped" && properties.get("TextScaled") == Some(&Value::Bool(true))
}

/// Whether the stored values carry a TextWrapped that Studio would override:
/// off, or not stored at all, which reads as the class default, off.
pub(crate) fn forced_property_differs(properties: &Map<String, Value>) -> bool {
    properties.get("TextScaled") == Some(&Value::Bool(true))
        && properties.get("TextWrapped") != Some(&Value::Bool(true))
}

/// Gives a forced property the value Studio keeps, so the store and the
/// place agree after a push.
pub(crate) fn settle_forced_properties(properties: &mut Map<String, Value>) {
    if forced_property_differs(properties) {
        properties.insert("TextWrapped".to_string(), Value::Bool(true));
    }
}

// Reflection defaults are keyed by the logical name; a serialized alias such as
// GuiObject.Sink only reaches its default through the logical InputSink.
pub(crate) fn reflection_default_settings_value(
    database: &rbx_reflection::ReflectionDatabase<'_>,
    class_name: &str,
    name: &str,
) -> Option<Value> {
    let class = database.classes.get(class_name)?;
    let descriptor = rbx_model_property_descriptor(database, class_name, name);
    let default = database.find_default_property(class, name).or_else(|| {
        let serialized_name = descriptor.map(|descriptor| descriptor.name)?;
        (serialized_name != name)
            .then(|| database.find_default_property(class, serialized_name))
            .flatten()
    })?;
    rbx_variant_to_settings_json(
        default,
        descriptor,
        database,
        &BytecodeModelImportRefs::default(),
    )
}

/// Whether Studio gives this value to a service that a place file lacks.
pub(crate) fn is_value_of_new_service(class_name: &str, name: &str, value: &Value) -> bool {
    let Ok(database) = rbx_reflection_database::get() else {
        return false;
    };
    (values_of_new_service(class_name).iter())
        .filter(|(given, _)| *given == name)
        .filter_map(|(_, given)| {
            let descriptor = rbx_model_property_descriptor(database, class_name, name);
            let refs = BytecodeModelImportRefs::default();
            rbx_variant_to_settings_json(given, descriptor, database, &refs)
        })
        .any(|given| reconciliation_values_equal(value, &given, false))
}

pub(crate) fn reconciliation_property_is_metadata(name: &str, value: &Value) -> bool {
    // Copies receive engine-owned identities/history; these are not write targets.
    // Keep the captured fields on disk. Structural IDs and Ref targets are compared
    // separately, so excluding these values does not hide lost instance references.
    matches!(name, "CurrentCamera" | "UniqueId" | "HistoryId")
        || name == "Source" && value.as_str() == Some(EXTERNAL_SOURCE_MARKER)
}

pub(crate) fn reconciliation_property_value<'a>(
    properties: &'a Map<String, Value>,
    name: &str,
) -> Option<&'a Value> {
    properties
        .get(name)
        .filter(|value| !reconciliation_property_is_metadata(name, value))
}

// A Decal's ColorMapContent is the engine's view of TextureContent: Studio
// reports it and captures reconstruct it, but it is never authored separately.
pub(crate) fn reconciliation_property_is_engine_mirror(
    database: &rbx_reflection::ReflectionDatabase<'_>,
    class_name: &str,
    name: &str,
) -> bool {
    name == "ColorMapContent"
        && crate::rbx::decode::rbx_reflection_class_is_a(database, class_name, "Decal")
}

/// The one rule for whether a property takes part in comparing a Studio
/// record with a file record. Equivalence, retention reporting and the merge
/// driver all ask this, so a value never counts as equal in one place and
/// different in another.
pub(crate) fn reconciliation_property_compares(
    database: Option<&rbx_reflection::ReflectionDatabase<'_>>,
    class_name: &str,
    name: &str,
    value: &Value,
    left_has: bool,
    right_has: bool,
) -> bool {
    !reconciliation_property_is_engine_state(database, class_name, name, value)
        && (left_has && right_has
            || !reconciliation_property_is_unknown_when_absent(database, class_name, name))
}

/// Engine-owned values: identities, migration flags, caches the engine
/// recomputes on load, mirrors of another property and service fields Studio
/// never exposes. They are neither authored nor retained through a sync.
pub(crate) fn reconciliation_property_is_engine_state(
    database: Option<&rbx_reflection::ReflectionDatabase<'_>>,
    class_name: &str,
    name: &str,
    value: &Value,
) -> bool {
    reconciliation_property_is_metadata(name, value)
        || reconciliation_property_is_always_engine_state(database, class_name, name)
}

/// The same for a property that is engine state whatever it holds. No
/// comparison ever looks at one, so a digest of what an instance holds
/// leaves it out.
pub(crate) fn reconciliation_property_is_always_engine_state(
    database: Option<&rbx_reflection::ReflectionDatabase<'_>>,
    class_name: &str,
    name: &str,
) -> bool {
    name == "ScriptGuid"
        || name == "HistoryId"
        || reconciliation_property_is_derived(name)
        // The engine sets a WeldConstraint's State from whether its parts are
        // currently joined; a recreated weld settles to another value.
        || class_name == "WeldConstraint" && name == "State"
        // Workspace.InsertPoint is transient editor insertion state: reflection
        // marks it DoesNotSerialize and pushes already leave it alone.
        || class_name == "Workspace" && name == "InsertPoint"
        // Whether the chat has shown its hint about translation. Studio sets
        // it by itself once a place is open.
        || class_name == "TextChatService" && name == "ChatTranslationFTUXShown"
        // The deprecated numeric id is the engine's per-place index of the
        // CollisionGroup name; a copy placed in another place gets another id.
        || name == "CollisionGroupId"
        || database.is_some_and(|database| {
            reconciliation_property_is_engine_mirror(database, class_name, name)
        })
}

// Scripts cannot read a NotScriptable property, so a capture that lacks one
// says nothing about its value.
// Audio attenuation curves are not scriptable, but the plugin reads and
// writes them through Get/SetDistanceAttenuation and Get/SetAngleAttenuation.
pub(crate) fn plugin_accesses_property_natively(
    database: &rbx_reflection::ReflectionDatabase<'_>,
    class_name: &str,
    name: &str,
) -> bool {
    matches!(name, "DistanceAttenuation" | "AngleAttenuation")
        && (crate::rbx::decode::rbx_reflection_class_is_a(database, class_name, "AudioEmitter")
            || crate::rbx::decode::rbx_reflection_class_is_a(database, class_name, "AudioListener"))
}

/// Values that the plugin sets through functions of the class, as the keys of a
/// curve, and reads back there. They are saved in a form of Studio's own, so a
/// capture of the plugin alone has those of the last sync (`keep_unread`).
pub(crate) fn plugin_unpacks_property(class_name: &str, name: &str) -> bool {
    unpacked_fields(class_name).contains(&name)
}

/// Those values of a class.
pub(crate) fn unpacked_fields(class_name: &str) -> &'static [&'static str] {
    match class_name {
        "FloatCurve" | "MarkerCurve" | "RotationCurve" | "ValueCurve" => &["ValuesAndTimes"],
        "HapticEffect" => &["WaveformData"],
        "HumanoidDescription" => &["EmotesDataInternal", "EquippedEmotesDataInternal"],
        "Path2D" => &["PropertiesSerialize"],
        "StyleQuery" => &["ConditionsSerialize"],
        "StyleRule" => &["PropertyTransitionsSerialize"],
        _ => &[],
    }
}

pub(crate) fn reconciliation_property_is_unreadable(
    database: &rbx_reflection::ReflectionDatabase<'_>,
    class_name: &str,
    name: &str,
) -> bool {
    !plugin_accesses_property_natively(database, class_name, name)
        && crate::rbx::encode::rbx_property_descriptor(database, class_name, name).is_some_and(
            |descriptor| {
                matches!(
                    descriptor.scriptability,
                    rbx_reflection::Scriptability::None
                )
            },
        )
}

// A record can lack these without saying anything: MeshSize is what the
// engine measured once a mesh loaded, CollisionFidelity and ClockTime are
// filled in by Studio, and NotScriptable properties cannot be captured. Service
// settings without a plugin API arrive only through a native capture, so they
// compare when both records carry them and say nothing when one lacks them.
/// Fields a Studio capture or a file may leave out without saying anything
/// about them: Studio fills in `later_settings`, never captures Workspace's
/// pivot, and reports a gui's InputSinkEnabled only on some builds. A push
/// never resets them, and a missing capture value cannot verify them; explicit
/// captured values still must match. The first pairing does not compare them
/// one-sided, and a pull writes the later settings that a file lacks.
pub(crate) fn capture_may_omit(class_name: &str, name: &str) -> bool {
    name == "InputSinkEnabled"
        || (class_name, name) == ("Workspace", "WorldPivot")
        || later_settings(class_name).any(|later| later == name)
}

pub(crate) fn reconciliation_property_is_unknown_when_absent(
    database: Option<&rbx_reflection::ReflectionDatabase<'_>>,
    class_name: &str,
    name: &str,
) -> bool {
    // A record without a switch says it is on.
    if database.is_some_and(|database| crate::rbx::decode::is_switch(database, class_name, name)) {
        return false;
    }
    // Every capture saves the Terrain, and one without voxels is an empty one.
    if (class_name, name) == ("Terrain", "SmoothGrid") {
        return false;
    }
    matches!(
        name,
        "CollisionFidelity" | "ClockTime" | "MeshSize" | "PhysicalConfigData"
    )
        || capture_may_omit(class_name, name)
        || studio_recomputed_value_is_absent_elsewhere(class_name, name)
        // A native capture of Studio 744 carries no InputSink although the
        // saved place does, and reports ResetOnSpawn false for a gui that
        // lives in the world while the saved place carries nothing; neither
        // record says anything about the other's value.
        || name == "InputSink"
        || matches!(
            (class_name, name),
            ("BillboardGui" | "SurfaceGui", "ResetOnSpawn")
        )
        || database.is_some_and(|database| {
            reconciliation_property_is_unreadable(database, class_name, name)
                && !plugin_unpacks_property(class_name, name)
                || crate::rbx::decode::is_unexposed_service_property(database, class_name, name)
                || match crate::rbx::encode::rbx_property_descriptor(database, class_name, name) {
                    None => true,
                    Some(descriptor) => {
                        descriptor
                            .tags
                            .contains(&rbx_reflection::PropertyTag::Deprecated)
                            || matches!(
                                descriptor.kind,
                                rbx_reflection::PropertyKind::Canonical {
                                    serialization:
                                        rbx_reflection::PropertySerialization::DoesNotSerialize
                                }
                            )
                    }
                }
        })
}

pub(crate) fn reconciliation_property_value_is_default(
    class_name: &str,
    name: &str,
    value: &Value,
) -> bool {
    if is_known_default_property_value(name, value) {
        return true;
    }
    if (class_name, name) == ("Terrain", "SmoothGrid") {
        return terrain_grids_match(Some(value), None);
    }
    let Ok(database) = rbx_reflection_database::get() else {
        return false;
    };
    // A legacy store that said Disabled=false arrives here as Enabled=true.
    if value == &Value::Bool(true) && crate::rbx::decode::is_switch(database, class_name, name) {
        return true;
    }
    let Some(default) = reflection_default_settings_value(database, class_name, name) else {
        return typed_scalar(value).as_str() == Some("")
            && is_asset_reference_property(class_name, name);
    };
    reconciliation_values_equal(
        value,
        &default,
        reconciliation_property_uses_f32(class_name, name, value, &default),
    ) || studio_rewritten_values_match(class_name, name, value, &default)
}

/// Whether the instance has no value that a new one of its class lacks.
pub(crate) fn is_as_new(instance: &SettingsBytecodeInstance) -> bool {
    let database = rbx_reflection_database::get().ok();
    let class = instance.class_name.as_str();
    instance.attributes.is_empty()
        && (instance.properties.iter()).all(|(name, value)| {
            !reconciliation_property_compares(database, class, name, value, true, false)
                || reconciliation_property_value_is_default(class, name, value)
                || is_value_of_new_service(class, name, value)
                || (class, name.as_str()) == ("Workspace", "CurrentCamera")
        })
}

fn reconciliation_property_uses_f32(
    class_name: &str,
    name: &str,
    left: &Value,
    right: &Value,
) -> bool {
    // Structured values carry their own numeric type. Only unequal scalar numbers
    // need reflection to distinguish Float32 rounding from exact Float64 values.
    left.is_number()
        && right.is_number()
        && left != right
        && rbx_reflection_database::get()
            .ok()
            .and_then(|database| rbx_model_property_descriptor(database, class_name, name))
            .is_some_and(|descriptor| {
                matches!(
                    descriptor.data_type,
                    RbxDataType::Value(RbxVariantType::Float32)
                )
            })
}

pub(crate) fn reconciliation_property_values_equal(
    class_name: &str,
    name: &str,
    left: Option<&Value>,
    right: Option<&Value>,
) -> bool {
    reconciliation_store_property_values_equal(None, class_name, name, left, right)
}

/// `reconciliation_property_values_equal` for two values of one property of
/// an instance of the store of `service`, as
/// `reconciliation_store_maps_equal` compares records.
pub(crate) fn reconciliation_store_property_values_equal(
    service: Option<&str>,
    class_name: &str,
    name: &str,
    left: Option<&Value>,
    right: Option<&Value>,
) -> bool {
    let left = left.filter(|value| !reconciliation_property_is_metadata(name, value));
    let right = right.filter(|value| !reconciliation_property_is_metadata(name, value));
    match (left, right) {
        (Some(left), Some(right)) if name == "Tags" && tags_equal(left, right) => true,
        (Some(left), Some(right)) if solid_fidelities_match(class_name, name, left, right) => true,
        (Some(left), Some(right)) if hulls_match(name, left, right) => true,
        (Some(left), Some(right)) if byte_colors_match(class_name, name, left, right) => true,
        (Some(left), Some(right))
            if studio_recomputed_values_match(class_name, name, left, right)
                || studio_rewritten_values_match(class_name, name, left, right) =>
        {
            true
        }
        (Some(left), Some(right))
            if is_asset_reference_property(class_name, name) && asset_texts_equal(left, right) =>
        {
            true
        }
        (Some(left), Some(right)) => {
            reconciliation_store_values_equal(
                service,
                left,
                right,
                reconciliation_property_uses_f32(class_name, name, left, right),
            ) || cframes_match_when_rederived(left, right)
        }
        (Some(value), None) | (None, Some(value)) => {
            studio_recomputed_value_is_absent_elsewhere(class_name, name)
                || reconciliation_property_value_is_default(class_name, name, value)
        }
        (None, None) => true,
    }
}

/// The number that stands for the name of an enum item in a store written
/// before Renium knew the enum.
fn item_number(value: &Value) -> Option<u32> {
    let item = value.as_object()?;
    let is_item = item.get("_type").and_then(Value::as_str) == Some("EnumItem");
    let name = item.get("name").filter(|_| is_item)?;
    name.as_str()?.parse().ok()
}

/// Whether one names the item of the property's enum that the other has the
/// number of.
fn numbered_items_match(class_name: &str, name: &str, left: &Value, right: &Value) -> bool {
    let (number, named) = match (item_number(left), item_number(right)) {
        (Some(number), None) => (number, right),
        (None, Some(number)) => (number, left),
        _ => return false,
    };
    let (Ok(database), Some(named)) = (
        rbx_reflection_database::get(),
        named.get("name").and_then(Value::as_str),
    ) else {
        return false;
    };
    let descriptor = rbx_model_property_descriptor(database, class_name, name);
    let Some(RbxDataType::Enum(of)) = descriptor.map(|descriptor| &descriptor.data_type) else {
        return false;
    };
    enum_item_value_by_name(database, of, named) == Some(number)
}

/// A color Studio keeps in bytes (a part's `Color` saves as `Color3uint8`):
/// the files may say 0.3 while the open place reads 77/255, and both name
/// the same byte, so they are one color.
fn byte_colors_match(class_name: &str, name: &str, left: &Value, right: &Value) -> bool {
    let stored_in_bytes = rbx_reflection_database::get()
        .ok()
        .and_then(|database| rbx_model_property_descriptor(database, class_name, name))
        .is_some_and(|descriptor| {
            matches!(
                descriptor.data_type,
                RbxDataType::Value(RbxVariantType::Color3uint8)
            )
        });
    if !stored_in_bytes {
        return false;
    }
    let (Some(left), Some(right)) = (json_to_rbx_color3(left), json_to_rbx_color3(right)) else {
        return false;
    };
    let bytes = |color: rbx_dom_weak::types::Color3| {
        [color.r, color.g, color.b].map(|channel| (channel.clamp(0.0, 1.0) * 255.0).round() as u8)
    };
    bytes(left) == bytes(right)
}

/// A value Studio counts for itself and the files never carry (a union's
/// triangle count): its presence on one side only is not a difference.
fn studio_recomputed_value_is_absent_elsewhere(class_name: &str, name: &str) -> bool {
    matches!(
        (class_name, name),
        (
            "UnionOperation" | "NegateOperation" | "IntersectOperation",
            "TriangleCount"
        )
    )
}

/// A saved field the files carry with a value the open place does not have
/// and that no plugin API can set; a push applies it through the native
/// property writer, or names it when that is impossible.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SavedFieldDifference {
    pub(crate) path_segments: Vec<String>,
    pub(crate) path_ordinals: Vec<usize>,
    pub(crate) class_name: String,
    pub(crate) property: String,
    pub(crate) value: Value,
    pub(crate) ambiguous: bool,
}

impl SavedFieldDifference {
    /// The field as a write of a push that Studio did not take.
    pub(crate) fn not_taken(&self, reason: &str) -> Value {
        serde_json::json!({
            "pathSegments": self.path_segments, "pathOrdinals": self.path_ordinals,
            "className": self.class_name, "name": self.property, "value": self.value,
            "notKept": reason,
        })
    }
}

pub(crate) fn saved_field_differences(
    files: &SettingsBytecode,
    studio: &SettingsBytecode,
) -> Vec<SavedFieldDifference> {
    let _span = crate::app::profile::span("saved field differences");
    let Ok(database) = rbx_reflection_database::get() else {
        return Vec::new();
    };
    let studio_by_id = studio
        .instances
        .iter()
        .filter(|instance| !crate::settings::held::stands_unchanged(&instance.properties))
        .map(|instance| (instance.settings_id.as_str(), instance))
        .collect::<AHashMap<_, _>>();
    if studio_by_id.is_empty() {
        return Vec::new();
    }
    let mut sibling_counts: Option<AHashMap<(Option<usize>, &str), usize>> = None;
    let mut differences = Vec::new();
    for instance in &files.instances {
        if crate::settings::held::stands_unchanged(&instance.properties) {
            continue;
        }
        let Some(observed) = studio_by_id.get(instance.settings_id.as_str()) else {
            continue;
        };
        let class_name = &instance.class_name;
        let mut path = None;
        for (name, value) in &instance.properties {
            if !crate::editor::review::plugin_cannot_write_property(database, class_name, name) {
                continue;
            }
            if reconciliation_property_values_equal(
                class_name,
                name,
                Some(value),
                observed.properties.get(name),
            ) {
                continue;
            }
            let counts = sibling_counts.get_or_insert_with(|| {
                let mut counts = AHashMap::with_capacity(files.instances.len());
                for inst in &files.instances {
                    *counts
                        .entry((inst.parent_index, inst.name.as_str()))
                        .or_default() += 1;
                }
                counts
            });
            let (segments, ambiguous) = path
                .get_or_insert_with(|| {
                    let mut segments = Vec::new();
                    let mut ambiguous = false;
                    let mut cursor = Some(instance);
                    while let Some(current) = cursor {
                        ambiguous |= counts
                            .get(&(current.parent_index, current.name.as_str()))
                            .is_some_and(|count| *count > 1);
                        segments.push(current.name.clone());
                        cursor = current
                            .parent_index
                            .and_then(|index| files.instances.get(index));
                    }
                    segments.reverse();
                    (segments, ambiguous)
                })
                .clone();
            differences.push(SavedFieldDifference {
                path_segments: segments,
                path_ordinals: Vec::new(),
                class_name: class_name.clone(),
                property: name.clone(),
                value: value.clone(),
                ambiguous,
            });
        }
    }
    differences.sort_by(|left, right| {
        (&left.path_segments, &left.property).cmp(&(&right.path_segments, &right.property))
    });
    differences
}

/// The engine gives each of the removed ones anew. It never works out the
/// measures of a shape again that it does not load.
pub(crate) fn remove_reconciliation_derived_properties(document: &mut SettingsBytecode) {
    let is_removed = |name: &String| {
        reconciliation_property_is_derived(name) && !SHAPE_MEASURES.contains(&name.as_str())
    };
    let remove = |instance: &mut SettingsBytecodeInstance| {
        let properties = &mut instance.properties;
        if properties.keys().any(is_removed) {
            properties.retain(|name, _| !is_removed(name));
            properties.share();
        }
    };
    if document.instances.len() >= 2_048 && rayon::current_num_threads() > 1 {
        document.instances.par_iter_mut().for_each(remove);
    } else {
        document.instances.iter_mut().for_each(remove);
    }
}

pub(crate) fn align_equivalent_values(
    reference: &SettingsBytecode,
    observed: &mut SettingsBytecode,
) {
    let rows = crate::settings::instance::rows_by_id(&observed.instances, &reference.instances);
    let service = store_service(reference);
    let instances = observed.instances.par_iter_mut().zip(rows);
    instances.for_each(|(observed, row)| {
        if let Some(row) = row {
            align_instance_values(service, &reference.instances[row], observed);
        }
    });
}

/// A property of the files that names an instance by another path than the last
/// sync or Studio, which have the `others`: each side's where it differs. One
/// that a side has no more names no other path there, whatever became of its
/// target, and the others have what the other side does.
pub(crate) struct NamedOtherwise {
    pub(crate) settings_id: String,
    pub(crate) property: String,
    pub(crate) held: Value,
    pub(crate) others: Vec<Option<Value>>,
}

impl NamedOtherwise {
    pub(crate) fn at(&self) -> (String, String) {
        (self.settings_id.clone(), self.property.clone())
    }
}

fn reference_path(value: &Value) -> Option<[Option<&Value>; 2]> {
    let reference = value.as_object()?;
    (reference.get("_type")? == "Ref")
        .then(|| ["pathSegments", "pathOrdinals"].map(|key| reference.get(key)))
}

/// The references of `files` that one of the `others` has by another path, or
/// into its own store, or has no more.
pub(crate) fn named_otherwise(
    files: &SettingsBytecode,
    others: &[&SettingsBytecode],
) -> Vec<NamedOtherwise> {
    let rows = (others.iter())
        .map(|other| crate::settings::instance::rows_by_id(&files.instances, &other.instances))
        .collect::<Vec<_>>();
    let mut named = Vec::new();
    for (row, instance) in files.instances.iter().enumerate() {
        let gone = rows.iter().any(|rows| rows[row].is_none());
        for (property, held) in &instance.properties {
            let Some(path) = reference_path(held) else {
                continue;
            };
            // A store of before its target left names that by its id alone.
            if path[0].is_none() && held.get("settingsId").is_none() {
                continue;
            }
            let gone = gone && path[0].is_some();
            let there = others.iter().zip(&rows).map(|(other, rows)| {
                let other = other.instances[rows[row]?].properties.get(property);
                other.filter(|other| match reference_path(other) {
                    Some(there @ [Some(_), _]) => gone || there != path,
                    Some(_) => path[0].is_some() && !is_null_reference_value(other),
                    None => false,
                })
            });
            let others = there.map(Option::<&Value>::cloned).collect::<Vec<_>>();
            if others.iter().any(Option::is_some) {
                named.push(NamedOtherwise {
                    settings_id: instance.settings_id.clone(),
                    property: property.clone(),
                    held: held.clone(),
                    others,
                });
            }
        }
    }
    named
}

/// Has the last sync name the target of a reference by the path of the side
/// that moved the target since, the files' before Studio's, and with it each
/// side that still names the target as the last sync did, or whose reference
/// leads `to_one` target with the files' though both moved it.
pub(crate) fn follow_moved_targets(
    synced: &mut SettingsBytecode,
    sides: [&mut SettingsBytecode; 2],
    mut to_one: impl FnMut([&Value; 2]) -> Result<bool>,
) -> Result<()> {
    let mut moves = Vec::new();
    {
        let rows = sides.each_ref().map(|side| {
            (side.instances.iter().enumerate())
                .map(|(row, instance)| (instance.settings_id.as_str(), row))
                .collect::<AHashMap<_, _>>()
        });
        let service = store_service(sides[0]);
        for (row, instance) in synced.instances.iter().enumerate() {
            let rows = (rows.each_ref()).map(|rows| rows.get(instance.settings_id.as_str()));
            for (name, value) in &instance.properties {
                let Some(synced) = reference_path(value) else {
                    continue;
                };
                let held = [0, 1].map(|side| {
                    let held = &sides[side].instances[*rows[side]?].properties;
                    held.get(name)
                });
                let moved_there =
                    |held: &Value| reference_path(held).is_some_and(|path| path != synced);
                let same = match held {
                    [Some(files), Some(studio)]
                        if moved_there(files)
                            && moved_there(studio)
                            && to_one([files, studio])? =>
                    {
                        held
                    }
                    _ => held.map(|held| {
                        held.filter(|held| {
                            reconciliation_store_values_equal(service, value, held, false)
                        })
                    }),
                };
                let is_moved = |held: &&&Value| moved_there(held);
                if let Some(moved) = same.iter().flatten().find(is_moved) {
                    let sides = [0, 1].map(|side| same[side].and(rows[side].copied()));
                    moves.push((row, sides, name.clone(), (*moved).clone()));
                }
            }
        }
    }
    for (row, rows, name, moved) in moves {
        for (side, row) in rows.into_iter().enumerate() {
            if let Some(row) = row {
                let properties = &mut sides[side].instances[row].properties;
                properties.insert(name.clone(), moved.clone());
            }
        }
        synced.instances[row].properties.insert(name, moved);
    }
    Ok(())
}

/// `align_equivalent_values` of one instance of a store of `service`.
pub(crate) fn align_instance_values(
    service: Option<&str>,
    reference: &SettingsBytecodeInstance,
    observed: &mut SettingsBytecodeInstance,
) {
    align_equivalent_property_map_values(
        service,
        &reference.class_name,
        &reference.properties,
        &mut observed.properties,
    );
    align_equivalent_map_values(service, &reference.attributes, &mut observed.attributes);
}

fn align_equivalent_property_map_values(
    service: Option<&str>,
    class_name: &str,
    reference: &Map<String, Value>,
    observed: &mut Map<String, Value>,
) {
    if reference == observed {
        return;
    }
    let geometry_same = geometry_sources_equal(class_name, reference, observed);
    let terrain_same = terrain_physics_caches_match(class_name, reference, observed);
    for (name, reference_value) in reference {
        let Some(observed_value) = observed.get(name) else {
            continue;
        };
        if name == crate::rbx::encode::COLLISION_HULL_PROPERTY && !geometry_same {
            continue;
        }
        if reference_value != observed_value
            && (name == "PhysicsGrid" && terrain_same
                || reconciliation_store_property_values_equal(
                    service,
                    class_name,
                    name,
                    Some(reference_value),
                    Some(observed_value),
                ))
            && !reference_loses_enum_types(reference_value, observed_value)
        {
            observed.insert(name.clone(), reference_value.clone());
        }
    }
}

/// True when an equivalent observed document carries nested enum types,
/// volumes of meshes or lighting that the stored reference lacks, so the store
/// is worth rewriting.
fn document_adds_values(reference: &SettingsBytecode, observed: &SettingsBytecode) -> bool {
    let observed_by_id = observed
        .instances
        .iter()
        .map(|instance| (instance.settings_id.as_str(), instance))
        .collect::<AHashMap<_, _>>();
    reference
        .instances
        .par_iter()
        .enumerate()
        .any(|(index, reference_instance)| {
            observed_by_id
                .get(reference_instance.settings_id.as_str())
                .copied()
                .or_else(|| observed.instances.get(index))
                .is_some_and(|observed_instance| {
                    instance_adds_values(reference_instance, observed_instance)
                })
        })
}

/// The same for two documents whose instances pair by position, whatever
/// their ids say.
fn positions_add_values(reference: &SettingsBytecode, observed: &SettingsBytecode) -> bool {
    reference
        .instances
        .par_iter()
        .zip(&observed.instances)
        .any(|(reference, observed)| instance_adds_values(reference, observed))
}

fn instance_adds_values(
    reference: &SettingsBytecodeInstance,
    observed: &SettingsBytecodeInstance,
) -> bool {
    let adds = |reference: &Map<String, Value>, observed: &Map<String, Value>| {
        observed.iter().any(|(name, observed_value)| {
            reference.get(name).is_some_and(|reference_value| {
                reference_loses_enum_types(reference_value, observed_value)
            })
        })
    };
    let class = &reference.class_name;
    let has = |name: &str| reference.properties.contains_key(name);
    let sets = |name: &str| {
        let given = observed.properties.get(name).filter(|_| !has(name));
        given.is_some_and(|value| !reconciliation_property_value_is_default(class, name, value))
    };
    adds(&reference.properties, &observed.properties)
        || adds(&reference.attributes, &observed.attributes)
        || lacks_mesh_volume(class, has) && observed.properties.contains_key("UnscaledVolume")
        || later_settings(class).any(sets)
}

/// What a store of this service lacks when it was written before the service
/// had it, or before Renium knew of it.
fn later_settings(class_name: &str) -> impl Iterator<Item = &'static str> {
    let known: &[&str] = match class_name {
        "Lighting" => &["LightingStyle", "PrioritizeLightingQuality"],
        "StarterGui" => &["InteractionMode"],
        _ => &[],
    };
    let newer = rbx_reflection_database::additions()
        .and_then(|newer| newer.database.classes.get(class_name))
        .filter(|_| crate::rbx::model::is_service_class(class_name));
    let newer = newer.into_iter().flat_map(|class| class.properties.keys());
    known.iter().copied().chain(newer.map(|name| &**name))
}

/// Whether an instance that `has` these properties is a service without all of
/// its `later_settings`.
fn lacks_settings(class_name: &str, has: impl Fn(&str) -> bool) -> bool {
    !later_settings(class_name).all(has)
}

/// What the engine works out of a mesh when it loads it, and keeps with the
/// shape from then on: without them a part weighs nothing.
pub(crate) const SHAPE_MEASURES: [&str; 4] = [
    "UnscaledCofm",
    "UnscaledVolInertiaDiags",
    "UnscaledVolInertiaOffDiags",
    "UnscaledVolume",
];

/// Whether an instance that `has` these properties names a mesh and not the
/// volume of it.
pub(crate) fn lacks_mesh_volume(class_name: &str, has: impl Fn(&str) -> bool) -> bool {
    class_name == "MeshPart"
        && !has("UnscaledVolume")
        && ["MeshId", "MeshContent"].into_iter().any(has)
}

/// Whether a pull leaves the stored value of a property where Studio holds
/// the observed one, or either lacks it.
pub(crate) fn pull_leaves_value(
    service: Option<&str>,
    class_name: &str,
    name: &str,
    (stored, observed): (Option<&Value>, Option<&Value>),
) -> bool {
    name != crate::rbx::encode::COLLISION_HULL_PROPERTY
        && reconciliation_store_property_values_equal(service, class_name, name, stored, observed)
        && !(stored.zip(observed))
            .is_some_and(|(stored, observed)| reference_loses_enum_types(stored, observed))
}

/// Stores written before nested enum items kept their enum type hold only
/// the item name, and those from before Renium knew the enum its number;
/// adopting such a reference value would discard what the observed value
/// carries, so the observed value wins there.
fn reference_loses_enum_types(reference: &Value, observed: &Value) -> bool {
    match (reference, observed) {
        (Value::Object(reference), Value::Object(observed)) => {
            if observed.get("_type").and_then(Value::as_str) == Some("EnumItem")
                && reference.get("_type").and_then(Value::as_str) == Some("EnumItem")
            {
                let is_numbered = |map: &Map<String, Value>| {
                    let name = map.get("name").and_then(Value::as_str);
                    name.is_some_and(|name| name.parse::<u32>().is_ok())
                };
                if is_numbered(reference) && !is_numbered(observed) {
                    return true;
                }
                let has_type = |map: &Map<String, Value>| {
                    map.get("enumType")
                        .and_then(Value::as_str)
                        .is_some_and(|enum_type| !enum_type.is_empty())
                };
                return has_type(observed) && !has_type(reference);
            }
            observed.iter().any(|(key, observed_value)| {
                reference.get(key).is_some_and(|reference_value| {
                    reference_loses_enum_types(reference_value, observed_value)
                })
            })
        }
        (Value::Array(reference), Value::Array(observed)) => {
            reference
                .iter()
                .zip(observed)
                .any(|(reference_value, observed_value)| {
                    reference_loses_enum_types(reference_value, observed_value)
                })
        }
        _ => false,
    }
}

fn align_equivalent_map_values(
    service: Option<&str>,
    reference: &Map<String, Value>,
    observed: &mut Map<String, Value>,
) {
    for (name, reference_value) in reference {
        let Some(observed_value) = observed.get(name) else {
            continue;
        };
        if reference_value != observed_value
            && reconciliation_store_values_equal(service, reference_value, observed_value, false)
            && !reference_loses_enum_types(reference_value, observed_value)
        {
            observed.insert(name.clone(), reference_value.clone());
        }
    }
}

#[cfg(test)]
#[path = "identity_sim.rs"]
mod identity_sim;

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::settings::bytecode::SETTINGS_BINARY_VERSION;

    #[test]
    fn only_a_solid_operation_is_a_box_while_its_hull_is_cooked() {
        let of = |name: &str| json!({ "_type": "EnumItem", "name": name });
        for (class, left, right, same) in [
            ("UnionOperation", "Box", "Default", true),
            ("UnionOperation", "Box", "Hull", false),
            ("MeshPart", "Box", "Default", false),
        ] {
            let same_as = solid_fidelities_match(class, "CollisionFidelity", &of(left), &of(right));
            assert_eq!(same_as, same, "{class} {left} {right}");
        }
    }

    #[test]
    fn what_the_engine_works_out_is_left_out_but_for_the_measures_of_a_shape() {
        use crate::tests::support::{settings_document, settings_instance};
        let mut part = settings_instance("part", "Part", "MeshPart", None);
        for name in ["WorldPosition", "Transparency", "UnscaledVolume"] {
            part.properties.insert(name.into(), json!(0.5));
        }
        let mut document = settings_document(vec![part]);
        remove_reconciliation_derived_properties(&mut document);
        let left = document.instances[0].properties.keys().collect::<Vec<_>>();
        assert_eq!(left, ["Transparency", "UnscaledVolume"]);
    }

    #[test]
    fn values_that_are_the_same_are_written_as_the_other_side_has_them() {
        use crate::tests::support::{settings_document, settings_instance};
        let document = |same: f64, other: f64| {
            let mut part = settings_instance("part", "Part", "Part", None);
            part.properties.insert("Transparency".into(), json!(same));
            part.properties.insert("Reflectance".into(), json!(other));
            settings_document(vec![part])
        };
        let mut studio = document(f64::from(0.1f32), 0.75);
        align_equivalent_values(&document(0.1, 0.5), &mut studio);
        let held = &studio.instances[0].properties;
        assert_eq!(held["Transparency"], json!(0.1));
        assert_eq!(held["Reflectance"], json!(0.75));
    }

    #[test]
    fn only_a_camera_is_the_one_people_look_through() {
        use crate::tests::support::{settings_document, settings_instance};
        for (class, is_kept) in [("Camera", true), ("Part", false)] {
            let mut root = settings_instance("root", "Workspace", "Workspace", None);
            let view = json!({"_type": "Ref", "settingsId": "view"});
            root.properties.insert("CurrentCamera".into(), view);
            let view = settings_instance("view", "View", class, Some(0));
            let document = settings_document(vec![root, view]);
            assert_eq!(
                is_reconciliation_protected_workspace_camera(&document, 1),
                is_kept
            );
        }
    }

    #[test]
    fn what_makes_two_values_alike_goes_by_their_property() {
        let single = f64::from(0.1_f32);
        let asset = ["rbxassetid://1", "http://www.roblox.com/asset/?id=1"].map(Value::from);
        let solid = [0, 2].map(|value| json!({"_type": "EnumItem", "value": value}));
        let cases = [
            (["Part", "Transparency"], [json!(0.1), json!(single)], true),
            (["NumberValue", "Value"], [json!(0.1), json!(single)], false),
            (["Decal", "Texture"], asset.clone(), true),
            (["StringValue", "Value"], asset, false),
            (["UnionOperation", "CollisionFidelity"], solid.clone(), true),
            (["UnionOperation", "RenderFidelity"], solid, false),
        ];
        for ([class, name], values, alike) in cases {
            let [one, other] = values.map(|value| Map::from_iter([(name.to_string(), value)]));
            let equal = reconciliation_store_maps_equal(None, class, &one, &other);
            assert_eq!(equal, alike, "{class}.{name}");
        }
        let is_state =
            |class| reconciliation_property_is_always_engine_state(None, class, "InsertPoint");
        assert_eq!([is_state("Workspace"), is_state("Part")], [true, false]);
    }

    #[test]
    fn only_a_pull_compares_the_unique_ids() {
        let store = |id: &str| {
            let mut root = SettingsBytecodeInstance::new(
                "ws".into(),
                "Workspace".into(),
                "Workspace".into(),
                None,
            );
            root.properties.insert("UniqueId".into(), id.into());
            SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances: vec![root],
            }
        };
        let [one, other] = ["a", "b"].map(store);
        assert!(settings_documents_match(&one, &other, true));
        assert!(!settings_documents_match(&one, &other, false));
    }

    /// Stores written from old exports hold values the way the bridge wraps
    /// them.
    #[test]
    fn a_value_as_the_bridge_wraps_it_is_the_one_a_store_holds() {
        let color = |r: f64| json!({"_type": "Color3", "r": r, "g": 0.5, "b": 1.0});
        let colors = |r: f64| {
            json!({"_type": "ColorSequence", "keypoints": [
                {"time": 0.0, "value": color(r)}, {"time": 1.0, "value": color(0.25)},
            ]})
        };
        let numbers = json!({"_type": "NumberSequence", "keypoints": [
            {"time": 0.0, "value": 1.0, "envelope": 0.0},
        ]});
        let wrapped_colors = json!({"ColorSequence": {"keypoints": [
            {"time": 0.0, "color": [0.75, 0.5, 1.0]},
            {"time": 1.0, "color": {"R": 0.25, "G": 0.5, "B": 1.0}},
        ]}});
        for (wrapped, stored, is_same) in [
            (wrapped_colors.clone(), colors(0.75), true),
            (wrapped_colors, colors(0.5), false),
            (
                json!({"NumberSequence": {"Keypoints": [{"Time": 0.0, "Value": 1.0, "Envelope": 0.0}]}}),
                numbers.clone(),
                true,
            ),
            (
                json!({"NumberSequence": {"Keypoints": [{"Time": 0.0, "Value": 1.0, "Envelope": 0.5}]}}),
                numbers,
                false,
            ),
            (
                json!({"BrickColor": 21}),
                json!({"_type": "BrickColor", "number": 21}),
                true,
            ),
        ] {
            for (left, right) in [(&wrapped, &stored), (&stored, &wrapped)] {
                assert_eq!(
                    reconciliation_values_equal(left, right, false),
                    is_same,
                    "{left} and {right}"
                );
            }
        }
    }

    #[test]
    fn values_that_say_the_same_are_written_as_the_reference_has_them() {
        let typed = |number: f64| json!({"_type": "Float32", "value": number});
        let row = |id: &str, size: Value, mark: Value| {
            let mut row = SettingsBytecodeInstance::new(id.into(), id.into(), "Part".into(), None);
            row.properties.insert("Transparency".into(), size);
            row.attributes.insert("Mark".into(), mark);
            row
        };
        let store = |instances| SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances,
        };
        let reference = store(vec![
            row("a", typed(0.5), typed(2.0)),
            row("b", typed(0.25), typed(3.0)),
        ]);
        let mut observed = store(vec![
            row("b", json!(0.75), json!(4)),
            row("a", json!(0.5), json!(2)),
            row("new", json!(0.5), json!(2)),
        ]);
        let mut expected = observed.clone();
        expected.instances[1] = reference.instances[0].clone();
        align_equivalent_values(&reference, &mut observed);
        assert_eq!(observed, expected);
    }

    #[test]
    fn what_the_engine_works_out_itself_is_left_out() {
        for rows in [1, 2_048] {
            let mut row =
                SettingsBytecodeInstance::new("a".into(), "A".into(), "Attachment".into(), None);
            for name in ["WorldCFrame", "VertexCount", SHAPE_MEASURES[0], "Visible"] {
                row.properties.insert(name.into(), json!(1));
            }
            let mut store = SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances: vec![row; rows],
            };
            remove_reconciliation_derived_properties(&mut store);
            for row in &store.instances {
                let kept = row.properties.keys().map(String::as_str);
                let kept = kept.collect::<std::collections::BTreeSet<_>>();
                assert_eq!(kept, [SHAPE_MEASURES[0], "Visible"].into());
            }
        }
    }

    #[test]
    fn only_a_camera_is_the_camera_of_the_viewport() {
        let row = |id: &str, class: &str, parent| {
            SettingsBytecodeInstance::new(id.into(), id.into(), class.into(), parent)
        };
        for (class, is_camera) in [("Camera", true), ("Part", false)] {
            let mut root = row("root", "Workspace", None);
            let view = json!({"_type": "Ref", "settingsId": "view"});
            root.properties.insert("CurrentCamera".into(), view);
            let store = SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances: vec![root, row("view", class, Some(0))],
            };
            let found = workspace_current_camera_index(&store);
            assert_eq!(found, is_camera.then_some(1), "{class}");
        }
    }

    /// A record names the switch of a constraint or a script only where it is
    /// off, and one that does not name it says it is on.
    #[test]
    fn a_switch_that_is_off_differs_from_one_not_named() {
        let database = rbx_reflection_database::get().unwrap();
        for class in ["WeldConstraint", "Script", "LocalScript"] {
            let is_default =
                |on: bool| reconciliation_property_value_is_default(class, "Enabled", &json!(on));
            assert!(is_default(true) && !is_default(false), "{class}");
            assert!(!reconciliation_property_is_unknown_when_absent(
                Some(database),
                class,
                "Enabled"
            ));
            assert!(crate::rbx::decode::property_has_serialized_form(
                database, class, "Enabled"
            ));
        }
    }

    /// The files of a description whose emotes nobody set have none of them, and
    /// a curve without keys holds no bytes: where the other side has some, they
    /// differ.
    /// What a collision shape of `Box` and one of `Default` are to the engine
    /// is one thing for a union alone.
    #[test]
    fn only_a_union_collides_by_default_as_by_its_box() {
        let [boxed, usual, hull] = ["Box", "Default", "Hull"].map(|name| {
            json!({ "_type": "EnumItem", "enumType": "Enum.CollisionFidelity", "name": name })
        });
        for (class, alike) in [("UnionOperation", true), ("MeshPart", false)] {
            let name = "CollisionFidelity";
            assert_eq!(solid_fidelities_match(class, name, &boxed, &usual), alike);
            assert!(!solid_fidelities_match(class, name, &boxed, &hull));
        }
    }

    #[test]
    fn values_that_only_functions_set_differ_from_none() {
        let database = rbx_reflection_database::get().unwrap();
        let held = [
            ("FloatCurve", "ValuesAndTimes"),
            ("MarkerCurve", "ValuesAndTimes"),
            ("RotationCurve", "ValuesAndTimes"),
            ("ValueCurve", "ValuesAndTimes"),
            ("HapticEffect", "WaveformData"),
            ("HumanoidDescription", "EmotesDataInternal"),
            ("HumanoidDescription", "EquippedEmotesDataInternal"),
            ("Path2D", "PropertiesSerialize"),
            ("StyleQuery", "ConditionsSerialize"),
            ("StyleRule", "PropertyTransitionsSerialize"),
        ];
        for (class, name) in held {
            let compares = |has: bool| {
                let value = json!("some");
                reconciliation_property_compares(Some(database), class, name, &value, has, !has)
            };
            assert!(compares(true) && compares(false), "{class}.{name}");
        }
        let count = |class: &&str| unpacked_fields(class).len();
        let classes = held.map(|(class, _)| class);
        let classes = std::collections::BTreeSet::from(classes);
        assert_eq!(classes.iter().map(count).sum::<usize>(), held.len());
    }

    #[test]
    fn ids_are_aligned_beside_a_run_one_copy_alone_holds() {
        let store = |rows: &[(&str, &str, &str, Option<usize>)]| SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: rows
                .iter()
                .map(|(id, name, class, parent)| {
                    SettingsBytecodeInstance::new(
                        (*id).into(),
                        (*name).into(),
                        (*class).into(),
                        *parent,
                    )
                })
                .collect(),
        };
        let names = |id: &str| json!({"_type": "Ref", "settingsId": id});
        let ids = |document: &SettingsBytecode| {
            document
                .instances
                .iter()
                .map(|instance| instance.settings_id.clone())
                .collect::<Vec<_>>()
        };
        let files = store(&[
            ("debug:0", "Workspace", "Workspace", None),
            ("debug:1", "A", "Part", Some(0)),
            ("debug:2", "B", "Part", Some(0)),
            ("debug:3", "Under", "Folder", Some(2)),
        ]);
        // Studio opened the place again. It holds a folder the files lack,
        // under the id the files hold for another instance.
        let mut studio = store(&[
            ("debug:10", "Workspace", "Workspace", None),
            ("debug:11", "A", "Part", Some(0)),
            ("debug:2", "Gone", "Folder", Some(1)),
            ("debug:12", "B", "Part", Some(0)),
            ("debug:13", "Under", "Folder", Some(3)),
        ]);
        studio.instances[1]
            .properties
            .insert("Target".into(), names("debug:2"));
        studio.instances[2]
            .properties
            .insert("Target".into(), names("debug:12"));
        assert!(align_settings_ids_beside_run(
            &files,
            &mut studio,
            2..3,
            true
        ));
        assert_eq!(
            ids(&studio),
            ["debug:0", "debug:1", "reconcile:0", "debug:2", "debug:3"]
        );
        // Each reference names the instance it named.
        assert_eq!(
            studio.instances[1].properties["Target"],
            names("reconcile:0")
        );
        assert_eq!(studio.instances[2].properties["Target"], names("debug:2"));
        assert_eq!(studio.instances[2].parent_index, Some(1));
        assert_eq!(studio.instances[4].parent_index, Some(3));

        // The files hold an instance Studio lacks.
        let files = store(&[
            ("debug:0", "Workspace", "Workspace", None),
            ("debug:1", "A", "Part", Some(0)),
            ("editor:1", "New", "Part", Some(1)),
            ("debug:2", "B", "Part", Some(0)),
            ("debug:3", "Under", "Folder", Some(3)),
        ]);
        let mut studio = store(&[
            ("debug:10", "Workspace", "Workspace", None),
            ("debug:11", "A", "Part", Some(0)),
            ("debug:12", "B", "Part", Some(0)),
            ("debug:13", "Under", "Folder", Some(2)),
        ]);
        assert!(align_settings_ids_beside_run(
            &files,
            &mut studio,
            2..3,
            false
        ));
        assert_eq!(ids(&studio), ["debug:0", "debug:1", "debug:2", "debug:3"]);

        // An instance beside the run stands under one of the run: the run is
        // no run of instances with all under them.
        let mut studio = store(&[
            ("debug:10", "Workspace", "Workspace", None),
            ("debug:11", "Gone", "Folder", Some(0)),
            ("debug:12", "A", "Part", Some(1)),
        ]);
        let files = store(&[
            ("debug:0", "Workspace", "Workspace", None),
            ("debug:1", "A", "Part", Some(0)),
        ]);
        assert!(!align_settings_ids_beside_run(
            &files,
            &mut studio,
            1..2,
            true
        ));
    }

    #[test]
    fn references_into_different_services_differ_when_their_ids_match() {
        let reference = |service: &str, name: &str, id: &str| {
            json!({
                "_type": "Ref",
                "settingsId": id,
                "pathSegments": [service, name],
                "pathOrdinals": [1, 1],
            })
        };
        let document = |target_id: &str, value: &Value| {
            let instance = |id: &str, name: &str, class_name: &str, parent| {
                SettingsBytecodeInstance::new(
                    id.to_string(),
                    name.to_string(),
                    class_name.to_string(),
                    parent,
                )
            };
            let mut holder = instance("holder", "Holder", "ObjectValue", Some(0));
            holder.properties.insert("Value".to_string(), value.clone());
            SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances: vec![
                    instance("ws", "Workspace", "Workspace", None),
                    instance(target_id, "A", "Folder", Some(0)),
                    holder,
                ],
            }
        };
        // Stores number their instances alike, so ReplicatedStorage.A and
        // ServerStorage.B can both be `editor:1`.
        let baseline = reference("ReplicatedStorage", "A", "editor:1");
        let edited = reference("ServerStorage", "B", "editor:1");
        assert!(!reconciliation_values_equal(&baseline, &edited, false));
        assert!(reconciliation_values_equal(&baseline, &baseline, false));
        let mut observed = document("editor:1", &edited);
        align_equivalent_values(&document("editor:1", &baseline), &mut observed);
        assert_eq!(observed.instances[2].properties["Value"], edited);

        // Two copies of one store pair their own instances by position, and
        // a reference into the store with them. An id of another store is
        // not one of theirs, also when the store has an instance with it.
        let outside = |id: &str| reference("ReplicatedStorage", "A", id);
        assert!(!settings_documents_positionally_equivalent(
            &document("first", &outside("first")),
            &document("second", &outside("second")),
        ));
        let inside = |id: &str| reference("Workspace", "A", id);
        assert!(settings_documents_positionally_equivalent(
            &document("first", &inside("first")),
            &document("second", &inside("second")),
        ));
    }

    // In the three tests below the store knows Workspace.A as `kept` and
    // the observed copy numbers it `2`, the id ReplicatedStorage.Target has
    // in its own store and Holder refers to.

    /// What a pull of a large store does, which never holds it whole.
    fn planned(files: &[u8], studio: &[u8]) -> StreamingAlignmentPlan {
        let [files, studio] = [files, studio].map(|side| BlockStore::open(side).unwrap().holding());
        let (of_files, files_ids) = files.compact().unwrap();
        let (of_studio, studio_ids) = studio.compact().unwrap();
        let [files_rows, studio_rows] = [&of_files, &of_studio].map(|side| {
            let rows = side.document.instances.iter();
            rows.map(SettingsBytecodeInstance::bare).collect::<Vec<_>>()
        });
        plan_captured_store_streaming(
            of_files,
            of_studio,
            &|rows| files.hydrate_rows(&files_rows, &files_ids, rows),
            &|rows| studio.hydrate_rows(&studio_rows, &studio_ids, rows),
            Instant::now(),
        )
        .unwrap()
    }

    #[test]
    fn equivalent_store_is_rewritten_when_it_gains_values() {
        let store_of = |session: usize, class: &str, properties: Value| {
            let row = |name: &str, class: &str, parent| {
                let id = format!("debug:{session}_{name}");
                SettingsBytecodeInstance::new(id, name.into(), class.into(), parent)
            };
            let mut held = row("Held", class, Some(0));
            held.properties = properties.as_object().unwrap().clone();
            let instances = vec![row("Workspace", "Workspace", None), held];
            let version = SETTINGS_BINARY_VERSION;
            encode_settings_bytecode(&SettingsBytecode { version, instances }).unwrap()
        };
        let store = |class: &str, properties: Value| store_of(0, class, properties);
        let order = json!({"SortOrder": {"_type":"EnumItem","name":"LayoutOrder"}});
        let typed =
            json!({"SortOrder": {"_type":"EnumItem","enumType":"SortOrder","name":"LayoutOrder"}});
        let mesh = json!({"MeshId": "rbxassetid://5"});
        let mut loaded = mesh.clone();
        loaded["UnscaledVolume"] = json!(2.0);
        let lighting = json!({"Brightness": 2.0});
        let mut opened = lighting.clone();
        opened["PrioritizeLightingQuality"] = json!(false);
        assert!(matches!(
            align_settings_bytes_to_reference(
                &store("Lighting", lighting.clone()),
                &store("Lighting", opened.clone())
            ),
            Ok(SettingsAlignment::Equivalent)
        ));
        opened["PrioritizeLightingQuality"] = json!(true);
        for (class, files, studio) in [
            (
                "StyleRule",
                json!({ "Properties": order }),
                json!({ "Properties": typed }),
            ),
            ("MeshPart", mesh, loaded),
            ("Lighting", lighting, opened),
            (
                "Lighting",
                json!({ "LightAttenuationMode": { "_type": "EnumItem", "name": "0" } }),
                json!({ "LightAttenuationMode": { "_type": "EnumItem", "name": "Legacy" } }),
            ),
            (
                "StarterGui",
                json!({ "ShowDevelopmentGui": true }),
                json!({
                    "ShowDevelopmentGui": true,
                    "InteractionMode": { "_type": "EnumItem", "name": "FocusSelection" },
                }),
            ),
        ] {
            // What both hold is nothing that Studio adds.
            for both in [&files, &studio] {
                let [files, observed] =
                    [0, 1].map(|session| store_of(session, class, both.clone()));
                assert_ne!(files, observed);
                let aligned = align_settings_bytes_to_reference(&files, &observed).unwrap();
                assert!(
                    matches!(aligned, SettingsAlignment::Equivalent),
                    "{class} {both}"
                );
                let planned = planned(&files, &observed);
                assert!(
                    matches!(planned, StreamingAlignmentPlan::Equivalent { .. }),
                    "{class} {both}"
                );
            }
            let [files, observed] = [files, studio.clone()].map(|side| store(class, side));
            let align = |files: &[u8], studio: &[u8]| {
                align_settings_bytes_to_reference(files, studio).unwrap()
            };
            let SettingsAlignment::Changed(upgraded) = align(&files, &observed) else {
                panic!("{class}: what Studio adds must rewrite the store");
            };
            let planned = planned(&files, &observed);
            assert!(
                matches!(planned, StreamingAlignmentPlan::Changed { .. }),
                "{class}"
            );
            let decoded = decode_settings_bytecode(&upgraded).unwrap();
            assert_eq!(json!(decoded.instances[1].properties), studio);
            for studio in [&observed, &files] {
                assert!(matches!(
                    align(&upgraded, studio),
                    SettingsAlignment::Equivalent
                ));
            }
        }
    }

    #[test]
    fn only_what_shares_its_name_or_stands_under_one_that_does_is_ambiguous() {
        let of = |rows: &[(&str, Option<usize>)], placed: Placed| {
            let rows = rows.iter().enumerate().map(|(at, (name, parent))| {
                let id = format!("debug:0_{at}");
                SettingsBytecodeInstance::new(id, (*name).into(), "Folder".into(), *parent)
            });
            let instances = rows.collect();
            let version = SETTINGS_BINARY_VERSION;
            below_namesakes(&SettingsBytecode { version, instances }, placed)
        };
        let everywhere = Placed::default();
        let twins = [
            ("Root", None),
            ("Twin", Some(0)),
            ("Below", Some(1)),
            ("Twin", Some(0)),
            ("Alone", Some(0)),
        ];
        let told = Some(vec![false, true, true, true, false]);
        assert_eq!(of(&twins, everywhere), told);
        // One of a run that the other copy lacks is nobody's namesake.
        let run = Placed { start: 3, len: 1 };
        assert_eq!(of(&twins, run), Some(vec![false; 5]));
        // One ahead of its parent is told where nothing shares a name.
        let ahead = [("Root", None), ("Below", Some(2)), ("Above", Some(0))];
        assert_eq!(of(&ahead, everywhere), Some(vec![false; 3]));
        let ahead = [
            ("Root", None),
            ("Below", Some(2)),
            ("Twin", Some(0)),
            ("Twin", Some(0)),
        ];
        assert_eq!(of(&ahead, everywhere), None);
    }

    /// Stores of every size keep the ids of instances at their places where
    /// nothing but those of another name changed.
    #[test]
    fn twins_keep_their_ids_by_place_only_where_they_are_as_they_were() {
        type Edit = fn(&mut Vec<SettingsBytecodeInstance>);
        let store = |session: usize, edits: &[Edit]| {
            let rows = [
                ("Root", None),
                ("Twin", Some(0)),
                ("Twin", Some(0)),
                ("Alone", Some(0)),
                ("Aim", Some(0)),
            ];
            let rows = rows.into_iter().enumerate().map(|(at, (name, parent))| {
                let id = format!("debug:{session}_{at}");
                let mut row =
                    SettingsBytecodeInstance::new(id, name.into(), "ObjectValue".into(), parent);
                row.attributes.insert("Level".into(), json!(at));
                row
            });
            let mut instances = rows.collect();
            edits.iter().for_each(|edit| edit(&mut instances));
            let version = SETTINGS_BINARY_VERSION;
            SettingsBytecode { version, instances }
        };
        fn value(rows: &mut [SettingsBytecodeInstance], at: usize, name: &str, value: Value) {
            rows[at].properties.insert(name.into(), value);
        }
        fn reference(to: usize) -> Value {
            json!({"_type": "Ref", "instanceIndex": to + 1})
        }
        fn unique(number: usize) -> Value {
            json!({"_type": "UniqueId", "value": format!("{number:032x}")})
        }
        let none: Edit = |_| {};
        let alone: Edit = |rows| _ = rows[3].attributes.insert("Level".into(), json!(9));
        let twin: Edit = |rows| _ = rows[1].attributes.insert("Level".into(), json!(9));
        let aims: Edit = |rows| value(rows, 3, "Value", reference(1));
        let aims_elsewhere: Edit = |rows| value(rows, 3, "Value", reference(2));
        let no_twins: Edit = |rows| rows[2].name = "Other".into();
        let first: Edit = |rows| (1..3).for_each(|at| value(rows, at, "UniqueId", unique(at)));
        let swapped: Edit =
            |rows| (1..3).for_each(|at| value(rows, at, "UniqueId", unique(3 - at)));
        let pushed: Edit = |rows| rows[3].settings_id = "editor:3".into();
        let pushed_elsewhere: Edit = |rows| rows[4].settings_id = "editor:3".into();
        let ahead: Edit = |rows| rows[3].parent_index = Some(4);
        for (files, studio, expected) in [
            (&[none][..], &[none][..], true),
            (&[none], &[alone], true),
            (&[none], &[twin], false),
            (&[aims], &[aims], true),
            (&[aims], &[aims_elsewhere], false),
            (&[aims, no_twins], &[aims_elsewhere, no_twins], true),
            (&[first], &[first, alone], true),
            (&[first], &[swapped], false),
            (&[first, no_twins], &[swapped, no_twins], false),
            (&[pushed], &[pushed], true),
            (&[pushed], &[pushed_elsewhere], false),
            (&[pushed, no_twins], &[pushed_elsewhere, no_twins], false),
            (&[ahead], &[ahead], false),
            (&[ahead, no_twins], &[ahead, no_twins], true),
        ] {
            let [files, studio] = [(0, files), (1, studio)].map(|(session, edits)| {
                let mut store = store(session, edits);
                let ids = settings_ids(&store).map(str::to_owned).collect::<Vec<_>>();
                let rows = store.instances.iter_mut();
                rows.for_each(|row| stabilize_instance_references(row, &ids));
                store
            });
            let kept = positional_identity_preserved(&files, &studio, Placed::default());
            assert_eq!(kept, expected, "{files:?} {studio:?}");
            let [of_files, of_studio] = [&files, &studio].map(|side| {
                let mut document = side.clone();
                let rows = document.instances.iter_mut().map(compact_row);
                let (unique_ids, meta) = rows.map(|(id, meta, _)| (id, meta)).unzip();
                CompactDocument {
                    document,
                    unique_ids,
                    meta,
                    cameras: Vec::new(),
                }
            });
            let [read_files, read_studio] = [&files, &studio].map(|side| {
                |rows: &[usize]| {
                    let rows = rows.iter().map(|&row| (row, side.instances[row].clone()));
                    Ok(rows.collect())
                }
            });
            let kept = compact_positional_identity_preserved(
                &of_files,
                &of_studio,
                &read_files,
                &read_studio,
            );
            assert_eq!(kept.unwrap(), expected, "large: {files:?} {studio:?}");
        }
    }

    fn identity_fixture() -> SettingsBytecode {
        SettingsBytecode {
            version: super::super::bytecode::SETTINGS_BINARY_VERSION,
            instances: [
                ("Workspace", "Workspace", None),
                ("Left", "Folder", Some(0)),
                ("Value", "NumberValue", Some(1)),
                ("Right", "Folder", Some(0)),
                ("Reference", "ObjectValue", Some(0)),
            ]
            .into_iter()
            .enumerate()
            .map(|(index, (name, class, parent))| {
                let mut instance = SettingsBytecodeInstance::new(
                    format!("debug:old:{index}"),
                    name.into(),
                    class.into(),
                    parent,
                );
                instance.properties.insert(
                    "UniqueId".into(),
                    json!({
                        "_type": "UniqueId", "value": format!("{:032x}", index + 1)
                    }),
                );
                if index == 4 {
                    instance.properties.insert(
                        "Value".into(),
                        json!({"_type":"Ref","settingsId":"debug:old:2"}),
                    );
                }
                instance
            })
            .collect(),
        }
    }

    #[test]
    fn native_identity_preserves_renamed_and_moved_objects_with_recycled_debug_ids() {
        let reference = identity_fixture();
        let mut observed = reference.clone();
        for (index, instance) in observed.instances.iter_mut().enumerate() {
            instance.settings_id = format!("debug:fresh:{index}");
        }
        observed.instances[4].properties.insert(
            "Value".into(),
            json!({"_type":"Ref","settingsId":"debug:fresh:2"}),
        );
        observed.instances[2].name = "Renamed".into();
        observed.instances[2].parent_index = Some(3);
        observed.instances[2]
            .attributes
            .insert("Changed".into(), json!(true));
        assert!(align_settings_ids_to_reference(&reference, &mut observed));
        assert_eq!(observed.instances[2].settings_id, "debug:old:2");
        assert_eq!(observed.instances[2].parent_index, Some(3));
        assert_eq!(
            observed.instances[4].properties["Value"]["settingsId"],
            "debug:old:2"
        );
        assert_eq!(observed.instances[2].attributes["Changed"], true);
    }

    #[test]
    fn native_identity_prevents_positional_and_contiguous_duplicate_swaps() {
        let mut reference = identity_fixture();
        reference.instances.truncate(3);
        reference.instances[1].name = "Duplicate".into();
        reference.instances[2].name = "Duplicate".into();
        reference.instances[2].class_name = "Folder".into();
        reference.instances[2].parent_index = Some(0);
        for inserted in [false, true] {
            let mut observed = reference.clone();
            observed.instances.swap(1, 2);
            for (index, instance) in observed.instances.iter_mut().enumerate() {
                instance.settings_id = format!("debug:fresh:{index}");
            }
            if inserted {
                observed.instances.push(SettingsBytecodeInstance::new(
                    "added".into(),
                    "New".into(),
                    "Folder".into(),
                    Some(0),
                ));
            }
            let SettingsAlignment::Changed(bytes) = align_settings_bytes_to_reference(
                &encode_settings_bytecode(&reference).unwrap(),
                &encode_settings_bytecode(&observed).unwrap(),
            )
            .unwrap() else {
                // Identical duplicates with preserved identities are equivalent
                // regardless of sibling enumeration when there is no addition.
                assert!(!inserted);
                assert!(align_settings_ids_to_reference(&reference, &mut observed));
                assert_eq!(observed.instances[1].settings_id, "debug:old:2");
                continue;
            };
            let aligned = decode_settings_bytecode(&bytes).unwrap();
            assert_eq!(aligned.instances[1].settings_id, "debug:old:2");
            assert_eq!(aligned.instances[2].settings_id, "debug:old:1");
        }
    }

    fn duplicate_geometry(count: usize) -> SettingsBytecode {
        let mut instances = vec![SettingsBytecodeInstance::new(
            "root".into(),
            "Workspace".into(),
            "Workspace".into(),
            None,
        )];
        for index in 0..count {
            let mut instance = SettingsBytecodeInstance::new(
                format!("editor:{index}"),
                "Wedge".into(),
                "WedgePart".into(),
                Some(0),
            );
            instance.properties.insert(
                "Position".into(),
                json!({
                    "_type": "Vector3", "x": index as f64, "y": 0, "z": 0,
                }),
            );
            instances.push(instance);
        }
        SettingsBytecode {
            version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
            instances,
        }
    }

    #[test]
    fn namesakes_pair_by_their_values_where_studio_measured_their_meshes() {
        let mut reference = duplicate_geometry(3);
        for instance in &mut reference.instances[1..] {
            instance.class_name = "MeshPart".into();
        }
        let mut observed = reference.clone();
        observed.instances[1..].reverse();
        for (index, instance) in observed.instances.iter_mut().enumerate().skip(1) {
            instance.settings_id = format!("debug:fresh:{index}");
            for (name, value) in [
                ("MeshSize", json!({"_type":"Vector3","x":1,"y":2,"z":3})),
                (
                    "PhysicalConfigData",
                    json!({"_type":"SharedString","base64":"QUJD"}),
                ),
            ] {
                instance.properties.insert(name.into(), value);
            }
        }
        assert!(align_settings_ids_to_reference(&reference, &mut observed));
        let ids = observed.instances.iter().map(|row| &*row.settings_id);
        assert_eq!(
            ids.collect::<Vec<_>>(),
            ["root", "editor:2", "editor:1", "editor:0"]
        );
        // One Studio made anew is told by what its identity tells inside it.
        for index in 1..4 {
            let unique_id = json!({"_type":"UniqueId","value":format!("{index:032x}")});
            let mut decal = SettingsBytecodeInstance::new(
                format!("decal:{index}"),
                "Decal".into(),
                "Decal".into(),
                Some(index),
            );
            decal.properties.insert("UniqueId".into(), unique_id);
            reference.instances.push(decal);
        }
        let mut observed = reference.clone();
        for (index, instance) in observed.instances.iter_mut().enumerate().skip(1) {
            instance.settings_id = format!("debug:fresh:{index}");
            match instance.parent_index {
                Some(0) => _ = (instance.properties).insert("Reflectance".into(), json!(index)),
                parent => instance.parent_index = parent.map(|parent| 4 - parent),
            }
        }
        assert!(align_settings_ids_to_reference(&reference, &mut observed));
        let ids = observed.instances.iter().map(|row| &*row.settings_id);
        assert_eq!(
            ids.collect::<Vec<_>>(),
            [
                "root", "editor:2", "editor:1", "editor:0", "decal:1", "decal:2", "decal:3"
            ]
        );
    }

    #[test]
    fn candidate_buckets_preserve_exhaustive_scores_and_ambiguity() {
        for with_references in [false, true] {
            let mut reference = duplicate_geometry(24);
            for (index, instance) in reference.instances.iter_mut().enumerate().skip(1) {
                instance.properties.clear();
                instance
                    .properties
                    .insert("Texture".into(), json!(format!("asset{}", index % 3)));
                instance.properties.insert(
                    "Face".into(),
                    json!({"_type":"EnumItem", "enumType":"NormalId", "value":index % 6}),
                );
            }
            if with_references {
                let target_id = reference.instances[2].settings_id.clone();
                reference.instances[1].properties.insert(
                    "Target".into(),
                    json!({"_type":"Ref", "settingsId":target_id}),
                );
            }
            let mut observed = reference.clone();
            observed.instances[3]
                .properties
                .insert("Texture".into(), json!("changed"));
            let reference_graph = build_reference_graph(&reference);
            let observed_graph = build_reference_graph(&observed);
            let candidates = (1..reference.instances.len()).collect::<Vec<_>>();
            for with_subtrees in [false, true] {
                let keys = (0..reference.instances.len())
                    .map(|index| index % 4 + 1)
                    .collect::<Vec<_>>();
                let subtree_keys = with_subtrees.then(|| (keys.clone(), keys));
                let (representatives, multiplicities) = identity_candidate_representatives(
                    RowSource::Full(&reference.instances),
                    &reference_graph,
                    subtree_keys.as_ref().map(|(keys, _)| keys.as_slice()),
                    &candidates,
                );
                assert!(representatives.len() < candidates.len());
                assert_eq!(multiplicities.values().sum::<usize>(), candidates.len());
                for assigned in [false, true] {
                    let assignment = (0..reference.instances.len())
                        .map(|index| assigned.then_some(index))
                        .collect::<Vec<_>>();
                    let context = IdentityScoreContext {
                        reference: RowSource::Full(&reference.instances),
                        observed: RowSource::Full(&observed.instances),
                        reference_graph: &reference_graph,
                        observed_graph: &observed_graph,
                        assigned_reference: &assignment,
                        assigned_observed: &assignment,
                        subtree_keys: subtree_keys.as_ref(),
                    };
                    for index in &candidates {
                        let winner = |indices: &[usize], grouped: bool| {
                            let mut best = None;
                            let mut winner = None;
                            let mut tied = false;
                            for &candidate in indices {
                                if let Some(score) = identity_score(&context, candidate, *index) {
                                    if best.is_none_or(|previous| score > previous) {
                                        best = Some(score);
                                        winner = Some(candidate);
                                        tied = grouped && multiplicities[&candidate] > 1;
                                    } else if best == Some(score) {
                                        tied = true;
                                    }
                                }
                            }
                            (best, tied, if tied { None } else { winner })
                        };
                        assert!(winner(&candidates, false) == winner(&representatives, true));
                    }
                }
            }
        }
        let mut reference = duplicate_geometry(2400);
        for (index, instance) in reference.instances.iter_mut().enumerate().skip(1) {
            instance.properties.clear();
            instance.properties.insert("Face".into(), json!(index % 6));
        }
        let graph = build_reference_graph(&reference);
        let candidates = (1..reference.instances.len()).collect::<Vec<_>>();
        let (representatives, multiplicities) = identity_candidate_representatives(
            RowSource::Full(&reference.instances),
            &graph,
            None,
            &candidates,
        );
        assert_eq!(representatives.len(), 6);
        assert!(multiplicities.values().all(|count| *count == 400));
    }

    fn string_value_with_properties(properties: Map<String, Value>) -> SettingsBytecode {
        SettingsBytecode {
            version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
            instances: vec![crate::settings::bytecode::SettingsBytecodeInstance {
                settings_id: "probe".to_string(),
                name: "Probe".to_string(),
                class_name: "StringValue".to_string(),
                parent_index: None,
                properties,
                attributes: Map::new(),
            }],
        }
    }

    #[test]
    fn content_uri_aliases_preserve_stores_in_both_directions_and_keep_object_content() {
        for (class, modern, legacy) in [
            ("SurfaceAppearance", "TexturePackContent", "TexturePack"),
            ("MaterialVariant", "TexturePackContent", "TexturePack"),
            ("TerrainDetail", "TexturePackContent", "TexturePack"),
            ("Decal", "TexturePackContent", "TexturePack"),
            ("UnionOperation", "Content", "AssetId"),
            ("NegateOperation", "Content", "AssetId"),
            ("IntersectOperation", "Content", "AssetId"),
            ("Shirt", "ShirtTemplateContent", "ShirtTemplate"),
            ("Pants", "PantsTemplateContent", "PantsTemplate"),
        ] {
            let document = |properties| {
                let mut document = string_value_with_properties(properties);
                document.instances[0].class_name = class.into();
                document
            };
            for uri in ["", "rbxassetid://7"] {
                let old = document(Map::from_iter([(legacy.into(), json!(uri))]));
                for value in [json!(uri), json!({"_type": "Content", "value": uri})] {
                    let new = document(Map::from_iter([
                        (modern.into(), value),
                        (legacy.into(), json!("")),
                    ]));
                    let old_bytes = encode_settings_bytecode(&old).unwrap();
                    let new_bytes = encode_settings_bytecode(&new).unwrap();
                    for (reference, observed) in
                        [(&old_bytes, &new_bytes), (&new_bytes, &old_bytes)]
                    {
                        assert!(
                            matches!(
                                align_settings_bytes_to_reference(reference, observed).unwrap(),
                                SettingsAlignment::Equivalent
                            ),
                            "{class}"
                        );
                    }
                    let mut normalized = new;
                    canonicalize_settings_property_names(&mut normalized).unwrap();
                    assert_eq!(
                        normalized.instances[0].properties,
                        old.instances[0].properties
                    );
                }
            }
            for empty in [json!(""), json!({"_type": "Content", "value": ""})] {
                let mut mirrored = document(Map::from_iter([
                    (modern.into(), empty),
                    (legacy.into(), json!("rbxassetid://7")),
                ]));
                canonicalize_settings_property_names(&mut mirrored).unwrap();
                assert_eq!(
                    mirrored.instances[0].properties,
                    Map::from_iter([(legacy.to_string(), json!("rbxassetid://7"))]),
                    "{class}"
                );
            }
            let mut object = document(Map::from_iter([(
                modern.into(),
                json!({"_type": "Ref", "pathSegments": ["Workspace", "Mesh"]}),
            )]));
            let original = object.instances[0].properties.clone();
            canonicalize_settings_property_names(&mut object).unwrap();
            assert_eq!(object.instances[0].properties, original);
            let mut conflicting = document(Map::from_iter([
                (legacy.into(), json!("rbxassetid://1")),
                (modern.into(), json!("rbxassetid://2")),
            ]));
            assert!(canonicalize_settings_property_names(&mut conflicting).is_err());
        }
        let mut unrelated =
            string_value_with_properties(Map::from_iter([("Content".into(), json!("authored"))]));
        canonicalize_settings_property_names(&mut unrelated).unwrap();
        assert_eq!(unrelated.instances[0].properties["Content"], "authored");
    }

    #[test]
    fn a_script_is_as_disabled_as_it_is_not_enabled() {
        let script = |class: &str, name: &str, value: bool| {
            let mut script =
                SettingsBytecodeInstance::new("main".into(), "Main".into(), class.into(), None);
            script.properties.insert(name.into(), json!(value));
            let mut scripts = [script];
            canonicalize_instances(&mut scripts).unwrap();
            scripts[0].properties.clone()
        };
        for class in ["Script", "LocalScript"] {
            for disabled in [false, true] {
                let files = script(class, "Disabled", disabled);
                assert_eq!(files, script(class, "Enabled", !disabled));
                assert_eq!(files["Enabled"], json!(!disabled));
            }
        }
    }

    #[test]
    fn a_property_unknown_yet_counts_only_where_both_sides_have_it() {
        let database = rbx_reflection_database::get().ok();
        let counts = |left, right| {
            let value = json!(1);
            reconciliation_property_compares(database, "Part", "NewHere", &value, left, right)
        };
        assert_eq!(
            [counts(true, false), counts(false, true), counts(true, true)],
            [false, false, true]
        );
    }

    #[test]
    fn legacy_migrated_properties_canonicalize_to_their_replacements() {
        let corner = |properties: Map<String, Value>| SettingsBytecode {
            version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
            instances: vec![crate::settings::bytecode::SettingsBytecodeInstance {
                settings_id: "corner".to_string(),
                name: "Circle".to_string(),
                class_name: "UICorner".to_string(),
                parent_index: None,
                properties,
                attributes: Map::new(),
            }],
        };
        let radius = |scale: f64| json!({"_type": "UDim", "scale": scale, "offset": 0});
        let corners = [
            "TopLeftRadius",
            "TopRightRadius",
            "BottomLeftRadius",
            "BottomRightRadius",
        ];

        let mut mixed = corner(Map::from_iter(
            [("CornerRadius", radius(1.0))]
                .into_iter()
                .chain(corners.iter().map(|name| (*name, radius(0.5))))
                .map(|(name, value)| (name.to_string(), value)),
        ));
        canonicalize_settings_property_names(&mut mixed).unwrap();
        assert_eq!(
            mixed.instances[0].properties,
            Map::from_iter(corners.iter().map(|name| (name.to_string(), radius(0.5))))
        );

        let mut legacy = corner(Map::from_iter([("CornerRadius".to_string(), radius(1.0))]));
        canonicalize_settings_property_names(&mut legacy).unwrap();
        assert_eq!(
            legacy.instances[0].properties,
            Map::from_iter(corners.iter().map(|name| (name.to_string(), radius(1.0))))
        );

        let mut font = string_value_with_properties(Map::new());
        font.instances[0].class_name = "TextLabel".to_string();
        font.instances[0]
            .properties
            .insert("Font".to_string(), json!({"_type": "Enum", "value": 3}));
        canonicalize_settings_property_names(&mut font).unwrap();
        assert!(!font.instances[0].properties.contains_key("Font"));
        assert_eq!(
            font.instances[0].properties["FontFace"]["family"],
            json!("rbxasset://fonts/families/SourceSansPro.json")
        );
    }

    #[test]
    fn a_value_saved_under_another_name_is_one_with_the_one_scripts_know() {
        let database = rbx_reflection_database::get().unwrap();
        for (class, name, saved) in [
            ("StringValue", "Archivable", "archivable"),
            ("Humanoid", "Health", "Health_XML"),
            ("IntConstrainedValue", "Value", "value"),
            ("DoubleConstrainedValue", "Value", "value"),
            ("TrussPart", "Style", "style"),
            ("MeshPart", "FluidFidelity", "FluidFidelityInternal"),
            (
                "BallSocketConstraint",
                "MaxFrictionTorque",
                "MaxFrictionTorqueXml",
            ),
        ] {
            assert!(!reconciliation_property_is_unknown_when_absent(
                Some(database),
                class,
                name
            ));
            for held in [vec![(saved, 2)], vec![(saved, 1), (name, 2)]] {
                let held = held
                    .into_iter()
                    .map(|(name, value)| (name.to_string(), json!(value)));
                let mut document = string_value_with_properties(held.collect());
                document.instances[0].class_name = class.to_string();
                let mut recorded = document.clone();
                canonicalize_settings_property_names(&mut document).unwrap();
                canonicalize_settings_property_names_recording(&mut recorded).unwrap();
                for document in [document, recorded] {
                    let one = Map::from_iter([(name.to_string(), json!(2))]);
                    assert_eq!(document.instances[0].properties, one, "{class}");
                }
            }
        }
    }

    #[test]
    fn positional_suffix_removal_preserves_surviving_ids_and_references() {
        let root = crate::settings::bytecode::SettingsBytecodeInstance::new(
            "1".to_string(),
            "ServerStorage".to_string(),
            "ServerStorage".to_string(),
            None,
        );
        let target = crate::settings::bytecode::SettingsBytecodeInstance::new(
            "editor:target".to_string(),
            "Target".to_string(),
            "Folder".to_string(),
            Some(0),
        );
        let mut holder = crate::settings::bytecode::SettingsBytecodeInstance::new(
            "editor:holder".to_string(),
            "Holder".to_string(),
            "ObjectValue".to_string(),
            Some(0),
        );
        holder.properties.insert(
            "Value".to_string(),
            json!({"_type": "Ref", "settingsId": "editor:target"}),
        );
        let removed = crate::settings::bytecode::SettingsBytecodeInstance::new(
            "editor:removed".to_string(),
            "Removed".to_string(),
            "Folder".to_string(),
            Some(0),
        );
        let reference = SettingsBytecode {
            version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
            instances: vec![root.clone(), target.clone(), holder.clone(), removed],
        };
        let mut observed_target = target;
        observed_target.settings_id = "debug:0_12".to_string();
        let mut observed_holder = holder;
        observed_holder.settings_id = "debug:0_13".to_string();
        observed_holder.properties.insert(
            "Value".to_string(),
            json!({"_type": "Ref", "settingsId": "debug:0_12"}),
        );
        let observed = SettingsBytecode {
            version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
            instances: vec![root, observed_target, observed_holder],
        };

        let SettingsAlignment::Changed(aligned) = align_settings_bytes_to_reference(
            &encode_settings_bytecode(&reference).unwrap(),
            &encode_settings_bytecode(&observed).unwrap(),
        )
        .unwrap() else {
            panic!("suffix removal must produce changed settings bytes");
        };
        let mut aligned = decode_settings_bytecode(&aligned).unwrap();
        stabilize_settings_reference_ids(&mut aligned);

        assert_eq!(aligned.instances.len(), 3);
        assert_eq!(aligned.instances[1].settings_id, "editor:target");
        assert_eq!(aligned.instances[2].settings_id, "editor:holder");
        assert_eq!(
            aligned.instances[2].properties["Value"]["settingsId"],
            "editor:target"
        );
    }

    /// Two stores of the same instances align by those that hold other values
    /// as their whole documents do.
    #[test]
    fn stores_of_the_same_instances_align_by_their_unlike_rows_as_whole_documents_do() {
        let instance = |id: &str, class: &str, parent, properties: Value| {
            let mut instance =
                SettingsBytecodeInstance::new(id.into(), class.into(), class.into(), parent);
            instance.properties = properties.as_object().unwrap().clone();
            instance
        };
        let store = |changes: &[(usize, &str, Value)]| {
            let mut instances = vec![
                instance(
                    "root",
                    "Workspace",
                    None,
                    json!({"CurrentCamera": {"_type": "Ref", "settingsId": "store:camera"}}),
                ),
                instance(
                    "store:camera",
                    "Camera",
                    Some(0),
                    json!({"FieldOfView": 70}),
                ),
                instance("store:part", "Part", Some(0), json!({"Transparency": 0.1})),
                instance(
                    "22a2",
                    "ObjectValue",
                    Some(0),
                    json!({"Value": {"_type": "Ref", "settingsId": "store:part"}}),
                ),
                instance(
                    "store:link",
                    "PackageLink",
                    Some(2),
                    json!({"VersionNumber": 1}),
                ),
                instance("debug:0_7", "Decal", Some(2), json!({"Transparency": 0})),
                instance("debug:0_8", "Fire", Some(2), json!({"Heat": 1})),
                instance("debug:0_9", "Fire", Some(2), json!({"Heat": 2})),
                instance(
                    "debug:0_10",
                    "Fire",
                    Some(2),
                    json!({
                        "Heat": 3,
                        "UniqueId": {"_type": "UniqueId", "value": "00000000000000000000000000000b01"},
                    }),
                ),
                instance("debug:0_11", "Smoke", Some(7), json!({"Opacity": 1})),
                instance("debug:0_12", "Smoke", Some(8), json!({"Opacity": 1})),
            ];
            instances.extend((0..9_000).map(|index| {
                let id = format!("store:{index}");
                SettingsBytecodeInstance::new(id, format!("F{index}"), "Folder".into(), Some(0))
            }));
            for (row, name, value) in changes {
                (instances[*row].properties).insert((*name).into(), value.clone());
            }
            let version = SETTINGS_BINARY_VERSION;
            encode_settings_bytecode(&SettingsBytecode { version, instances }).unwrap()
        };
        let documents = |alignment| match alignment {
            SettingsAlignment::Equivalent => None,
            SettingsAlignment::Changed(bytes) => {
                let mut document = decode_settings_bytecode(&bytes).unwrap();
                stabilize_settings_reference_ids(&mut document);
                Some(document.instances)
            }
        };
        let reference = store(&[]);
        for (changes, in_place, equivalent) in [
            (vec![(2, "Transparency", json!(0.75))], true, false),
            (vec![(2, "Transparency", json!(0.1_f32))], true, true),
            (
                vec![(3, "Value", json!({"_type": "Ref", "instanceIndex": 3}))],
                true,
                true,
            ),
            (
                vec![(3, "Value", json!({"_type": "Ref", "instanceIndex": 2}))],
                true,
                false,
            ),
            (vec![(4, "VersionNumber", json!(2))], true, true),
            (vec![(5, "Transparency", json!(0.5))], true, false),
            (vec![(6, "Heat", json!(5))], false, false),
            (vec![(8, "Heat", json!(5))], true, false),
            (vec![(9, "Opacity", json!(0.5))], false, false),
            (vec![(10, "Opacity", json!(0.5))], true, false),
            (
                vec![
                    (4, "VersionNumber", json!(2)),
                    (1, "FieldOfView", json!(50)),
                ],
                true,
                false,
            ),
            (
                vec![(
                    2,
                    "UniqueId",
                    json!({"_type": "UniqueId", "value": "00000000000000000000000000000a01"}),
                )],
                false,
                false,
            ),
        ] {
            let observed = store(&changes);
            let told = aligned_in_place(&reference, &observed).unwrap();
            assert_eq!(told.is_some(), in_place, "{changes:?}");
            let whole = align_settings_documents(
                decode_settings_bytecode(&reference).unwrap(),
                decode_settings_bytecode(&observed).unwrap(),
                AlignmentInput {
                    observed_bytes: ObservedBytes::Given(&observed),
                    keep_viewport_camera: false,
                    cache_key: None,
                    started: Instant::now(),
                    stored_as_observed: None,
                    previous: Some(&reference),
                },
            );
            let whole = documents(whole.unwrap());
            assert_eq!(whole.is_none(), equivalent, "{changes:?}");
            if let Some(told) = told {
                assert_eq!(documents(told), whole, "{changes:?}");
            }
        }
    }

    #[test]
    fn duplicate_siblings_align_by_outgoing_references() {
        let root = crate::settings::bytecode::SettingsBytecodeInstance::new(
            "root".to_string(),
            "Workspace".to_string(),
            "Workspace".to_string(),
            None,
        );
        let target = |id: &str, name: &str| {
            crate::settings::bytecode::SettingsBytecodeInstance::new(
                id.to_string(),
                name.to_string(),
                "Folder".to_string(),
                Some(0),
            )
        };
        let holder = |id: &str, target: &str| {
            let mut instance = crate::settings::bytecode::SettingsBytecodeInstance::new(
                id.to_string(),
                "Duplicate".to_string(),
                "ObjectValue".to_string(),
                Some(0),
            );
            instance.properties.insert(
                "Value".to_string(),
                json!({"_type": "Ref", "settingsId": target}),
            );
            instance
        };
        let reference = SettingsBytecode {
            version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
            instances: vec![
                root.clone(),
                target("editor:target-a", "TargetA"),
                target("editor:target-b", "TargetB"),
                holder("editor:holder-a", "editor:target-a"),
                holder("editor:holder-b", "editor:target-b"),
            ],
        };
        let observed = SettingsBytecode {
            version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
            instances: vec![
                root,
                target("debug:target-a", "TargetA"),
                target("debug:target-b", "TargetB"),
                holder("debug:holder-b", "debug:target-b"),
                holder("debug:holder-a", "debug:target-a"),
            ],
        };

        assert!(matches!(
            align_settings_bytes_to_reference(
                &encode_settings_bytecode(&reference).unwrap(),
                &encode_settings_bytecode(&observed).unwrap(),
            )
            .unwrap(),
            SettingsAlignment::Equivalent
        ));
    }

    #[test]
    fn a_reference_given_another_twin_moves_neither() {
        let held = |prefix: &str, light: [u8; 5], target: usize| {
            let instance = |id: &str, name: &str, class: &str, parent| {
                SettingsBytecodeInstance::new(
                    format!("{prefix}:{id}"),
                    name.into(),
                    class.into(),
                    parent,
                )
            };
            let mut instances = vec![instance("0", "Workspace", "Workspace", None)];
            for (at, light) in light.into_iter().enumerate() {
                let mut brick = instance(&(at + 1).to_string(), "Brick", "Part", Some(0));
                brick.attributes.insert("Light".into(), json!(light));
                instances.push(brick);
            }
            let mut near = instance("6", "Near", "ObjectValue", Some(0));
            let to = json!({"_type": "Ref", "settingsId": format!("{prefix}:{target}")});
            near.properties.insert("Value".into(), to);
            instances.push(near);
            SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances,
            }
        };
        let reference = held("editor", [1, 7, 7, 4, 5], 4);
        for light in [[1, 9, 9, 4, 5], [1, 9, 9, 4, 8], [1, 9, 9, 8, 5]] {
            let mut observed = held("debug", light, 5);
            let stores = [&reference, &observed].map(encode_settings_bytecode);
            let [one, other] = stores.map(Result::unwrap);
            let (ids, _) = match_block_stores_compact(&one, &other).unwrap().unwrap();
            assert!(align_settings_ids_to_reference(&reference, &mut observed));
            for (row, instance) in observed.instances.iter().enumerate() {
                assert_eq!(instance.settings_id, format!("editor:{row}"), "{light:?}");
                assert_eq!(ids[row], instance.settings_id, "{light:?}");
            }
            let near = &observed.instances[6].properties["Value"]["settingsId"];
            assert_eq!(near, "editor:5", "{light:?}");
        }
    }

    /// Where nothing twins hold tells them, what stands below them does, and
    /// then their order.
    #[test]
    fn twins_whose_values_all_changed_keep_their_ids_by_what_they_hold() {
        let store = |session: &str, twins: &str| {
            let mut instances = Vec::new();
            let mut add = |id: String, name: String, class: &str, parent| {
                let id = format!("{session}:{id}");
                instances.push(SettingsBytecodeInstance::new(
                    id,
                    name,
                    class.into(),
                    parent,
                ));
                instances.len() - 1
            };
            add("root".into(), "Workspace".into(), "Workspace", None);
            let mut children = Vec::new();
            for (at, below) in twins.chars().enumerate() {
                let twin = add(at.to_string(), "Twin".into(), "Folder", Some(0));
                let child = add(format!("{at}-{below}"), below.into(), "Part", Some(twin));
                children.push((child, below));
            }
            for (child, below) in children {
                let child = &mut instances[child];
                if below == 'H' {
                    let id = json!({"_type": "UniqueId", "value": format!("{:032x}", 7)});
                    child.properties.insert("UniqueId".into(), id);
                }
                let level = json!(format!("{session} {child:?}"));
                child.attributes.insert("Level".into(), level);
            }
            let version = SETTINGS_BINARY_VERSION;
            SettingsBytecode { version, instances }
        };
        for (files, studio, expected) in [
            ("AABB", "BBAA", [2, 3, 0, 1].as_slice()),
            ("ABB", "BB", &[1, 2]),
            ("AAAH", "BAAH", &[0, 1, 2, 3]),
        ] {
            let (files, mut studio) = (store("editor", files), store("debug", studio));
            assert!(align_settings_ids_to_reference(&files, &mut studio));
            let twins = studio.instances.iter().filter(|row| row.name == "Twin");
            let ids = twins.map(|row| row.settings_id.clone()).collect::<Vec<_>>();
            let expected = expected.iter().map(|at| format!("editor:{at}"));
            assert_eq!(ids, expected.collect::<Vec<_>>());
        }
    }

    /// A large store takes the ids a small one does, and a pull remembers what
    /// it wrote only where Studio numbers the instances as the files do.
    #[test]
    fn a_large_store_takes_the_ids_of_a_small_one() {
        let store = |ids: &str, names: [&str; 4], levels: [usize; 4]| {
            let row = |at: usize, name: &str, parent| {
                let id = format!("{ids}{at}");
                SettingsBytecodeInstance::new(id, name.into(), "Folder".into(), parent)
            };
            let mut instances = vec![row(0, "Root", None)];
            for (at, (name, level)) in names.into_iter().zip(levels).enumerate() {
                let mut row = row(at + 1, name, Some(0));
                row.attributes.insert("Level".into(), json!(level));
                instances.push(row);
            }
            let version = SETTINGS_BINARY_VERSION;
            encode_settings_bytecode(&SettingsBytecode { version, instances }).unwrap()
        };
        let twins = ["Twin", "Twin", "One", "Two"];
        let swapped = ["Twin", "Twin", "Two", "One"];
        let (before, other, twin) = ([1, 2, 3, 4], [1, 2, 3, 9], [1, 9, 3, 4]);
        for (files, studio, names, levels, is_remembered) in [
            ("debug:0_", "debug:0_", twins, other, true),
            ("debug:0_", "debug:0_", twins, twin, false),
            ("debug:0_", "debug:1_", twins, other, false),
            ("debug:0_", "debug:0_", swapped, other, false),
            ("editor:", "editor:", twins, other, true),
            ("editor:", "editor:", twins, twin, true),
            ("editor:", "debug:1_", twins, twin, false),
        ] {
            let case = format!("{files} {studio} {names:?} {levels:?}");
            let (files, studio) = (store(files, twins, before), store(studio, names, levels));
            let StreamingAlignmentPlan::Changed {
                aligned_ids,
                stored_as_observed,
                ..
            } = planned(&files, &studio)
            else {
                panic!("{case}: nothing changed");
            };
            let aligned = align_pulled_settings_bytes_to_reference(&files, &studio).unwrap();
            let SettingsAlignment::Changed(aligned) = aligned else {
                panic!("{case}: nothing changed in a small one");
            };
            let aligned = decoded_test_document(&aligned);
            assert!(settings_ids(&aligned).eq(&aligned_ids), "{case}");
            assert_eq!(stored_as_observed, is_remembered, "{case}");
        }
    }

    #[test]
    fn workspace_camera_viewport_values_do_not_affect_reconciliation() {
        let mut root = SettingsBytecodeInstance::new(
            "root".to_string(),
            "Workspace".to_string(),
            "Workspace".to_string(),
            None,
        );
        root.properties.insert(
            "CurrentCamera".into(),
            json!({"_type": "Ref", "settingsId": "camera"}),
        );
        let mut camera = SettingsBytecodeInstance::new(
            "camera".to_string(),
            "Camera".to_string(),
            "Camera".to_string(),
            Some(0),
        );
        camera.properties.insert(
            "CFrame".to_string(),
            json!({"_type": "CFrame", "components": [0.0, 1.0, 2.0]}),
        );
        let reference = SettingsBytecode {
            version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
            instances: vec![root.clone(), camera.clone()],
        };
        let mut observed = reference.clone();
        observed.instances[1].properties.insert(
            "CFrame".to_string(),
            json!({"_type": "CFrame", "components": [100.0, 200.0, 300.0]}),
        );

        assert!(settings_documents_positionally_equivalent(
            &reference, &observed
        ));
        assert!(settings_documents_equivalent(&reference, &observed));
        align_reconciliation_protected_workspace_cameras(&reference, &mut observed);
        assert_eq!(
            observed.instances[1].properties,
            reference.instances[1].properties
        );

        let folder = SettingsBytecodeInstance::new(
            "folder".to_string(),
            "Folder".to_string(),
            "Folder".to_string(),
            Some(0),
        );
        camera.parent_index = Some(1);
        let nested_reference = SettingsBytecode {
            version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
            instances: vec![root, folder, camera],
        };
        let mut nested_observed = nested_reference.clone();
        nested_observed.instances[2].properties.insert(
            "CFrame".to_string(),
            json!({"_type": "CFrame", "components": [9.0]}),
        );
        assert!(settings_documents_equivalent(
            &nested_reference,
            &nested_observed
        ));
        nested_observed.instances[0]
            .properties
            .remove("CurrentCamera");
        assert!(!settings_documents_equivalent(
            &nested_reference,
            &nested_observed
        ));
    }

    #[test]
    fn cframe_rotation_roundtrip_preserves_position_and_real_edit_detection() {
        let expected = json!({"_type": "CFrame", "components":
            [0, 10, 500, 1, 0, 0, 0, 1, 0, 0, 0, 1]});
        for drift in [
            1.1920928955078125e-6,
            1.6689300537109375e-6,
            8.940696716308594e-6,
        ] {
            let mut observed = expected.clone();
            observed["components"][3] = json!(1.0 + drift);
            observed["components"][11] = json!(1.0 + drift);
            assert!(reconciliation_property_values_equal(
                "Part",
                "CFrame",
                Some(&expected),
                Some(&observed),
            ));
            assert!(reconciliation_values_equal(&observed, &expected, false));
            observed["components"][0] = json!(0.001);
            assert!(!reconciliation_values_equal(&expected, &observed, false));
            assert!(!reconciliation_values_equal(
                &json!(1.0),
                &json!(1.0 + drift),
                true
            ));
        }
        for (index, value) in [(3, 1.00001), (4, 0.00001), (0, 0.001), (2, 500.001)] {
            let mut edited = expected.clone();
            edited["components"][index] = json!(value);
            assert!(!reconciliation_values_equal(&expected, &edited, false));
        }
        let mut malformed = expected.clone();
        malformed["components"][3] = Value::Null;
        assert!(!reconciliation_values_equal(&expected, &malformed, false));
        malformed["components"] = json!([0, 10, 500]);
        assert!(!reconciliation_values_equal(&expected, &malformed, false));
    }

    #[test]
    fn positional_id_alignment_keeps_the_ids_of_references_into_other_services() {
        let outside = path_reference("ReplicatedStorage", "Target", "2");
        let reference = reference_test_document("kept", &outside);
        let mut observed = reference_test_document("2", &outside);
        assert!(align_settings_ids_to_reference(&reference, &mut observed));
        assert_eq!(observed.instances[1].settings_id, "kept");
        assert_eq!(held_value(&observed, "Holder"), outside);
    }

    #[test]
    fn id_alignment_keeps_the_ids_of_references_into_other_services() {
        let outside = path_reference("ReplicatedStorage", "Target", "2");
        let reference = with_inside_holder(reference_test_document("kept", &outside), "kept");
        let mut observed = with_inside_holder(reference_test_document("2", &outside), "2");
        observed.instances.swap(2, 3);
        assert!(align_settings_ids_to_reference(&reference, &mut observed));
        assert_eq!(held_value(&observed, "Holder"), outside);
        assert_eq!(held_value(&observed, "Second")["settingsId"], "kept");
    }

    #[test]
    fn contiguous_id_alignment_keeps_the_ids_of_references_into_other_services() {
        let outside = path_reference("ReplicatedStorage", "Target", "2");
        let reference = reference_test_document("kept", &outside);
        let observed = with_inside_holder(reference_test_document("2", &outside), "2");
        let SettingsAlignment::Changed(aligned) = align_settings_bytes_to_reference(
            &encode_settings_bytecode(&reference).unwrap(),
            &encode_settings_bytecode(&observed).unwrap(),
        )
        .unwrap() else {
            panic!("an added instance must change the store");
        };
        let aligned = decoded_test_document(&aligned);
        assert_eq!(aligned.instances[1].settings_id, "kept");
        assert_eq!(held_value(&aligned, "Holder"), outside);
        assert_eq!(held_value(&aligned, "Second")["settingsId"], "kept");
    }

    #[test]
    fn added_instances_get_the_same_ids_whichever_way_they_are_told() {
        let mut files = duplicate_geometry(12);
        for (index, instance) in files.instances.iter_mut().enumerate().skip(1) {
            instance.settings_id = format!("debug:{index}");
        }
        // Studio opened the place again and gave instances the files lack
        // the ids the files hold for others.
        let mut studio = files.clone();
        for index in 1..=12 {
            studio.instances.push(SettingsBytecodeInstance::new(
                format!("debug:{index}"),
                format!("New{index}"),
                "Part".into(),
                Some(0),
            ));
            studio.instances[index].settings_id = format!("debug:1{index:02}");
        }
        let (mut by_matching, mut by_place) = (studio.clone(), studio);
        assert!(align_settings_ids_by_matching(&files, &mut by_matching));
        assert!(matches!(
            align_settings_ids_for_contiguous_structural_change(&mut files.clone(), &mut by_place),
            ContiguousStructuralAlignment::Aligned { .. }
        ));
        let made = (0..12).map(|made| format!("reconcile:{made:x}"));
        let expected = settings_ids(&files).map(str::to_string).chain(made);
        assert!(settings_ids(&by_matching).eq(expected));
        assert_eq!(by_matching.instances, by_place.instances);
    }

    #[test]
    fn the_namesakes_left_of_several_keep_their_ids() {
        let mut reference = duplicate_geometry(4);
        let mut holder = SettingsBytecodeInstance::new(
            "editor:holder".into(),
            "Holder".into(),
            "ObjectValue".into(),
            Some(0),
        );
        let last = json!({"_type": "Ref", "settingsId": "editor:3"});
        holder.properties.insert("Value".into(), last);
        reference.instances.push(holder);
        for lost in [&[1, 3][..], &[2], &[1], &[1, 2, 3]] {
            let mut observed = reference.clone();
            let mut at = 0..;
            observed
                .instances
                .retain(|_| !lost.contains(&at.next().unwrap()));
            let expected = encode_settings_bytecode(&observed).unwrap();
            for instance in &mut observed.instances[1..] {
                instance.settings_id = instance.settings_id.replace("editor", "debug");
            }
            let holder = observed.instances.last_mut().unwrap();
            let last = json!({"_type": "Ref", "settingsId": "debug:3"});
            holder.properties.insert("Value".into(), last);
            let SettingsAlignment::Changed(aligned) = align_settings_bytes_to_reference(
                &encode_settings_bytecode(&reference).unwrap(),
                &encode_settings_bytecode(&observed).unwrap(),
            )
            .unwrap() else {
                panic!("a lost instance must change the store");
            };
            let [aligned, expected] =
                [&aligned, &expected].map(|store| decoded_test_document(store).instances);
            assert_eq!(aligned, expected, "{lost:?}");
        }
    }

    #[test]
    fn a_pull_keeps_a_pushed_identity_on_the_instance_studio_renamed() {
        // Studio renamed the pushed folder and a new folder took its name.
        // The capture names the pushed instance by its store id.
        assert_eq!(
            pulled_ids_after_a_push(&[
                ("debug:0_10", "Shared"),
                ("editor:6c71", "RefTargetMoved"),
                ("debug:0_31", "RefTarget"),
            ]),
            named_ids(&[
                ("Shared", "debug:0_10"),
                ("RefTargetMoved", "editor:6c71"),
                ("RefTarget", "debug:0_31"),
            ])
        );
        // A rename alone, and a new folder beside the pushed one.
        assert_eq!(
            pulled_ids_after_a_push(
                &[("debug:0_10", "Shared"), ("editor:6c71", "RefTargetMoved"),]
            ),
            named_ids(&[("Shared", "debug:0_10"), ("RefTargetMoved", "editor:6c71")])
        );
        assert_eq!(
            pulled_ids_after_a_push(&[
                ("debug:0_10", "Shared"),
                ("editor:6c71", "RefTarget"),
                ("debug:0_31", "Other"),
            ]),
            named_ids(&[
                ("Shared", "debug:0_10"),
                ("RefTarget", "editor:6c71"),
                ("Other", "debug:0_31"),
            ])
        );
    }

    #[test]
    fn a_pull_keeps_a_pushed_identity_when_the_new_instance_comes_first() {
        assert_eq!(
            pulled_ids_after_a_push(&[
                ("debug:0_10", "Shared"),
                ("debug:0_31", "RefTarget"),
                ("editor:6c71", "RefTargetMoved"),
            ]),
            named_ids(&[
                ("Shared", "debug:0_10"),
                ("RefTarget", "debug:0_31"),
                ("RefTargetMoved", "editor:6c71"),
            ])
        );
    }

    fn decoded_test_document(bytes: &[u8]) -> SettingsBytecode {
        let mut document = decode_settings_bytecode(bytes).unwrap();
        stabilize_settings_reference_ids(&mut document);
        document
    }

    fn held_value(document: &SettingsBytecode, holder: &str) -> Value {
        document
            .instances
            .iter()
            .find(|instance| instance.name == holder)
            .unwrap()
            .properties["Value"]
            .clone()
    }

    fn named_ids(ids: &[(&str, &str)]) -> Vec<(String, String)> {
        ids.iter()
            .map(|(name, id)| (name.to_string(), id.to_string()))
            .collect()
    }

    fn path_reference(service: &str, name: &str, id: &str) -> Value {
        json!({
            "_type": "Ref",
            "settingsId": id,
            "pathSegments": [service, name],
            "pathOrdinals": [1, 1],
        })
    }

    /// The ids a pull of ReplicatedStorage leaves, by name. The store is as
    /// `ba --push` left it: RefTarget is the editor's `editor:6c71`, and no
    /// pull has recorded Studio's identity for it. `captured` are the
    /// children Studio has now, as (id, name).
    fn pulled_ids_after_a_push(captured: &[(&str, &str)]) -> Vec<(String, String)> {
        let instance = |id: &str, name: &str, unique_id: Option<usize>| {
            let mut instance = SettingsBytecodeInstance::new(
                id.to_string(),
                name.to_string(),
                if id == "1" { name } else { "Folder" }.to_string(),
                (id != "1").then_some(0),
            );
            if let Some(unique_id) = unique_id {
                instance.properties.insert(
                    "UniqueId".to_string(),
                    json!({"_type": "UniqueId", "value": format!("{unique_id:032x}")}),
                );
            }
            instance
        };
        let document = |children: Vec<SettingsBytecodeInstance>| SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: std::iter::once(instance("1", "ReplicatedStorage", None))
                .chain(children)
                .collect(),
        };
        let store = document(vec![
            instance("debug:0_10", "Shared", Some(1)),
            instance("editor:6c71", "RefTarget", None),
        ]);
        let captured = document(
            captured
                .iter()
                .enumerate()
                .map(|(index, (id, name))| {
                    let unique_id = if *name == "Shared" { 1 } else { index + 2 };
                    instance(id, name, Some(unique_id))
                })
                .collect(),
        );
        let SettingsAlignment::Changed(aligned) = align_settings_bytes_to_reference(
            &encode_settings_bytecode(&store).unwrap(),
            &encode_settings_bytecode(&captured).unwrap(),
        )
        .unwrap() else {
            panic!("a renamed or an added instance must change the store");
        };
        decoded_test_document(&aligned)
            .instances
            .into_iter()
            .skip(1)
            .map(|instance| (instance.name, instance.settings_id))
            .collect()
    }

    fn reference_test_document(target_id: &str, value: &Value) -> SettingsBytecode {
        let instance = |id: &str, name: &str, class_name: &str, parent| {
            SettingsBytecodeInstance::new(
                id.to_string(),
                name.to_string(),
                class_name.to_string(),
                parent,
            )
        };
        let mut holder = instance("holder", "Holder", "ObjectValue", Some(0));
        holder.properties.insert("Value".to_string(), value.clone());
        SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![
                instance("ws", "Workspace", "Workspace", None),
                instance(target_id, "A", "Folder", Some(0)),
                holder,
            ],
        }
    }

    fn with_inside_holder(mut document: SettingsBytecode, target_id: &str) -> SettingsBytecode {
        let mut second = SettingsBytecodeInstance::new(
            "second".to_string(),
            "Second".to_string(),
            "ObjectValue".to_string(),
            Some(0),
        );
        second.properties.insert(
            "Value".to_string(),
            path_reference("Workspace", "A", target_id),
        );
        document.instances.push(second);
        document
    }
}

#[cfg(test)]
mod never_serialized_properties {
    use super::*;

    #[test]
    fn text_is_the_bytes_a_capture_gives_for_it() {
        let bytes = serde_json::json!({"_type": "BinaryString", "base64": "eA=="});
        for (text, same) in [("x", true), ("xx", false), ("eA==", false)] {
            let text = serde_json::json!(text);
            for [left, right] in [[&text, &bytes], [&bytes, &text]] {
                let equal = reconciliation_property_values_equal;
                let equal = equal("PlayerRole", "Text", Some(left), Some(right));
                assert_eq!(equal, same, "{text}");
            }
        }
    }

    #[test]
    fn values_studio_rewrites_while_loading_a_place_are_one_value() {
        let equal = |class: &str, name: &str, left: serde_json::Value, right: serde_json::Value| {
            reconciliation_property_values_equal(class, name, Some(&left), Some(&right))
        };
        let time = |text: &str| serde_json::json!(text);
        assert!(equal(
            "Lighting",
            "TimeOfDay",
            time("-10:35:20"),
            time("13:24:40")
        ));
        assert!(equal(
            "Lighting",
            "TimeOfDay",
            time("25:00"),
            time("01:00:00")
        ));
        assert!(!equal(
            "Lighting",
            "TimeOfDay",
            time("13:24:41"),
            time("13:24:40")
        ));
        assert_eq!(
            canonical_time_of_day("-10:35:20").as_deref(),
            Some("13:24:40")
        );
        assert_eq!(
            canonical_time_of_day("14:00:00").as_deref(),
            Some("14:00:00")
        );
        assert_eq!(canonical_time_of_day("noon"), None);
        let turned = |x: f64, z: f64| {
            let angles = serde_json::json!({"_type": "Vector3", "x": x, "y": -179.999_984, "z": z});
            let half = serde_json::json!({"_type": "Vector3", "x": 0.0, "y": 180.0, "z": 90.0});
            equal("DragDetector", "Orientation", angles, half)
        };
        assert!(turned(-0.0, 90.0) && !turned(1.0, 90.0) && !turned(0.0, -90.0));

        let table = |base64: &str| serde_json::json!({"_type": "BinaryString", "base64": base64});
        assert!(equal(
            "AnimationRigData",
            "transform",
            table("AQAAABUAAAAAAAAAAgAAAAsAAAA="),
            table("AgAAABUAAAAAAAAAAgAAAAwAAAA=")
        ));
        assert!(!equal(
            "AnimationRigData",
            "label",
            table("AQAAABUAAAAAAAAAAgAAAAsAAAA="),
            serde_json::json!("AgAAABUAAAAAAAAAAgAAAAwAAAA=")
        ));
        assert!(!equal(
            "KeyframeSequence",
            "GuidBinaryString",
            table("AQAAABUAAAAAAAAAAgAAAAsAAAA="),
            table("AgAAABUAAAAAAAAAAgAAAAwAAAA=")
        ));

        assert!(equal(
            "HumanoidDescription",
            "FrontAccessory",
            serde_json::json!("10550727846,13600579295,14215737975"),
            serde_json::json!("14215737975,13600579295,10550727846")
        ));
        assert!(!equal(
            "HumanoidDescription",
            "FrontAccessory",
            serde_json::json!("10550727846,13600579295"),
            serde_json::json!("14215737975,13600579295,10550727846")
        ));

        assert!(equal(
            "HumanoidDescription",
            "EmotesDataInternal",
            serde_json::json!("Shrug^3576968026^\\Hello^3576686446^\\"),
            serde_json::json!("Hello^3576686446^\\Shrug^3576968026^\\")
        ));
        assert!(!equal(
            "HumanoidDescription",
            "EquippedEmotesDataInternal",
            serde_json::json!("1^Hello\\2^Stadium\\"),
            serde_json::json!("1^Hello\\2^Shrug\\")
        ));

        let font = |face: &str, weight: &str| {
            serde_json::json!({
                "_type": "Font",
                "family": "rbxasset://fonts/families/LegacyArial.json",
                "weight": weight,
                "style": "Normal",
                "cachedFaceId": face,
            })
        };
        assert!(equal(
            "TextBox",
            "FontFace",
            font("rbxasset://fonts/arial.ttf", "Regular"),
            font("rbxasset://fonts/Arimo-Regular.ttf", "Regular")
        ));
        assert!(!equal(
            "TextBox",
            "FontFace",
            font("rbxasset://fonts/arial.ttf", "Regular"),
            font("rbxasset://fonts/arial.ttf", "Bold")
        ));
        assert!(
            reconciliation_property_values_equal(
                "TextBox",
                "FontFace",
                Some(&font("rbxasset://fonts/arial.ttf", "Regular")),
                None
            ),
            "the legacy face file of the default family is the default font"
        );
        let untyped = serde_json::json!({
            "family": "rbxasset://fonts/families/GothamSSm.json",
            "weight": "Medium",
            "style": "Normal",
            "cachedFaceId": "rbxasset://fonts/GothamSSm-Medium.otf",
        });
        let mut files = Map::new();
        files.insert("FontFace".to_string(), untyped);
        assert!(
            reconciliation_maps_equal("BubbleChatConfiguration", &files, &Map::new()),
            "a store spells a font by its fields; the default's cached face differs"
        );
        let colored = |name: &str, r: f64| {
            let color = serde_json::json!({"_type": "Color3", "r": r, "g": 0.0, "b": 0.0});
            Map::from_iter([(name.to_string(), color)])
        };
        for (class, name, alike) in [
            ("Part", "Color", true),
            ("Frame", "BackgroundColor3", false),
        ] {
            let (file, studio) = (colored(name, 0.38823), colored(name, 99.0 / 255.0));
            assert_eq!(reconciliation_maps_equal(class, &file, &studio), alike);
        }
        let mut studio = Map::new();
        studio.insert(
            "C0".to_string(),
            serde_json::json!({"_type": "CFrame", "components": [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]}),
        );
        let mut saved = Map::new();
        saved.insert(
            "C0".to_string(),
            serde_json::json!({"_type": "CFrame", "components": [0.0, 0.0, 0.0, 0.9999996423721313, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, -0.9999996423721313]}),
        );
        assert!(
            reconciliation_maps_equal("Weld", &saved, &studio),
            "the first pairing and the reconciled-state check accept the re-derived axis"
        );

        let cframe = |rotation: [f64; 9]| {
            let mut components = vec![
                0.2833123803138733,
                9.715829219203442e-05,
                0.0003780018596444279,
            ];
            components.extend(rotation);
            serde_json::json!({"_type": "CFrame", "components": components})
        };
        let identity = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
        assert!(equal(
            "Weld",
            "C0",
            cframe([
                0.9999996423721313,
                0.0,
                0.0,
                0.0,
                1.0,
                0.0,
                0.0,
                0.0,
                -0.9999996423721313
            ]),
            cframe(identity)
        ));
        assert!(!equal(
            "Weld",
            "C0",
            cframe([0.0, 0.0, 1.0, 0.0, 1.0, 0.0, -1.0, 0.0, 0.0]),
            cframe(identity)
        ));
        assert!(
            !equal(
                "Weld",
                "C0",
                cframe([1.00001, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
                cframe(identity)
            ),
            "a saved rotation Studio keeps is compared as saved"
        );
    }

    #[test]
    fn terrain_physics_cache_alignment_requires_identical_voxels() {
        let grid = |bytes: &str| serde_json::json!({"_type": "BinaryString", "base64": base64::encode(bytes)});
        let properties = |voxels: &str, cache: &str| {
            Map::from_iter([
                ("SmoothGrid".into(), grid(voxels)),
                ("PhysicsGrid".into(), grid(cache)),
            ])
        };
        let saved = properties("voxels", "saved cache");
        let rebuilt = properties("voxels", "rebuilt cache");
        let edited = properties("painted voxels", "rebuilt cache");
        assert!(reconciliation_maps_equal("Terrain", &saved, &rebuilt));
        assert!(reconciliation_maps_equal("Terrain", &rebuilt, &saved));
        assert!(!reconciliation_maps_equal("Terrain", &saved, &edited));
        assert!(!terrain_physics_caches_match("Part", &saved, &rebuilt));
        assert!(!terrain_physics_caches_match(
            "Terrain",
            &saved,
            &Map::new()
        ));
        let mut missing_voxels = rebuilt.clone();
        missing_voxels.remove("SmoothGrid");
        assert!(!reconciliation_maps_equal(
            "Terrain",
            &saved,
            &missing_voxels
        ));
        for (voxels, held_by_none) in [("\u{1}\u{5}", true), ("voxels", false)] {
            let with = Map::from_iter([("SmoothGrid".into(), grid(voxels))]);
            let without = Map::new();
            assert_eq!(
                reconciliation_maps_equal("Terrain", &with, &without),
                held_by_none
            );
            assert_eq!(
                reconciliation_maps_equal("Terrain", &without, &with),
                held_by_none
            );
        }
        assert!(!reconciliation_property_values_equal(
            "Terrain",
            "PhysicsGrid",
            saved.get("PhysicsGrid"),
            rebuilt.get("PhysicsGrid")
        ));

        let document = |properties| {
            let mut terrain = SettingsBytecodeInstance::new(
                "terrain".into(),
                "Terrain".into(),
                "Terrain".into(),
                None,
            );
            terrain.properties = properties;
            SettingsBytecode {
                version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
                instances: vec![terrain],
            }
        };
        let saved_bytes = encode_settings_bytecode(&document(saved.clone())).unwrap();
        let rebuilt_bytes = encode_settings_bytecode(&document(rebuilt.clone())).unwrap();
        assert!(matches!(
            align_settings_bytes_to_reference(&saved_bytes, &rebuilt_bytes).unwrap(),
            SettingsAlignment::Equivalent
        ));
        for (mut observed, expected) in [(rebuilt, saved.clone()), (edited.clone(), edited)] {
            align_equivalent_property_map_values(None, "Terrain", &saved, &mut observed);
            assert_eq!(observed, expected);
        }
    }

    #[test]
    fn a_hull_is_not_aligned_across_a_mesh_change() {
        let hull = |bytes: &[u8]| serde_json::json!({"_type": "SharedString", "base64": base64::encode(bytes)});
        let record = |mesh: &str, hull_bytes: &[u8]| {
            Map::from_iter([
                ("MeshId".to_string(), serde_json::json!(mesh)),
                ("PhysicalConfigData".to_string(), hull(hull_bytes)),
            ])
        };
        let reference = record("rbxassetid://1", b"CSGPHS\x08\0\0\0\x01\0first cook");
        let same_mesh = record("rbxassetid://1", b"CSGPHS\x08\0\0\0\x01\0second cook");
        let other_mesh = record("rbxassetid://2", b"CSGPHS\x08\0\0\0\x01\0other cook");
        assert!(reconciliation_maps_equal(
            "MeshPart", &reference, &same_mesh
        ));
        assert!(!reconciliation_maps_equal(
            "MeshPart",
            &reference,
            &other_mesh
        ));
        let mut aligned = same_mesh.clone();
        align_equivalent_property_map_values(None, "MeshPart", &reference, &mut aligned);
        assert_eq!(
            aligned["PhysicalConfigData"],
            reference["PhysicalConfigData"]
        );
        let mut kept = other_mesh.clone();
        align_equivalent_property_map_values(None, "MeshPart", &reference, &mut kept);
        assert_eq!(kept["PhysicalConfigData"], other_mesh["PhysicalConfigData"]);
    }
}

#[cfg(test)]
mod rotation_tests;

#[cfg(test)]
mod viewport_camera_tests {
    use super::*;
    use crate::tests::support::{settings_document, settings_instance};
    use serde_json::json;

    #[test]
    fn each_of_several_cameras_keeps_its_own_values_whichever_is_the_viewports() {
        let store = |names: [&str; 2], ids: [&str; 2], current: Option<usize>, views: [f64; 2]| {
            let mut root = settings_instance("ws", "Workspace", "Workspace", None);
            if let Some(at) = current {
                let camera = json!({"_type": "Ref", "settingsId": ids[at]});
                root.properties.insert("CurrentCamera".into(), camera);
            }
            let mut rows = vec![root];
            for (at, name) in names.into_iter().enumerate() {
                let mut camera = settings_instance(ids[at], name, "Camera", Some(0));
                camera.properties = Map::from_iter([("FieldOfView".into(), json!(views[at]))]);
                if names[0] == names[1] {
                    let id = json!({"_type": "UniqueId", "value": format!("{:032x}", at + 1)});
                    camera.properties.insert("UniqueId".into(), id);
                }
                rows.push(camera);
            }
            encode_settings_bytecode(&settings_document(rows)).unwrap()
        };
        let files = ["debug:0_101", "debug:0_104"];
        // One session, and two others that give one of the ids to another camera.
        let sessions = [
            files,
            ["debug:0_104", "debug:0_107"],
            ["debug:0_98", "debug:0_101"],
        ];
        for (names, studio) in [["Camera", "Scene"], ["Camera", "Camera"]]
            .into_iter()
            .flat_map(|names| sessions.map(|studio| (names, studio)))
        {
            for (before, view) in [None, Some(0), Some(1)]
                .into_iter()
                .flat_map(|before| [(before, 0), (before, 1)])
            {
                let stored = store(names, files, before, [50.0, 30.0]);
                let pulled = store(names, studio, Some(view), [51.0, 35.0]);
                let aligned = align_pulled_settings_bytes_to_reference(&stored, &pulled).unwrap();
                let SettingsAlignment::Changed(bytes) = aligned else {
                    panic!("{names:?} {studio:?} {before:?} {view}: nothing changed");
                };
                let rows = decode_settings_bytecode(&bytes).unwrap().instances;
                let views = [1, 2].map(|at: usize| rows[at].properties["FieldOfView"].as_f64());
                let mut right = [51.0, 35.0].map(Some);
                if before.is_none_or(|before| before == view) {
                    right[view] = Some([50.0, 30.0][view]);
                }
                assert_eq!(views, right, "{names:?} {studio:?} {before:?} {view}");
                let ids = [1, 2].map(|at: usize| rows[at].settings_id.as_str());
                assert_eq!(ids, files, "{names:?} {studio:?} {before:?} {view}");
            }
        }
    }

    #[test]
    fn a_pull_that_changed_only_the_viewport_camera_changes_nothing() {
        let mut root = settings_instance("ws", "Workspace", "Workspace", None);
        root.properties.insert(
            "CurrentCamera".into(),
            json!({"_type": "Ref", "settingsId": "cam"}),
        );
        let mut camera = settings_instance("cam", "Camera", "Camera", Some(0));
        camera.properties.insert("FieldOfView".into(), json!(70.0));
        let store = settings_document(vec![root.clone(), camera.clone()]);
        let mut pulled_camera = camera;
        pulled_camera
            .properties
            .insert("FieldOfView".into(), json!(60.0));
        let pulled = settings_document(vec![root, pulled_camera]);
        let (store_bytes, pulled_bytes) = (
            encode_settings_bytecode(&store).unwrap(),
            encode_settings_bytecode(&pulled).unwrap(),
        );
        for _ in 0..2 {
            assert!(matches!(
                align_pulled_settings_bytes_to_reference(&store_bytes, &pulled_bytes).unwrap(),
                SettingsAlignment::Equivalent
            ));
            assert!(matches!(
                align_settings_bytes_to_reference(&store_bytes, &pulled_bytes).unwrap(),
                SettingsAlignment::Changed(_)
            ));
        }
    }
}

#[cfg(test)]
#[path = "alignment_sim.rs"]
mod alignment_sim;
