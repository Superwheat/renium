//! Store versions 12–14: a store in sections that are each their own compressed
//! frame, so that reading the instances, reading a few rows or editing the
//! values of a few rows decompresses and rewrites only what it needs.
//!
//! A file holds the magic, the version byte, a head, the digest of all that,
//! and then the frames the head lists, in its order:
//! - the structure: the v11 payload of the instances without their values
//!   (ids, names, classes and parents), read as v11 reads it;
//! - the pool: every string of `POOL_MIN_BYTES` or more that a block names,
//!   once for the store, rising by the 16-byte hash of its text (the first
//!   half of its SHA-256). Each bucket of `POOL_BUCKET_BITS` leading hash bits
//!   that holds an entry shorter than `POOL_ALONE_BYTES` has one frame of
//!   those entries, followed by a frame for each of its longer entries. An
//!   entry is its length shifted left by one, the low bit set where it is
//!   held as the bytes of a base64 text that gives back exactly that text,
//!   then those bytes or the text. A zero before a binary entry's length
//!   marks packed words (v13+), a one marks a collision mesh (v14+);
//! - the value blocks, one for each run of consecutive rows: a string table
//!   of the texts shorter than `POOL_MIN_BYTES` by count and text, then the
//!   hash of each pool entry the block names, rising; the property names,
//!   short ones first in the same way; and the v11 property groups of those
//!   rows over row indices that start at 0 in each block.
//!
//! The head gives, as varints, the writer's revision and zstd version, then
//! each frame's content length and length, followed by the 16-byte digest of
//! its bytes: the structure's; the number of pool entries and, for each, its
//! hash and the number of blocks that name it shifted left by one, the low
//! bit set where it is a frame of its own; the pool frames in order; the
//! number of blocks and, for each, its row count and its frame. Every frame
//! carries zstd's checksum of its content and its length. A frame is read and
//! copied only where its bytes match their digest, so a damaged frame fails a
//! read and an edit alike, and a pool entry is read only where its text
//! matches its hash. A reference to an instance is its index in the store,
//! as in v11.
//!
//! Left as they are, since only a crafted file or text makes them matter:
//! the counts are not checked against the blocks; a text an edit brings whose
//! hash a pool entry it reads as a marker already has keeps that entry's
//! text; and a file that forges the writer's tag has its frames copied as
//! they stand. A zstd update changes the tag even where it gives the same
//! bytes, so the first write after one is whole.
//!
//! Writers emit v14. Readers also accept v12 and v13. A document has one file: each
//! block's bytes come from its own rows, and the pool from the strings the
//! blocks name, neither depending on any text but the block's own short
//! ones. A writer that holds a file the same writer wrote copies each frame
//! of it that comes out the same instead of compressing it again. An edit of
//! some rows reads their blocks with a marker for each pool entry, writes
//! them, the frames whose entries changed and the counts in the head, which
//! is the file a whole encode of the edited document gives. An edit that
//! adds rows behind the last writes the blocks they fall in beside those; one
//! that takes rows out or puts them in another order writes every block from
//! the blocks that held its rows, a few at a time, and never holds the
//! document whole. A read of some
//! rows reads only the pool entries their values name. The encoder of
//! documents and the encoder of captured states both write it here, from the
//! same collections they wrote v11 from, so the two write the same bytes
//! where they did. The readers of `bytecode`, `property_edit` and
//! `row_chunks` hand a block store to this module and give what they give for
//! the v11 file of the same document.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::ops::Range;
use std::sync::{LazyLock, OnceLock};

use base64_fast::Engine as _;

use super::captured::{Moved, half_digest};
use super::property_edit::{StoreRows, names_an_instance_by_id};
use super::*;
use crate::settings::equivalence::settle_forced_properties;
use crate::settings::instance::remap_ref_indices_in_value;

#[cfg(test)]
#[path = "blocks_sim.rs"]
pub(crate) mod sim;

#[path = "bulk_diff.rs"]
pub(crate) mod bulk_diff;

#[path = "hulls.rs"]
mod hulls;

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon")
))]
static BASE64: LazyLock<base64_fast::engine::Simd> = LazyLock::new(|| {
    base64_fast::engine::Simd::standard(base64_fast::engine::general_purpose::PAD)
});
#[cfg(not(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon")
)))]
use base64_fast::engine::general_purpose::STANDARD as BASE64;

/// The rows of a value block; the last block holds what is left.
pub(super) const BLOCK_ROWS: usize = 4096;
/// From this length on a string is held in the pool, and below it in the
/// table of each block that holds it.
pub(super) const POOL_MIN_BYTES: usize = 256;
/// The leading bits of an entry's hash that give the bucket, and so the pool
/// frame, it is written in.
const POOL_BUCKET_BITS: u32 = 6;
/// From this length on a pool entry is a frame of its own, so that a
/// bucket's frame stays small however large the entries of the pool are.
const POOL_ALONE_BYTES: usize = 8 << 10;
/// The revision of this writer, raised whenever it gives a document other
/// bytes. A writer copies frames only from a file of its own revision and
/// zstd version, since another compressor may give one content other bytes.
const WRITER_REVISION: u64 = 3;
/// The content a frame's read may reserve before it comes out: as much as its
/// head gives, up to `FRAME_READ_RATIO` times its bytes or `FRAME_READ_START`,
/// whichever is more; a read that needs more grows with what comes out.
/// zstd's own buffer is at most the content, which a frame must state as its
/// head does.
const FRAME_READ_START: usize = 1 << 20;
const FRAME_READ_RATIO: usize = 64;
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
/// The blocks an edit reads at once to write them or to learn whether they
/// come out otherwise, or as many as there are threads.
const RESTRUCTURED_BATCH: usize = 8;
/// The blocks an edit reads at once to learn whether they stand as they are,
/// each read to its table and references alone, and those a read of one
/// property opens at once.
const STANDING_BATCH: usize = 48;

/// Whether the values of a property group may hold a reference by position:
/// arrays and objects nest values of any kind, and two kinds are references.
/// The object of a UniqueId, which every instance has, holds none.
fn may_refer(name: &str, kind: u8) -> bool {
    kind == 17 || may_refer_out(name, kind)
}

/// Whether they may hold one that names an id or a path.
fn may_refer_out(name: &str, kind: u8) -> bool {
    matches!(kind, 7 | 8 | 10) && name != "UniqueId"
}

/// The content bytes the frames read in this process hold.
#[cfg(test)]
static DECOMPRESSED: AtomicUsize = AtomicUsize::new(0);
#[cfg(test)]
thread_local! {
    /// The stores in blocks this thread decoded whole.
    pub(crate) static WHOLE_DECODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The start of the text a decode gives a pool entry in place of its own: no
/// file can hold it, since every process draws it anew.
static MARK: LazyLock<String> = LazyLock::new(|| {
    let draw = |seed: u8| ahash::RandomState::new().hash_one(seed);
    format!("\u{1}pool:{:016x}{:016x}:", draw(1), draw(2))
});

/// The text that stands for the pool entry of hash `hash`.
fn marker(hash: &[u8; 16]) -> String {
    format!("{}{:032x}", *MARK, u128::from_be_bytes(*hash))
}

#[cfg(test)]
pub(crate) fn marker_of(hashed: &[u8]) -> String {
    marker(&digest(&[hashed]))
}

/// The hash of the pool entry `text` stands for, where it is a marker.
#[inline]
fn marked(text: &str) -> Option<[u8; 16]> {
    if text.as_bytes().first() != Some(&1) {
        return None;
    }
    let hex = text.strip_prefix(MARK.as_str())?;
    (hex.len() == 32)
        .then(|| u128::from_str_radix(hex, 16).ok())
        .flatten()
        .map(u128::to_be_bytes)
}

/// Whether `text` stands for a pool entry, as it does in the values that
/// `materialize_where` shows.
pub(crate) fn is_marker(text: &str) -> bool {
    marked(text).is_some()
}

/// This writer's revision and the version of zstd it compresses with.
fn writer() -> [u64; 2] {
    [
        WRITER_REVISION,
        u64::from(zstd::zstd_safe::version_number()),
    ]
}

/// How many instances a store in blocks holds, from its header alone.
pub(crate) fn instance_count(bytes: &[u8]) -> Option<usize> {
    BlockStore::open(bytes).ok().map(|store| store.rows)
}

/// The bytes of a store file that hold its instances and values: past the
/// head of a v12 store, which grows with its blocks and pool entries.
pub(crate) fn store_payload_len(bytes: &[u8]) -> usize {
    match is_block_store(bytes).then(|| BlockStore::open(bytes)) {
        Some(Ok(store)) => bytes.len() - store.structure.at,
        _ => bytes.len(),
    }
}

/// Whether a file is a block store.
pub(crate) fn is_block_store(bytes: &[u8]) -> bool {
    bytes
        .strip_prefix(SETTINGS_BINARY_MAGIC)
        .and_then(<[u8]>::first)
        .is_some_and(|version| (12..=SETTINGS_BINARY_VERSION).contains(version))
}

/// Whether a file is a store from before stores were cut in blocks, or one as
/// text, which a project keeps until something in it changes.
fn is_older_store(bytes: &[u8]) -> bool {
    crate::settings::text::is_text_store(bytes)
        || bytes
            .strip_prefix(SETTINGS_BINARY_MAGIC)
            .and_then(<[u8]>::first)
            .is_some_and(|version| {
                (SETTINGS_BINARY_MIN_VERSION..=SETTINGS_COLUMN_VERSION).contains(version)
            })
}

/// How many bytes of older stores are held in blocks at once, but for one
/// that is larger alone.
const OLDER_STORES_HELD: usize = 32 << 20;

/// An older store by its digest, in blocks.
type OlderStore = ([u8; 16], Arc<[u8]>);

/// The older stores read last: a command opens one several times.
static OLDER_STORES: Mutex<VecDeque<OlderStore>> = Mutex::new(VecDeque::new());

/// An older store as this writer writes the document it holds.
fn older_in_blocks(bytes: &[u8]) -> Result<Vec<u8>> {
    let id = digest(&[bytes]);
    let find = |held: &VecDeque<OlderStore>| {
        let held = held.iter().find(|(held, _)| *held == id);
        held.map(|(_, store)| Arc::clone(store))
    };
    let held = find(&OLDER_STORES.lock_recover());
    if let Some(store) = held {
        return Ok(store.to_vec());
    }
    let store = match crate::settings::text::as_store(bytes)? {
        Cow::Owned(store) => store,
        Cow::Borrowed(bytes) => {
            encode_document(&super::decode_settings_bytecode(bytes)?, true, None)?
        }
    };
    let mut held = OLDER_STORES.lock_recover();
    if find(&held).is_none() {
        held.push_back((id, store.as_slice().into()));
        while held.len() > 1
            && held.iter().map(|(_, store)| store.len()).sum::<usize>() > OLDER_STORES_HELD
        {
            held.pop_front();
        }
    }
    Ok(store)
}

/// The first half of the SHA-256 of `parts`, one after another.
pub(super) fn digest(parts: &[&[u8]]) -> [u8; 16] {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    for part in parts {
        digest.update(part);
    }
    half_digest(digest)
}

const SHARDED_MAP_SHARDS: usize = 64;
const SHARDED_MAP_HASHER: ahash::RandomState = ahash::RandomState::with_seeds(
    0x517c_c1b7_2722_0a95,
    0x9e37_79b9_7f4a_7c15,
    0xbf58_476d_1ce4_e5b9,
    0x94d0_49bb_1331_11eb,
);

pub(super) struct ShardedMap<K, V> {
    shards: [std::sync::RwLock<AHashMap<K, V>>; SHARDED_MAP_SHARDS],
}

impl<K: Eq + std::hash::Hash, V: Copy> ShardedMap<K, V> {
    pub(super) fn new() -> Self {
        Self {
            shards: std::array::from_fn(|_| std::sync::RwLock::new(AHashMap::new())),
        }
    }

    #[inline]
    fn shard(&self, key: &K) -> &std::sync::RwLock<AHashMap<K, V>> {
        &self.shards[(SHARDED_MAP_HASHER.hash_one(key) as usize) & (SHARDED_MAP_SHARDS - 1)]
    }

    #[inline]
    pub(super) fn get(&self, key: &K) -> Option<V> {
        self.shard(key).read().unwrap().get(key).copied()
    }

    #[inline]
    pub(super) fn insert(&self, key: K, value: V) {
        self.shard(&key).write().unwrap().insert(key, value);
    }
}

#[derive(Clone, Copy)]
struct DigestBlockOpts<'a> {
    /// The store's, as the thread that digests the block draws from it.
    budget: &'a DecodeBudget,
    whole: bool,
    /// Of each row its UniqueId alone, which is not given with the digests.
    unique_ids_alone: bool,
    kept: Option<usize>,
    moved: Option<&'a Moved>,
    database: Option<&'a rbx_reflection::ReflectionDatabase<'a>>,
}

type StreamedRowDigest = ([u8; 16], [u8; 16], [u8; 16], Option<usize>);
type BlockGroupSpec<'a> = (&'a str, u8, usize, &'a [u8]);

struct StreamDigestState {
    hashers: Vec<super::captured::RowHasher>,
    unique_ids: Vec<[u8; 16]>,
    attr_digests: Vec<[u8; 16]>,
    engine_hashers: Vec<Option<super::captured::RowHasher>>,
    named_flags: Vec<bool>,
    multi_slot: Vec<Option<[u8; 16]>>,
    string_digests: Vec<Option<[u8; 16]>>,
    enum_digests: Vec<Option<[u8; 16]>>,
    pair_obj_digests: AHashMap<(usize, usize, usize, usize), [u8; 16]>,
    given: GivenValues,
}

/// The values the digests of a block come with, by their row in it: of the
/// kept row each property and its attributes, and every UniqueId with whole
/// digests.
#[derive(Default)]
struct GivenValues {
    properties: Vec<(usize, String, Value)>,
    attributes: Option<(usize, Map<String, Value>)>,
}

fn parse_block_group_specs<'a>(
    open: &'a OpenBlock,
    prop_names: &[&'a str],
    budget: &DecodeBudget,
) -> Result<(Vec<BlockGroupSpec<'a>>, Vec<usize>, Vec<usize>)> {
    let mut reader = BytecodeReader::new(&open.content[open.rest..]);
    let (group_count, mut specs) =
        reader.read_table::<BlockGroupSpec<'a>>("property group count", 4, budget)?;
    for _ in 0..group_count {
        let property_id = reader.read_len("property id")?;
        let property_name = *prop_names
            .get(property_id)
            .with_context(|| format!("Invalid property id {property_id}"))?;
        let kind = reader.read_u8().context("Missing property kind")?;
        let value_count = reader.read_len("property value count")?;
        let body_len = reader.read_len("property group byte length")?;
        let body = reader.read_bytes(body_len)?;
        if !SETTINGS_RECORD_FIELDS.contains(&property_name) {
            specs.push((property_name, kind, value_count, body));
        }
    }
    reader.finish()?;
    let mut attr_groups = Vec::new();
    let mut prop_order = Vec::with_capacity(specs.len());
    for (idx, &(name, kind, ..)) in specs.iter().enumerate() {
        if name == "Attributes" && kind == 8 {
            attr_groups.push(idx);
        } else {
            prop_order.push(idx);
        }
    }
    prop_order.sort_unstable_by(|&a, &b| specs[a].0.cmp(specs[b].0).then_with(|| a.cmp(&b)));
    Ok((specs, attr_groups, prop_order))
}

fn record_row_property_digest(
    state: &mut StreamDigestState,
    row: usize,
    class_name: &str,
    name: &str,
    is_unique_id: bool,
    val_digest: [u8; 16],
    opts: DigestBlockOpts<'_>,
) {
    use super::captured::{RowHasher, is_digested_with_db};
    use crate::settings::equivalence::digest_text;
    if is_unique_id {
        state.unique_ids[row] = val_digest;
    } else if opts.whole || is_digested_with_db(opts.database, class_name, name) {
        state.hashers[row].update(&[1]);
        digest_text(&mut state.hashers[row], name);
        state.hashers[row].update(&val_digest);
    } else {
        let eh = state.engine_hashers[row].get_or_insert_with(RowHasher::new);
        eh.update(&[1]);
        digest_text(eh, name);
        eh.update(&val_digest);
    }
}

fn try_digest_string_array_wire(
    reader: &mut BytecodeReader<'_>,
    str_items: &[super::captured::StrOrHash<'_>],
    charged: &mut usize,
) -> Option<[u8; 16]> {
    use super::captured::{RowHasher, StrOrHash};
    use crate::settings::equivalence::digest_text;
    let arr_len = reader.read_len("array length").ok()?;
    let mut h = RowHasher::new();
    h.update(&[6]);
    h.update(&(arr_len as u64).to_le_bytes());
    let mut cost = arr_len.saturating_mul(VALUE_SLOT_BYTES);
    for _ in 0..arr_len {
        if reader.read_u8().ok()? != 6 {
            return None;
        }
        let id = reader.read_len("value string id").ok()?;
        let item = *str_items.get(id)?;
        h.update(&[5]);
        match item {
            StrOrHash::Text(t) => {
                digest_text(&mut h, t);
                cost = cost.saturating_add(t.len());
            }
            StrOrHash::Hash(hash) => {
                h.update_long_hash(&hash);
                cost = cost.saturating_add(16);
            }
        }
    }
    *charged = charged.saturating_add(cost);
    Some(h.finish())
}

fn try_digest_two_string_object_wire(
    reader: &mut BytecodeReader<'_>,
    str_items: &[super::captured::StrOrHash<'_>],
    whole: bool,
    charged: &mut usize,
    pair_obj_digests: &mut AHashMap<(usize, usize, usize, usize), [u8; 16]>,
) -> Option<[u8; 16]> {
    use super::captured::{StrOrHash, digest_two_string_object_with_hashes};
    let field_count = reader.read_len("object field count").ok()?;
    if field_count != 2 {
        return None;
    }
    let k0_id = reader.read_len("object key string id").ok()?;
    if reader.read_u8().ok()? != 6 {
        return None;
    }
    let v0_id = reader.read_len("value string id").ok()?;
    let k1_id = reader.read_len("object key string id").ok()?;
    if reader.read_u8().ok()? != 6 {
        return None;
    }
    let v1_id = reader.read_len("value string id").ok()?;
    let StrOrHash::Text(k0) = *str_items.get(k0_id)? else {
        return None;
    };
    let StrOrHash::Text(k1) = *str_items.get(k1_id)? else {
        return None;
    };
    let v0 = *str_items.get(v0_id)?;
    let v1 = *str_items.get(v1_id)?;
    if whole
        && (matches!(k0, "settingsId" | "instanceId" | "debugId")
            || matches!(k1, "settingsId" | "instanceId" | "debugId"))
    {
        return None;
    }
    let v0_len = match v0 {
        StrOrHash::Text(t) => t.len(),
        StrOrHash::Hash(_) => 16,
    };
    let v1_len = match v1 {
        StrOrHash::Text(t) => t.len(),
        StrOrHash::Hash(_) => 16,
    };
    *charged = charged.saturating_add(2 * VALUE_SLOT_BYTES + k0.len() + v0_len + k1.len() + v1_len);
    Some(
        *pair_obj_digests
            .entry((k0_id, v0_id, k1_id, v1_id))
            .or_insert_with(|| digest_two_string_object_with_hashes(k0, v0, k1, v1)),
    )
}

/// The bucket of the pool that holds the entry of hash `hash`.
fn bucket(hash: &[u8; 16]) -> u8 {
    hash[0] >> (8 - POOL_BUCKET_BITS)
}

/// Where a frame lies in the file, the length of its content, and the digest
/// of its bytes.
#[derive(Clone, Copy)]
struct Frame {
    at: usize,
    len: usize,
    decoded: usize,
    digest: [u8; 16],
}

/// A frame of the pool and its entries, in order.
struct PoolFrame {
    frame: Frame,
    entries: Vec<usize>,
}

/// The entries of each pool frame, in the order of the frames: for each
/// bucket, a frame of its entries that are not `alone`, then a frame for
/// each that is.
fn frame_plan(hashes: &[[u8; 16]], alone: &[bool]) -> Vec<Vec<usize>> {
    let mut plan = Vec::new();
    let mut first = 0;
    while first < hashes.len() {
        let held = bucket(&hashes[first]);
        let end = first + hashes[first..].partition_point(|hash| bucket(hash) == held);
        let (single, shared): (Vec<_>, Vec<_>) = (first..end).partition(|entry| alone[*entry]);
        plan.extend((!shared.is_empty()).then_some(shared));
        plan.extend(single.into_iter().map(|entry| vec![entry]));
        first = end;
    }
    plan
}

/// A value block: `count` rows from the row `first` on.
struct Block {
    frame: Frame,
    first: usize,
    count: usize,
}

/// The pool frames a reader read, each by its place among the frames.
type PoolRead = Vec<Option<Arc<Vec<String>>>>;

/// A v12 store file with its head read. Each read decompresses only the
/// frames it needs, and a pool frame at most once.
pub(crate) struct BlockStore<'a> {
    bytes: Cow<'a, [u8]>,
    writer: [u64; 2],
    structure: Frame,
    pool: Vec<PoolFrame>,
    /// The hash of each pool entry, rising, the number of blocks that name
    /// it, whether it is a frame of its own, and its frame and place there.
    hashes: Vec<[u8; 16]>,
    counts: Vec<usize>,
    alone: Vec<bool>,
    slots: Vec<(usize, usize)>,
    blocks: Vec<Block>,
    rows: usize,
    pub(super) budget: DecodeBudget,
    read_pool: Vec<Mutex<Option<Arc<Vec<String>>>>>,
    /// What `positions` learned of the blocks, with what hashed their texts
    /// and the service of the store.
    referring: OnceLock<(ahash::RandomState, Option<String>, Vec<Referring>)>,
    /// The most a read of one frame reserved.
    #[cfg(test)]
    reserved: AtomicUsize,
}

fn values_of(row: &DecodedRowValues) -> impl Iterator<Item = &Value> {
    row.properties.values().chain(row.attributes.values())
}

/// What an edit elsewhere in a store can change of a value block.
struct Referring {
    /// The hashes of the strings of its table, rising, and the pool entries
    /// it names.
    texts: Vec<u64>,
    entries: Vec<usize>,
    /// The rows its references name by position, and whether each reference
    /// is written as it stands (`references_alike`).
    named: Vec<usize>,
    alike: bool,
}

/// A value block's content with its string table and the ids of its
/// property names read; the property groups begin at `rest`.
struct OpenBlock {
    content: Vec<u8>,
    strings: Vec<BlockString>,
    properties: Vec<usize>,
    rest: usize,
}

enum BlockString {
    Own(String),
    Pool(usize),
}

/// A frame as it is written: the length of its content, the digest of its
/// bytes, and the bytes.
struct Section<'b> {
    decoded: usize,
    digest: [u8; 16],
    bytes: Cow<'b, [u8]>,
}

/// The pool a writer writes: each entry by its hash, with the number of
/// blocks that name it and its text where the writer holds that.
type PoolEntries<'t> = BTreeMap<[u8; 16], (usize, Option<&'t str>)>;

/// The blocks an edit writes, each where it is written anew, with the count
/// of each pool entry they leave and the text of each entry they bring.
type RewrittenBlocks<'s> = (
    BTreeMap<[u8; 16], usize>,
    BTreeMap<[u8; 16], String>,
    Vec<Option<Section<'s>>>,
);

/// A value block's strings, property names and property groups, in the
/// order the block holds them. A long string, or a marker, stands at the
/// table entry of its hash, as each other text of that hash does.
struct Prepared<'a> {
    rows: usize,
    strings: Table<'a>,
    properties: Table<'a>,
    groups: Vec<((&'a str, u8), Vec<SettingsBinaryValue<'a>>)>,
}

/// The texts of a table: the short ones by count and text, then one for each
/// hash, rising; and each other text that stands at one of those places.
struct Table<'a> {
    texts: Vec<SettingsString<'a>>,
    short: usize,
    hashes: Vec<[u8; 16]>,
    aliases: Vec<(SettingsString<'a>, usize)>,
}

/// The texts a decode of a block gives the pool entries the block names.
#[derive(Clone, Copy)]
enum Texts<'r> {
    /// Each entry's text, all of them read.
    All,
    /// A marker for each entry.
    Marked,
    /// A marker for each entry, then in the rows a read gives, the text of
    /// each entry the function takes.
    Resolved(&'r (dyn Fn(&[u8; 16]) -> bool + Sync)),
}

/// Where the instances of an edited document stand beside the rows of the
/// store it was read from.
#[derive(Clone, Copy)]
struct Placed<'p> {
    /// The row each instance was read at, none for one the edit made.
    from: &'p [Option<usize>],
    /// Where each row stands now, none for one the edit took out.
    to: &'p [Option<usize>],
    /// The instances whose values the document holds.
    held: &'p [bool],
    /// Takes the others whose values lose what they refer to.
    cut: Option<&'p Mutex<Vec<Cut>>>,
}

/// Where an instance stands that referred by position to one that is gone, the
/// instance with its values since, and the names of those that did.
pub(crate) type Cut = (usize, SettingsBytecodeInstance, Vec<String>);

impl Placed<'_> {
    /// Brings the references by position in the stored values of `instance`,
    /// which stands at `now`, to where their instances stand.
    fn remap(self, now: usize, instance: &mut SettingsBytecodeInstance) {
        let mut names = Vec::new();
        for (name, value) in instance.properties.iter_mut() {
            if remap_ref_indices_in_value(value, self.to) {
                names.push(name.clone());
            }
        }
        for value in instance.attributes.values_mut() {
            remap_ref_indices_in_value(value, self.to);
        }
        if let Some(cut) = self.cut.filter(|_| !names.is_empty()) {
            (cut.lock_recover()).push((now, instance.clone(), names));
        }
    }
}

/// What `BlockStore::rewrite` holds for every block it writes.
struct Rewrite<'r> {
    /// The edited document, settled.
    document: &'r SettingsBytecode,
    placed: Placed<'r>,
    /// The rows of each block of the file it writes.
    ranges: Vec<Range<usize>>,
    /// Whether every row stays at its place, in the block that held it.
    kept: bool,
    /// Whether every block is written from its rows, as a whole encode
    /// writes it, and none taken as it stands without a read.
    whole: bool,
    /// Whether, where rows moved, a block whose rows all stand where they
    /// stood is copied as it is (`BlockStore::standing`) rather than written
    /// from its rows, which gives its values the form a whole encode does.
    standing: bool,
    moved: AHashSet<&'r str>,
    /// The hash of each long string a reference may name an instance by.
    long: AHashSet<[u8; 16]>,
    lookup: SettingsBinaryInstanceLookup<'r>,
    patch: Option<RowPatch<'r>>,
}

/// An edit of values made as their blocks are written: the rows it changes,
/// and the function given each of them with its stored values, a marker for
/// each pool entry, or with none where the edit made the instance.
pub(crate) type RowPatch<'r> = (
    &'r [bool],
    &'r (dyn Fn(usize, &mut SettingsBytecodeInstance) + Sync),
);

/// A block as `BlockStore::rewrite` wrote it.
struct Written<'s> {
    section: Section<'s>,
    /// The pool entries the block the store held at its place named.
    before: Vec<usize>,
    /// The hash of each pool entry it names, with the text of one the store
    /// does not hold.
    now: Vec<([u8; 16], Option<String>)>,
}

/// `document` as a store file, its references found by every selector its
/// values use or, where `by_selectors` says otherwise, by instanceIndex
/// alone, over `previous` where the store's file holds that. It refuses what
/// the v11 encoder refused.
pub(super) fn encode_document(
    document: &SettingsBytecode,
    by_selectors: bool,
    previous: Option<&[u8]>,
) -> Result<Vec<u8>> {
    encode_document_in_blocks(document, by_selectors, previous, BLOCK_ROWS)
}

pub(super) fn encode_settled_document(
    document: &SettingsBytecode,
    by_selectors: bool,
    previous: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let lookup = document_reference_lookup(document, by_selectors);
    encode_with_lookup(document, &lookup, previous, BLOCK_ROWS)
}

fn encode_document_in_blocks(
    document: &SettingsBytecode,
    by_selectors: bool,
    previous: Option<&[u8]>,
    block_rows: usize,
) -> Result<Vec<u8>> {
    let document = settled_settings_document(document)?;
    let lookup = document_reference_lookup(&document, by_selectors);
    encode_with_lookup(&document, &lookup, previous, block_rows)
}

/// A settled document as a store file in blocks of `block_rows` rows, its
/// references found by `lookup`, over `previous` where the store's file
/// holds that.
pub(super) fn encode_with_lookup(
    document: &SettingsBytecode,
    lookup: &SettingsBinaryInstanceLookup<'_>,
    previous: Option<&[u8]>,
    block_rows: usize,
) -> Result<Vec<u8>> {
    let ranges = block_ranges(document.instances.len(), block_rows);
    over_previous(previous, None, |previous: Option<&BlockStore<'_>>| {
        write_store(
            &ranges,
            previous,
            || {
                let content = structure_content(document)?;
                framed_with(
                    &content,
                    held_structure(previous),
                    &mut FrameCodec::threaded(),
                )
            },
            |codec, at, range| {
                let block = prepared(&document.instances[range.clone()], lookup)?;
                block.framed(lookup, held_block(previous, at), codec)
            },
        )
    })
}

/// What a pull that compared the capture with the store already knows of
/// both: the store opened, the blocks and the structure that stand as they
/// are, the pool entries each of those blocks names, and the hashes of the
/// capture's long strings.
pub(super) struct EncodeStateHint<'a> {
    pub(super) previous: Option<&'a BlockStore<'a>>,
    pub(super) structure_unchanged: bool,
    pub(super) unchanged_blocks: Option<&'a [bool]>,
    pub(super) block_pool_entries: Option<&'a [Vec<usize>]>,
    pub(super) long_hashes: Option<&'a ShardedMap<(usize, usize), [u8; 16]>>,
}

/// The store of a captured state whose instances are `records`, with the
/// values of `replaced` in place of its instance's, over `previous` where the
/// store's file holds that.
pub(super) fn encode_state<'a>(
    state: &'a ServiceState,
    records: (
        &'a [SettingsBinaryInstance<'a>],
        &SettingsBinaryInstanceLookup<'_>,
    ),
    replaced: Option<ReplacedRow<'a>>,
    previous: Option<&[u8]>,
    hint: Option<EncodeStateHint<'_>>,
) -> Result<Vec<u8>> {
    encode_state_in_blocks(state, records, replaced, previous, hint, BLOCK_ROWS)
}

fn encode_state_in_blocks<'a>(
    state: &'a ServiceState,
    (records, lookup): (
        &'a [SettingsBinaryInstance<'a>],
        &SettingsBinaryInstanceLookup<'_>,
    ),
    replaced: Option<ReplacedRow<'a>>,
    previous: Option<&[u8]>,
    hint: Option<EncodeStateHint<'_>>,
    block_rows: usize,
) -> Result<Vec<u8>> {
    let _total_span = crate::app::profile::span("encode_state total");
    let ranges = block_ranges(records.len(), block_rows);
    let fresh = ShardedMap::new();
    let long_hashes = (hint.as_ref())
        .and_then(|hint| hint.long_hashes)
        .unwrap_or(&fresh);
    let opened = hint.as_ref().and_then(|hint| hint.previous);
    over_previous(previous, opened, |previous: Option<&BlockStore<'_>>| {
        let hint = hint.as_ref().filter(|_| previous.is_some());
        write_store(
            &ranges,
            previous,
            || match previous.filter(|_| hint.is_some_and(|hint| hint.structure_unchanged)) {
                Some(store) => store.raw(store.structure),
                None => {
                    let collected =
                        collected_records(records, collect_settings_binary_record_strings);
                    let content = encode_prepared_service_payload(records, lookup, collected)?;
                    framed_with(
                        &content,
                        held_structure(previous),
                        &mut FrameCodec::threaded(),
                    )
                }
            },
            |codec, at, range| {
                if let Some(store) = previous
                    && hint.and_then(|hint| hint.unchanged_blocks?.get(at).copied()) == Some(true)
                    && let Some(held) = store.blocks.get(at)
                    && held.rows() == *range
                {
                    let named = |entry: usize| (store.hashes[entry], None);
                    let pooled = match hint.and_then(|hint| hint.block_pool_entries?.get(at)) {
                        Some(entries) => entries.iter().copied().map(named).collect(),
                        None if store.hashes.is_empty() => Vec::new(),
                        None => store.open_block(at)?.pool_entries().map(named).collect(),
                    };
                    return Ok((store.raw(held.frame)?, pooled));
                }
                let mut collected = SettingsBinaryCollection::default();
                for (row, record) in records[range.clone()].iter().enumerate() {
                    collect_settings_binary_record_values(
                        &mut collected,
                        (state, lookup),
                        row,
                        record,
                        replaced,
                    )?;
                }
                Prepared::of(range.len(), collected, Some(long_hashes))?.framed(
                    lookup,
                    held_block(previous, at),
                    codec,
                )
            },
        )
    })
}

/// What `write` gives over the store `previous` holds, which is `opened`
/// where the caller has it open, and over none where that store is another
/// writer's or cannot be written over.
fn over_previous(
    previous: Option<&[u8]>,
    opened: Option<&BlockStore<'_>>,
    write: impl Fn(Option<&BlockStore<'_>>) -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    let read = match opened {
        Some(_) => None,
        None => (previous.filter(|bytes| is_block_store(bytes)))
            .and_then(|bytes| BlockStore::open(bytes).ok()),
    };
    if let Some(store) = (opened.or(read.as_ref())).filter(|store| store.writer == writer())
        && let Ok(bytes) = write(Some(store))
    {
        return Ok(bytes);
    }
    write(None)
}

fn held_structure<'s, 'b>(
    previous: Option<&'s BlockStore<'b>>,
) -> Option<(&'s BlockStore<'b>, Frame)> {
    previous.map(|store| (store, store.structure))
}

fn held_block<'s, 'b>(
    previous: Option<&'s BlockStore<'b>>,
    at: usize,
) -> Option<(&'s BlockStore<'b>, Frame)> {
    previous.and_then(|store| Some((store, store.blocks.get(at)?.frame)))
}

/// The long strings a block names, each by its hash and with its text where
/// the block holds it.
type Pooled<'a> = Vec<([u8; 16], Option<SettingsString<'a>>)>;

/// From as many rows on, the tree and the values of a store are written by two
/// threads at once: with fewer, the second one saves next to nothing.
const ROWS_FOR_TWO: usize = 500;

/// The file of the frame `structure` gives and of the block `block` gives for
/// each of `ranges`, with the pool of the long strings the blocks name. Each
/// block is framed as it is made, and a pool frame `previous` holds with the
/// same entries is copied.
fn write_store<'a, 's>(
    ranges: &[Range<usize>],
    previous: Option<&'s BlockStore<'_>>,
    structure: impl FnOnce() -> Result<Section<'s>> + Send,
    block: impl Fn(&mut FrameCodec, usize, &Range<usize>) -> Result<(Section<'s>, Pooled<'a>)> + Sync,
) -> Result<Vec<u8>> {
    let blocks = || {
        (ranges.par_iter().enumerate())
            .map_init(FrameCodec::new, |codec, (at, range)| {
                block(codec, at, range)
            })
            .collect::<Result<Vec<_>>>()
    };
    let rows = ranges.iter().map(Range::len).sum::<usize>();
    let (structure, written) = match rows {
        ..ROWS_FOR_TWO => (structure(), blocks()),
        _ => rayon::join(structure, blocks),
    };
    let (structure, written) = (structure?, written?);
    let _pool_span = crate::app::profile::span("encode_state pool+assemble");
    let mut named = BTreeMap::<[u8; 16], (usize, Option<SettingsString<'a>>)>::new();
    let mut blocks = Vec::with_capacity(ranges.len());
    for (range, (section, pooled)) in ranges.iter().zip(written) {
        for (hash, text) in pooled {
            let (count, held) = named.entry(hash).or_default();
            *count += 1;
            anyhow::ensure!(
                (held.as_deref().zip(text.as_deref())).is_none_or(|(held, text)| held == text),
                "Two strings of a store share a hash"
            );
            if held.is_none() {
                *held = text;
            }
        }
        blocks.push((range.len(), section));
    }
    let entries: PoolEntries<'_> = (named.iter())
        .map(|(hash, (count, text))| (*hash, (*count, text.as_deref())))
        .collect();
    let listed = listed(&entries, previous)?;
    let pool = pool_frames(&entries, &listed, previous)?;
    assemble(structure, &listed, &pool, &blocks)
}

/// The rows of each block of a store of `count` instances.
fn block_ranges(count: usize, block_rows: usize) -> Vec<Range<usize>> {
    (0..count)
        .step_by(block_rows)
        .map(|start| start..count.min(start + block_rows))
        .collect()
}

/// The strings `count` collects of every one of `items`, collected in
/// parallel.
fn collected_records<'a, T: Sync>(
    items: &'a [T],
    count: impl Fn(&mut SettingsBinaryCollection<'a>, &'a T) + Sync,
) -> SettingsBinaryCollection<'a> {
    items
        .par_chunks(BLOCK_ROWS)
        .map(|items| {
            let _span = crate::app::profile::span("store records chunk collected");
            let mut collected = SettingsBinaryCollection::default();
            for item in items {
                count(&mut collected, item);
            }
            collected
        })
        .reduce(SettingsBinaryCollection::default, |mut all, part| {
            merge_settings_binary_collection(&mut all, part);
            all
        })
}

/// `content` as a frame: the frame `held` of its store where that holds the
/// same content, else compressed, reusing `codec`'s zstd contexts and avoiding
/// a duplicate SHA-256 verification when copying `held`.
fn framed_with<'s>(
    content: &[u8],
    held: Option<(&'s BlockStore<'_>, Frame)>,
    codec: &mut FrameCodec,
) -> Result<Section<'s>> {
    if let Some((store, frame)) = held
        && frame.decoded == content.len()
        && let Some(bytes) = store.matches_content_with(frame, content, codec)?
    {
        return Ok(Section {
            decoded: frame.decoded,
            digest: frame.digest,
            bytes: Cow::Borrowed(bytes),
        });
    }
    compressed_with(content, codec)
}

fn compressed_with(content: &[u8], codec: &mut FrameCodec) -> Result<Section<'static>> {
    let _span = crate::app::profile::span("frame compressed");
    let bytes = codec.compress_frame(content)?;
    Ok(Section {
        decoded: content.len(),
        digest: digest(&[&bytes]),
        bytes: Cow::Owned(bytes),
    })
}

/// The v11 payload of `document`'s instances without their values.
fn structure_content(document: &SettingsBytecode) -> Result<Vec<u8>> {
    let _span = crate::app::profile::span("store structure encoded");
    let instances = &document.instances;
    let texts = CountedTexts::of(instances, |instance, take| {
        let id = instance.settings_id.as_str();
        if parse_numeric_debug_settings_id(id).is_none() {
            take(id);
        }
        take(&instance.name);
        take(&instance.class_name);
    });
    let classes = CountedTexts::of(instances, |instance, take| take(&instance.class_name));
    let bodies = (instances.par_chunks(BLOCK_ROWS).enumerate())
        .map(|(chunk, instances)| {
            let mut body = Vec::with_capacity(instances.len() * 12);
            for (offset, instance) in instances.iter().enumerate() {
                let id = match parse_numeric_debug_settings_id(&instance.settings_id) {
                    Some(number) => (number << 1) | 1,
                    None => texts.place(&instance.settings_id)? << 1,
                };
                let row = chunk * BLOCK_ROWS + offset;
                for number in [
                    id,
                    texts.place(&instance.name)?,
                    classes.place(&instance.class_name)?,
                    encode_parent_index(instance.parent_index, row)?,
                ] {
                    write_var_u64(&mut body, number)?;
                }
            }
            Ok(body)
        })
        .collect::<Result<Vec<_>>>()?;
    let sizes = texts
        .sorted
        .iter()
        .map(|text| text.len() + 5)
        .sum::<usize>()
        + bodies.iter().map(Vec::len).sum::<usize>();
    let mut content = Vec::with_capacity(sizes + classes.sorted.len() * 10 + 40);
    write_var_u64(&mut content, texts.sorted.len() as u64)?;
    for text in &texts.sorted {
        write_var_u64(&mut content, text.len() as u64)?;
        content.extend_from_slice(text.as_bytes());
    }
    write_var_u64(&mut content, classes.sorted.len() as u64)?;
    for class in &classes.sorted {
        write_var_u64(&mut content, texts.place(class)?)?;
    }
    let no_properties = 0;
    write_var_u64(&mut content, no_properties)?;
    write_var_u64(&mut content, instances.len() as u64)?;
    for body in bodies {
        content.extend_from_slice(&body);
    }
    write_var_u64(&mut content, no_properties)?;
    Ok(content)
}

/// Texts by how many times they were taken, the most taken first and alike
/// ones in their order, with the place of each.
struct CountedTexts<'a> {
    sorted: Vec<&'a str>,
    hasher: ahash::RandomState,
    /// Each text is in the map its hash picks, so that every map is made on a
    /// thread of its own.
    places: Vec<AHashMap<&'a str, u64>>,
}

impl<'a> CountedTexts<'a> {
    fn of<T: Sync>(items: &'a [T], texts: impl Fn(&'a T, &mut dyn FnMut(&'a str)) + Sync) -> Self {
        // Few items are counted at once by this thread: to wake another one
        // takes longer.
        let maps = if items.len() > BLOCK_ROWS { 64 } else { 1 };
        let hasher = ahash::RandomState::new();
        let map_of = |text: &str| hasher.hash_one(text) as usize % maps;
        let spread = |texts: &mut dyn Iterator<Item = (&'a str, u64)>| {
            let mut spread = vec![Vec::new(); maps];
            texts.for_each(|(text, number)| spread[map_of(text)].push((text, number)));
            spread
        };
        let taken = (items.par_chunks(BLOCK_ROWS))
            .map(|items| {
                let mut counts = AHashMap::<&str, u64>::new();
                for item in items {
                    texts(item, &mut |text| *counts.entry(text).or_default() += 1);
                }
                spread(&mut counts.into_iter())
            })
            .collect::<Vec<_>>();
        // The start of a text beside it orders most of them without a look at
        // the text itself.
        let start_of = |text: &str| {
            let (mut start, text) = ([0; 16], text.as_bytes());
            let len = text.len().min(start.len());
            start[..len].copy_from_slice(&text[..len]);
            u128::from_be_bytes(start)
        };
        let mut counted = (0..maps)
            .into_par_iter()
            .flat_map_iter(|map| {
                let texts = taken.iter().map(|taken| taken[map].len()).sum();
                let mut counts = AHashMap::<&str, u64>::with_capacity(texts);
                for (text, count) in taken.iter().flat_map(|taken| &taken[map]) {
                    *counts.entry(*text).or_default() += *count;
                }
                (counts.into_iter())
                    .map(|(text, count)| (std::cmp::Reverse(count), start_of(text), text))
            })
            .collect::<Vec<_>>();
        counted.par_sort_unstable();
        let sorted = (counted.par_iter().with_min_len(BLOCK_ROWS))
            .map(|(.., text)| *text)
            .collect::<Vec<_>>();
        let placed = (sorted.par_chunks(BLOCK_ROWS).enumerate())
            .map(|(chunk, texts)| {
                let first = (chunk * BLOCK_ROWS) as u64;
                spread(&mut texts.iter().copied().zip(first..))
            })
            .collect::<Vec<_>>();
        let places = (0..maps)
            .into_par_iter()
            .map(|map| {
                let texts = placed.iter().map(|placed| placed[map].len()).sum();
                let mut places = AHashMap::with_capacity(texts);
                places.extend(placed.iter().flat_map(|placed| &placed[map]).copied());
                places
            })
            .collect();
        Self {
            sorted,
            hasher,
            places,
        }
    }

    fn place(&self, text: &str) -> Result<u64> {
        let map = &self.places[self.hasher.hash_one(text) as usize % self.places.len()];
        let place = map.get(text).copied();
        place.with_context(|| format!("Missing binary string id for {text:?}"))
    }
}

fn prepared<'a>(
    rows: &'a [SettingsBytecodeInstance],
    lookup: &SettingsBinaryInstanceLookup<'_>,
) -> Result<Prepared<'a>> {
    let mut collected = SettingsBinaryCollection::default();
    for (row, instance) in rows.iter().enumerate() {
        collect_settings_instance_values(&mut collected, lookup, row, instance)?;
    }
    Prepared::of(rows.len(), collected, None)
}

impl<'a> Table<'a> {
    /// The table of the texts `counts` counts. Two texts of one hash are the
    /// same string: one of them a marker, or else the store is refused. The
    /// hash of a long text a capture holds is read from `long_hashes`.
    fn of(
        counts: SettingsStringCounts<'a>,
        long_hashes: Option<&ShardedMap<(usize, usize), [u8; 16]>>,
    ) -> Result<Self> {
        let mut short = Vec::with_capacity(counts.len());
        let mut long = BTreeMap::<[u8; 16], Vec<SettingsString<'a>>>::new();
        for (text, count) in counts {
            let hash = marked(&text).or_else(|| {
                (text.len() >= POOL_MIN_BYTES).then(|| {
                    if let Some(cache) = long_hashes
                        && let Cow::Borrowed(borrowed) = text
                    {
                        let key = (borrowed.as_ptr() as usize, borrowed.len());
                        if let Some(cached) = cache.get(&key) {
                            return cached;
                        }
                        let computed = digest(&[borrowed.as_bytes()]);
                        cache.insert(key, computed);
                        return computed;
                    }
                    digest(&[text.as_bytes()])
                })
            });
            match hash {
                Some(hash) => long.entry(hash).or_default().push(text),
                None => short.push((text, count)),
            }
        }
        short.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let mut texts = short.into_iter().map(|(text, _)| text).collect::<Vec<_>>();
        let (short, mut hashes, mut aliases) = (texts.len(), Vec::new(), Vec::new());
        for (hash, mut held) in long {
            held.sort_unstable_by_key(|text| marked(text).is_some());
            anyhow::ensure!(
                held.get(1).is_none_or(|text| marked(text).is_some()),
                "Two strings of a store share a hash"
            );
            let place = texts.len();
            let mut held = held.into_iter();
            texts.extend(held.next());
            aliases.extend(held.map(|text| (text, place)));
            hashes.push(hash);
        }
        Ok(Table {
            texts,
            short,
            hashes,
            aliases,
        })
    }

    fn ids(&self) -> SettingsStringIdMap<'_> {
        let mut ids = build_id_map(&self.texts);
        for (text, place) in &self.aliases {
            ids.insert(text.as_ref(), *place as u64);
        }
        ids
    }

    /// Each long string and its hash, with its text where it is no marker.
    fn pooled(&self) -> impl Iterator<Item = ([u8; 16], Option<&str>)> {
        (self.texts[self.short..].iter())
            .zip(&self.hashes)
            .map(|(text, hash)| (*hash, marked(text).is_none().then_some(text.as_ref())))
    }
}

impl<'a> Prepared<'a> {
    /// A block of `rows` rows whose values are `collected`, over row indices
    /// that start at 0. A property name is never a marker.
    fn of(
        rows: usize,
        collected: SettingsBinaryCollection<'a>,
        long_hashes: Option<&ShardedMap<(usize, usize), [u8; 16]>>,
    ) -> Result<Self> {
        let properties = Table::of(collected.property_counts, long_hashes)?;
        let groups = sorted_settings_property_groups(collected.property_groups, &properties.ids());
        Ok(Prepared {
            rows,
            strings: Table::of(collected.string_counts, long_hashes)?,
            properties,
            groups,
        })
    }

    /// The block's content, each long string named by its hash.
    fn content(&self, lookup: &SettingsBinaryInstanceLookup<'_>) -> Result<Vec<u8>> {
        let string_ids = self.strings.ids();
        let property_ids = self.properties.ids();
        let mut content = Vec::with_capacity(self.rows.saturating_mul(64));
        write_var_u64(&mut content, self.strings.texts.len() as u64)?;
        for text in &self.strings.texts[..self.strings.short] {
            write_var_u64(&mut content, (text.len() as u64) << 1)?;
            content.extend_from_slice(text.as_bytes());
        }
        for hash in &self.strings.hashes {
            write_var_u64(&mut content, 1)?;
            content.extend_from_slice(hash);
        }
        write_var_u64(&mut content, self.properties.texts.len() as u64)?;
        for name in &self.properties.texts {
            write_binary_string_id(&mut content, &string_ids, name)?;
        }
        write_settings_binary_property_groups(
            &mut content,
            &self.groups,
            &property_ids,
            &string_ids,
            lookup,
        )?;
        Ok(content)
    }

    /// The block's frame, which is the frame `held` where that holds the
    /// same content, and the long strings the block names. Its tables are
    /// dropped before the frame is compressed.
    fn framed<'s>(
        self,
        lookup: &SettingsBinaryInstanceLookup<'_>,
        held: Option<(&'s BlockStore<'_>, Frame)>,
        codec: &mut FrameCodec,
    ) -> Result<(Section<'s>, Pooled<'a>)> {
        let content = self.content(lookup)?;
        let Prepared {
            strings,
            properties,
            groups,
            ..
        } = self;
        drop((properties, groups));
        let pooled = (strings.texts.into_iter().skip(strings.short))
            .zip(strings.hashes)
            .map(|(text, hash)| (hash, marked(&text).is_none().then_some(text)))
            .collect();
        Ok((framed_with(&content, held, codec)?, pooled))
    }
}

/// Each entry of `entries` by its hash, with the number of blocks that name
/// it and whether it is a frame of its own: an entry `entries` gives no text
/// of is as `previous` holds it.
fn listed(
    entries: &PoolEntries<'_>,
    previous: Option<&BlockStore<'_>>,
) -> Result<Vec<([u8; 16], usize, bool)>> {
    (entries.iter())
        .map(|(hash, (count, text))| {
            let alone = match (text, previous) {
                (Some(text), _) => text.len() >= POOL_ALONE_BYTES,
                (None, Some(store)) => store.alone[store.entry_of(hash)?],
                (None, None) => bail!("A pool entry has no text to write"),
            };
            Ok((*hash, *count, alone))
        })
        .collect()
}

/// The frames of the pool `entries`, in the order `frame_plan` gives for
/// `listed`. A frame whose entries are the ones a frame of `previous` holds
/// is copied; any other is written from the texts `entries` give and, for an
/// entry they give none of, the text `previous` holds.
fn pool_frames<'s>(
    entries: &PoolEntries<'_>,
    listed: &[([u8; 16], usize, bool)],
    previous: Option<&'s BlockStore<'_>>,
) -> Result<Vec<Section<'s>>> {
    let hashes = listed.iter().map(|(hash, ..)| *hash).collect::<Vec<_>>();
    let alone = listed.iter().map(|(.., alone)| *alone).collect::<Vec<_>>();
    frame_plan(&hashes, &alone)
        .into_par_iter()
        .map_init(FrameCodec::new, |codec, planned| {
            let held = previous.and_then(|store| {
                let (frame, _) = store.slots[store.entry_of(&hashes[planned[0]]).ok()?];
                let frame = &store.pool[frame];
                let same = (frame.entries.iter().map(|entry| &store.hashes[*entry]))
                    .eq(planned.iter().map(|entry| &hashes[*entry]));
                same.then_some((store, frame.frame))
            });
            if let Some((store, frame)) = held {
                return store.raw(frame);
            }
            let mut content = Vec::new();
            for hash in planned.iter().map(|entry| &hashes[*entry]) {
                match (entries[hash].1, previous) {
                    (Some(text), _) => write_pool_entry(&mut content, text)?,
                    (None, Some(store)) => {
                        let (frame, place) = store.slots[store.entry_of(hash)?];
                        write_pool_entry(&mut content, &store.pool_frame(frame)?[place])?;
                    }
                    (None, None) => bail!("A pool entry has no text to write"),
                }
            }
            compressed_with(&content, codec)
        })
        .collect()
}

/// Appends a pool entry of `text` to a pool frame's content.
fn write_pool_entry(content: &mut Vec<u8>, text: &str) -> Result<()> {
    // Only canonical, padded base64 can round-trip through the binary form.
    if text.len().is_multiple_of(4)
        && let Ok(bytes) = BASE64.decode(text)
    {
        let tag = ((bytes.len() as u64) << 1) | 1;
        let packed = pack_hull(&bytes);
        let payload = if let Some((kind, ref data)) = packed {
            content.push(kind);
            data
        } else {
            &bytes
        };
        write_var_u64(content, tag)?;
        content.extend_from_slice(payload);
    } else {
        write_var_u64(content, (text.len() as u64) << 1)?;
        content.extend_from_slice(text.as_bytes());
    }
    Ok(())
}

/// Collision hulls interleave runs of small triangle indices with coordinates.
/// Align from the end to skip the variable-length prefix. Keep one byte per
/// word, followed by the verbatim words that needed an escape. No float math.
fn pack_hull(bytes: &[u8]) -> Option<(u8, Vec<u8>)> {
    if !matches!(bytes.strip_prefix(b"CSGPHS")?.first(), Some(6 | 7)) {
        return None;
    }
    if let Some(mesh) = hulls::pack(bytes) {
        return Some((1, mesh));
    }
    let (prefix, words) = bytes.as_rchunks::<4>();
    let mut packed = Vec::with_capacity(bytes.len());
    packed.extend_from_slice(prefix);
    packed.resize(prefix.len() + words.len(), 0);
    for (i, word) in words.iter().enumerate() {
        let value = u32::from_le_bytes(*word);
        if value >= 255 {
            packed.extend_from_slice(word);
        }
        packed[prefix.len() + i] = value.min(255) as u8;
    }
    (packed.len() + 1 < bytes.len()).then_some((0, packed))
}

fn unpack_hull(reader: &mut BytecodeReader<'_>, len: usize) -> Result<Vec<u8>> {
    let prefix = reader.read_bytes(len % 4)?;
    let indices = reader.read_bytes(len / 4)?;
    let mut bytes = Vec::with_capacity(len);
    bytes.extend_from_slice(prefix);
    for &index in indices {
        if index == 255 {
            bytes.extend_from_slice(reader.read_bytes(4)?);
        } else {
            bytes.extend_from_slice(&u32::from(index).to_le_bytes());
        }
    }
    Ok(bytes)
}

fn compressed(content: &[u8]) -> Result<Section<'static>> {
    let _span = crate::app::profile::span("frame compressed");
    let bytes = compress_store_frame(content, 1, true)?;
    Ok(Section {
        decoded: content.len(),
        digest: digest(&[&bytes]),
        bytes: Cow::Owned(bytes),
    })
}

/// A v12 file of these frames: the structure, the pool entries by hash with
/// the number of blocks that name each and whether it is a frame of its own,
/// the pool frames `frame_plan` gives for them, and the blocks with their
/// row counts.
fn assemble(
    structure: Section<'_>,
    entries: &[([u8; 16], usize, bool)],
    pool: &[Section<'_>],
    blocks: &[(usize, Section<'_>)],
) -> Result<Vec<u8>> {
    let sized = |head: &mut Vec<u8>, frame: &Section<'_>| {
        write_var_u64(head, frame.decoded as u64)?;
        write_var_u64(head, frame.bytes.len() as u64)?;
        head.extend_from_slice(&frame.digest);
        Ok::<_, anyhow::Error>(())
    };
    let hashes = entries.iter().map(|(hash, ..)| *hash).collect::<Vec<_>>();
    let alone = entries.iter().map(|(.., alone)| *alone).collect::<Vec<_>>();
    anyhow::ensure!(
        frame_plan(&hashes, &alone).len() == pool.len(),
        "A block store needs the pool frames its entries give"
    );
    let mut head = SETTINGS_BINARY_MAGIC.to_vec();
    head.push(SETTINGS_BINARY_VERSION);
    for part in writer() {
        write_var_u64(&mut head, part)?;
    }
    sized(&mut head, &structure)?;
    write_var_u64(&mut head, entries.len() as u64)?;
    for (hash, count, alone) in entries {
        head.extend_from_slice(hash);
        write_var_u64(&mut head, ((*count as u64) << 1) | u64::from(*alone))?;
    }
    for frame in pool {
        sized(&mut head, frame)?;
    }
    write_var_u64(&mut head, blocks.len() as u64)?;
    for (count, frame) in blocks {
        write_var_u64(&mut head, *count as u64)?;
        sized(&mut head, frame)?;
    }
    head.extend_from_slice(&digest(&[&head]));
    let frames = std::iter::once(&structure)
        .chain(pool)
        .chain(blocks.iter().map(|(_, frame)| frame));
    let size = head.len() + frames.clone().map(|frame| frame.bytes.len()).sum::<usize>();
    head.reserve_exact(size - head.len());
    for frame in frames {
        head.extend_from_slice(&frame.bytes);
    }
    Ok(head)
}

fn read_frame(reader: &mut BytecodeReader<'_>) -> Result<Frame> {
    let (decoded, len) = read_frame_lengths(reader)?;
    let digest = read_digest(reader)?;
    Ok(Frame {
        at: 0,
        len,
        decoded,
        digest,
    })
}

fn read_digest(reader: &mut BytecodeReader<'_>) -> Result<[u8; 16]> {
    Ok(reader.read_bytes(16)?.try_into()?)
}

type BlockUniqueIds = (Vec<Option<Box<str>>>, Vec<(usize, Value)>);

/// The digest of each frame a store lists in `head`, `BlockStore::head`, in
/// their order.
pub(crate) fn listed_frames(head: &[u8]) -> Result<Vec<[u8; 16]>> {
    let (store, _) = BlockStore::open_head(head)?;
    Ok(store.frames().map(|frame| frame.digest).collect())
}

impl<'a> BlockStore<'a> {
    /// The store a file holds, an older one in blocks.
    pub(crate) fn open(bytes: impl Into<Cow<'a, [u8]>>) -> Result<Self> {
        let mut bytes = bytes.into();
        if is_older_store(&bytes) {
            bytes = older_in_blocks(&bytes)?.into();
        }
        let (store, end) = Self::open_head(bytes)?;
        let held = store.bytes.len();
        anyhow::ensure!(end <= held, CUT_OFF);
        anyhow::ensure!(
            end == held,
            "The block store has {} bytes after its last frame",
            held - end
        );
        Ok(store)
    }

    /// How many instances a store of today's form says it holds.
    pub(crate) fn instance_count(bytes: &[u8]) -> Option<usize> {
        let held = is_block_store(bytes).then(|| BlockStore::open_head(bytes));
        Some(held?.ok()?.0.rows)
    }

    /// The store of the head `bytes` start with, whatever follows it, and
    /// where its last frame ends.
    fn open_head(bytes: impl Into<Cow<'a, [u8]>>) -> Result<(Self, usize)> {
        let bytes = bytes.into();
        let mut reader = BytecodeReader::new(&bytes);
        reader.read_magic()?;
        let version = reader
            .read_u8()
            .context("Missing settings bytecode version")?;
        if !(12..=SETTINGS_BINARY_VERSION).contains(&version) {
            bail!("Unsupported settings bytecode version {version}");
        }
        let writer = [
            reader
                .read_var_u64()
                .context("Missing block store writer")?,
            reader
                .read_var_u64()
                .context("Missing block store writer")?,
        ];
        let mut structure = read_frame(&mut reader)?;
        let entries = reader.read_len("pool entry count")?;
        let mut hashes = Vec::with_capacity(reader.capacity(entries, 17));
        let mut counts = Vec::with_capacity(reader.capacity(entries, 17));
        let mut alone = Vec::with_capacity(reader.capacity(entries, 17));
        for _ in 0..entries {
            let hash = read_digest(&mut reader)?;
            anyhow::ensure!(
                hashes.last().is_none_or(|last| *last < hash),
                "The pool entries of the block store do not rise by hash"
            );
            let tag = reader.read_len("pool entry block count")?;
            anyhow::ensure!(
                tag >> 1 > 0,
                "The block store keeps a pool entry no block names"
            );
            hashes.push(hash);
            counts.push(tag >> 1);
            alone.push(tag & 1 == 1);
        }
        let mut slots = vec![(0, 0); hashes.len()];
        let mut pool = Vec::new();
        for entries in frame_plan(&hashes, &alone) {
            for (place, entry) in entries.iter().enumerate() {
                slots[*entry] = (pool.len(), place);
            }
            pool.push(PoolFrame {
                frame: read_frame(&mut reader)?,
                entries,
            });
        }
        let block_count = reader.read_len("block count")?;
        let mut blocks = Vec::with_capacity(reader.capacity(block_count, 19));
        let mut rows = 0;
        for _ in 0..block_count {
            let count = reader.read_len("block row count")?;
            anyhow::ensure!(count > 0, "A value block holds no rows");
            let frame = read_frame(&mut reader)?;
            blocks.push(Block {
                frame,
                first: rows,
                count,
            });
            rows = usize::saturating_add(rows, count);
        }
        // Readers make room for the rows before they read the structure.
        DecodeBudget::for_store(bytes.len()).instances(rows)?;
        anyhow::ensure!(
            counts.iter().all(|count| *count <= blocks.len()),
            "A pool entry of the block store is named by more blocks than it has"
        );
        let head = reader.position();
        if read_digest(&mut reader)? != digest(&[&bytes[..head]]) {
            bail!("The head of the block store does not match its digest");
        }
        let mut at = reader.position();
        for frame in std::iter::once(&mut structure)
            .chain(pool.iter_mut().map(|pool| &mut pool.frame))
            .chain(blocks.iter_mut().map(|block| &mut block.frame))
        {
            frame.at = at;
            at = at.checked_add(frame.len).context(CUT_OFF)?;
        }
        let read_pool = pool.iter().map(|_| Mutex::new(None)).collect();
        let budget = DecodeBudget::for_store(bytes.len());
        let store = Self {
            bytes,
            writer,
            structure,
            pool,
            hashes,
            counts,
            alone,
            slots,
            blocks,
            rows,
            budget,
            read_pool,
            referring: OnceLock::new(),
            #[cfg(test)]
            reserved: AtomicUsize::new(0),
        };
        Ok((store, at))
    }

    fn frames(&self) -> impl Iterator<Item = Frame> + '_ {
        std::iter::once(self.structure)
            .chain(self.pool.iter().map(|pool| pool.frame))
            .chain(self.blocks.iter().map(|block| block.frame))
    }

    /// Where the head ends, which lists the frames by their digests, and each
    /// frame with its digest: an edit leaves most of them as they are.
    pub(crate) fn pieces(&self) -> (usize, impl Iterator<Item = ([u8; 16], Range<usize>)> + '_) {
        let frames = self.frames();
        let frames = frames.map(|frame| (frame.digest, frame.at..frame.at + frame.len));
        (self.structure.at, frames)
    }

    /// The store whose whole reads hold each payload of some size once, by
    /// its handle (see `settings::held`).
    pub(crate) fn holding(mut self) -> Self {
        self.budget = DecodeBudget::for_store(self.bytes.len()).holding_payloads();
        self
    }

    /// Whether this writer wrote the file, whose frames it then copies.
    pub(crate) fn of_this_writer(&self) -> bool {
        self.writer == writer()
    }

    /// Whether this writer wrote the file in blocks of `block_rows` rows, so
    /// that a write over it gives the file a whole encode in such blocks
    /// gives.
    fn cut_in(&self, block_rows: usize) -> bool {
        let cut = block_ranges(self.rows, block_rows);
        self.of_this_writer() && self.blocks.iter().map(Block::rows).eq(cut)
    }

    /// `cut_in` the blocks `encode_settings_bytecode` cuts.
    pub(crate) fn cut_whole(&self) -> bool {
        self.cut_in(BLOCK_ROWS)
    }

    /// Whether every frame of the file is as its head says.
    pub(crate) fn intact(&self) -> bool {
        self.intact_beside(None)
    }

    /// `intact` but for the frames that `other` holds too.
    pub(crate) fn intact_beside(&self, other: Option<&BlockStore<'_>>) -> bool {
        let held = other.into_iter().flat_map(|other| {
            let frames = other
                .frames()
                .map(move |frame| (frame.digest, (other, frame)));
            frames.collect::<Vec<_>>()
        });
        let held = held.collect::<ahash::AHashMap<_, _>>();
        let frames = self.frames().collect::<Vec<_>>();
        (frames.par_iter()).all(|frame| {
            let is_held = |held: &(&BlockStore<'_>, Frame)| self.holds_frame(*frame, *held);
            held.get(&frame.digest).is_some_and(is_held) || self.frame_bytes(*frame).is_ok()
        })
    }

    /// The digest of `structure_frame`, as the file holds it.
    pub(super) fn structure_digest(&self) -> [u8; 16] {
        self.structure.digest
    }

    /// The payload the instances are read from.
    pub(super) fn structure_frame(&self) -> Result<Vec<u8>> {
        self.content(self.structure)
    }

    /// Whether the structure holds `text`, read without building an
    /// instance: where it does not, none has it as its id, name or class.
    pub(crate) fn structure_holds(&self, text: &str) -> Result<bool> {
        let content = self.content(self.structure)?;
        Ok(memmem::find(&content, text.as_bytes()).is_some())
    }

    fn structure_of(&self, content: Vec<u8>) -> Result<SettingsBytecode> {
        let mut reader = BytecodeReader::new(&content);
        let header = decode_settings_payload_header(&mut reader, &self.budget)?;
        anyhow::ensure!(
            header.instance_count == self.rows,
            "The structure of the block store holds {} instances and its blocks {}",
            header.instance_count,
            self.rows
        );
        anyhow::ensure!(
            header.properties.is_empty() && reader.read_len("property group count")? == 0,
            "The structure of the block store holds values"
        );
        reader.finish()?;
        Ok(SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: header.instances,
        })
    }

    /// The whole document, as the v11 decode of the same document gives it.
    /// Blocks are opened and decoded in bounded batches so temporary block
    /// buffers and decoded column vectors stay bounded on very large stores.
    pub(crate) fn decode(&self) -> Result<SettingsBytecode> {
        let structure = self.content(self.structure)?;
        #[cfg(test)]
        WHOLE_DECODES.set(WHOLE_DECODES.get() + 1);
        let mut document = self.structure_of(structure)?;
        let mut chunks = self.split(&mut document.instances);
        for (batch_idx, batch) in chunks.chunks_mut(KEPT_BLOCKS).enumerate() {
            let first_block = batch_idx * KEPT_BLOCKS;
            batch
                .par_iter_mut()
                .enumerate()
                .try_for_each(|(offset, rows)| {
                    let open = self.open_block(first_block + offset)?;
                    self.block_into(&open, rows, |_| true, Texts::All)
                })?;
        }
        Ok(document)
    }

    /// Streams the store block-by-block in bounded batches into a compact
    /// representation suitable for streamed identity alignment without ever
    /// holding all decoded properties in memory at once.
    pub(crate) fn compact(
        &self,
    ) -> Result<(crate::settings::equivalence::CompactDocument, Vec<String>)> {
        use crate::settings::equivalence::{
            CompactDocument, CompactRowMeta, compact_row, stabilize_instance_references,
        };
        const COMPACT_BLOCKS_AT_ONCE: usize = 4;
        let _span = crate::app::profile::span("store compact decode");
        self.budget.renew();
        let structure = self.content(self.structure)?;
        let mut document = self.structure_of(structure)?;
        let ids: Vec<String> = document
            .instances
            .iter()
            .map(|instance| instance.settings_id.clone())
            .collect();
        let count = document.instances.len();
        let mut unique_ids: Vec<Option<Box<str>>> = vec![None; count];
        let mut meta: Vec<CompactRowMeta> = vec![
            CompactRowMeta {
                exact_digest: [0; 16],
                full_digest: [0; 16],
                compared_digest: [0; 16],
                unique_id_digest: [0; 16],
                keys_hash: 0,
                strict_digest: 0,
                reflexive: true,
                may_gain_values: false,
                has_ref: false,
            };
            count
        ];
        let mut cameras: Vec<(usize, SettingsBytecodeInstance)> = Vec::new();
        let mut inst_chunks = self.split(&mut document.instances);
        let mut uid_chunks = self.split(&mut unique_ids);
        let mut meta_chunks = self.split(&mut meta);
        for (batch_idx, ((inst_batch, uid_batch), meta_batch)) in inst_chunks
            .chunks_mut(COMPACT_BLOCKS_AT_ONCE)
            .zip(uid_chunks.chunks_mut(COMPACT_BLOCKS_AT_ONCE))
            .zip(meta_chunks.chunks_mut(COMPACT_BLOCKS_AT_ONCE))
            .enumerate()
        {
            let first_block = batch_idx * COMPACT_BLOCKS_AT_ONCE;
            let batch_cameras: Vec<Vec<(usize, SettingsBytecodeInstance)>> = inst_batch
                .par_iter_mut()
                .zip(uid_batch.par_iter_mut())
                .zip(meta_batch.par_iter_mut())
                .enumerate()
                .map(|(offset, ((rows, uids), metas))| {
                    let block_index = first_block + offset;
                    let block_first = self.blocks[block_index].first;
                    let open = self.open_block(block_index)?;
                    self.block_into(&open, rows, |_| true, Texts::All)?;
                    let mut local_cameras = Vec::new();
                    for (row_offset, ((inst, uid_slot), meta_slot)) in rows
                        .iter_mut()
                        .zip(uids.iter_mut())
                        .zip(metas.iter_mut())
                        .enumerate()
                    {
                        stabilize_instance_references(inst, &ids);
                        let (uid, row_meta, cam) = compact_row(inst);
                        *uid_slot = uid;
                        *meta_slot = row_meta;
                        if let Some(cam) = cam {
                            local_cameras.push((block_first + row_offset, cam));
                        }
                    }
                    Ok(local_cameras)
                })
                .collect::<Result<Vec<_>>>()?;
            for local in batch_cameras {
                cameras.extend(local);
            }
        }
        Ok((
            CompactDocument {
                document,
                unique_ids,
                meta,
                cameras,
            },
            ids,
        ))
    }

    /// Decodes and stabilizes only the requested rows, reusing the store's
    /// already-decoded bare structure records and opening each needed block on
    /// demand.
    pub(crate) fn hydrate_rows(
        &self,
        bare: &[SettingsBytecodeInstance],
        ids: &[String],
        rows: &[usize],
    ) -> Result<Vec<(usize, SettingsBytecodeInstance)>> {
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        self.budget.renew();
        let rows = self.chosen(rows)?;
        let groups: Vec<&[usize]> = rows
            .chunk_by(|left, right| self.block_of(*left) == self.block_of(*right))
            .collect();
        let read_group = |group: &[usize]| -> Result<Vec<(usize, SettingsBytecodeInstance)>> {
            let block_index = self.block_of(group[0]);
            let first = self.blocks[block_index].first;
            let open = self.open_block(block_index)?;
            let mut values = (0..self.blocks[block_index].count)
                .map(|_| DecodedRowValues::default())
                .collect::<Vec<_>>();
            let keep = |row: usize| group.binary_search(&(first + row)).is_ok();
            self.block_into(&open, &mut values, keep, Texts::Resolved(&|_| true))?;
            Ok(group
                .iter()
                .map(|&row| {
                    let b = &bare[row];
                    let row_vals = std::mem::take(&mut values[row - first]);
                    let mut inst = SettingsBytecodeInstance {
                        settings_id: b.settings_id.clone(),
                        name: b.name.clone(),
                        class_name: b.class_name.clone(),
                        parent_index: b.parent_index,
                        properties: row_vals.properties,
                        attributes: row_vals.attributes,
                    };
                    crate::settings::equivalence::stabilize_instance_references(&mut inst, ids);
                    (row, inst)
                })
                .collect())
        };
        let parts = if groups.len() >= 2 && rayon::current_num_threads() > 1 {
            groups
                .into_par_iter()
                .map(read_group)
                .collect::<Result<Vec<_>>>()?
        } else {
            groups
                .into_iter()
                .map(read_group)
                .collect::<Result<Vec<_>>>()?
        };
        Ok(parts.into_iter().flatten().collect())
    }

    /// The whole document of the structure's content and every block opened.
    fn decode_opened(
        &self,
        structure: Vec<u8>,
        opened: Vec<OpenBlock>,
    ) -> Result<SettingsBytecode> {
        #[cfg(test)]
        WHOLE_DECODES.set(WHOLE_DECODES.get() + 1);
        let mut document = self.structure_of(structure)?;
        self.split(&mut document.instances)
            .into_par_iter()
            .zip(opened)
            .try_for_each(|(rows, open)| self.block_into(&open, rows, |_| true, Texts::All))?;
        Ok(document)
    }

    /// The values of the rows at `rows`, in rising order and each once, as the
    /// whole decode gives them. Only the blocks of those rows are read, and of
    /// the pool only the frames that hold the entries those rows name. A read
    /// takes as many rows as the head gives each block, which only the
    /// structure checks: callers read the structure first.
    pub(crate) fn rows(&self, rows: &[usize]) -> Result<Vec<(usize, DecodedRowValues)>> {
        let rows = self.chosen(rows)?;
        let read = rows
            .chunk_by(|left, right| self.block_of(*left) == self.block_of(*right))
            .collect::<Vec<_>>()
            .into_par_iter()
            .map(|rows| {
                let index = self.block_of(rows[0]);
                let first = self.blocks[index].first;
                let mut mask = vec![false; self.blocks[index].count];
                for &row in rows {
                    mask[row - first] = true;
                }
                let keep = |row: usize| mask[row];
                let mut values = self.block_values(index, keep, Texts::Resolved(&|_| true))?;
                Ok(rows
                    .iter()
                    .map(|row| {
                        let mut values = std::mem::take(&mut values[row - first]);
                        values.properties.share();
                        values.attributes.share();
                        (*row, values)
                    })
                    .collect::<Vec<_>>())
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(read.into_iter().flatten().collect())
    }

    /// The file a whole encode gives of the document an edit leaves, whose
    /// instances are `document`'s. An instance `placed` marks as held holds
    /// its values in `document`; any other keeps the stored values of the
    /// row it was read at, each reference by position following its
    /// instance. `moved` gives each string a reference may name an instance
    /// by that the records give or take.
    ///
    /// Where every row stays at its place, after an edit of values or one
    /// that adds instances behind the last, only the blocks of the held
    /// instances are written, read with a marker for each pool entry, and
    /// the pool frames whose entries change; the counts of the head follow
    /// from what those blocks named before and name now, and each other
    /// block whose table holds one of `moved` is read and written where it
    /// comes out otherwise. Where rows moved, every block is written from
    /// the blocks that held its rows. Blocks are read a few at a time, each
    /// batch on a budget of its own, and every frame that comes out the same
    /// is copied. Where rows moved, the structure is written beside the
    /// blocks; else the few blocks written come first. `whole` writes every
    /// block and then the structure from what the store holds, also where the
    /// edit leaves them alone.
    fn rewrite(
        &self,
        document: &SettingsBytecode,
        placed: Placed<'_>,
        moved: &[&str],
        (whole, standing): (bool, bool),
        patch: Option<RowPatch<'_>>,
    ) -> Result<Vec<u8>> {
        let settling = crate::app::profile::span("store document settled");
        let settled = settled_settings_document(document)?;
        drop(settling);
        let prepared = crate::app::profile::span("store rewrite prepared");
        let ranges = block_ranges(settled.instances.len(), self.block_rows());
        let kept = (placed.to.iter().enumerate()).all(|(row, now)| *now == Some(row))
            && self.blocks.len() <= ranges.len()
            && (self.blocks.iter().zip(&ranges))
                .all(|(block, range)| block.first == range.start && block.rows().end <= range.end);
        let long = (settled.instances.iter())
            .flat_map(|row| [row.settings_id.as_str(), row.name.as_str()])
            .chain(moved.iter().copied())
            .filter(|text| text.len() >= POOL_MIN_BYTES)
            .map(|text| digest(&[text.as_bytes()]))
            .collect();
        let edit = Rewrite {
            document: &settled,
            placed,
            ranges,
            kept,
            whole,
            standing,
            moved: moved.iter().copied().collect(),
            long,
            lookup: document_reference_lookup(&settled, true),
            patch,
        };
        drop(prepared);
        let structure = || {
            let _structuring = crate::app::profile::span("store structure written");
            if !whole && kept && settled.instances.len() == self.rows && moved.is_empty() {
                return self.raw(self.structure);
            }
            let content = structure_content(&settled)?;
            let held = whole.then_some((self, self.structure));
            framed_with(&content, held, &mut FrameCodec::threaded())
        };
        let (written, structure) = match whole || (kept && settled.instances.len() < 4096) {
            true => (self.rewritten_blocks(&edit), structure()),
            false => rayon::join(|| self.rewritten_blocks(&edit), structure),
        };
        let (mut counts, brought, sections) = written?;
        let structure = structure?;
        let _assembled = crate::app::profile::span("store pool written");
        counts.retain(|_, count| *count > 0);
        let entries = (counts.iter())
            .map(|(hash, count)| (*hash, (*count, brought.get(hash).map(String::as_str))))
            .collect::<PoolEntries<'_>>();
        let listed = listed(&entries, Some(self))?;
        let pool = pool_frames(&entries, &listed, Some(self))?;
        let blocks = (sections.into_iter().zip(&edit.ranges).enumerate())
            .map(|(index, (section, range))| {
                let section = match section {
                    Some(section) => section,
                    None => self.raw(self.blocks[index].frame)?,
                };
                Ok((range.len(), section))
            })
            .collect::<Result<Vec<_>>>()?;
        assemble(structure, &listed, &pool, &blocks)
    }

    /// The blocks of the file `edit` writes, each where it is written anew,
    /// with the count of each pool entry they leave and the text of each
    /// entry they bring.
    fn rewritten_blocks(&self, edit: &Rewrite<'_>) -> Result<RewrittenBlocks<'_>> {
        let _written = crate::app::profile::span("store blocks rewritten");
        let mut counts = BTreeMap::new();
        if edit.kept {
            counts.extend(self.hashes.iter().copied().zip(self.counts.iter().copied()));
        }
        let mut brought = BTreeMap::<[u8; 16], String>::new();
        let mut sections = (edit.ranges.iter().map(|_| None)).collect::<Vec<Option<Section<'_>>>>();
        let indices = (0..edit.ranges.len()).collect::<Vec<_>>();
        let mut written = Vec::with_capacity(indices.len());
        let checking = crate::app::profile::span("store blocks checked");
        for batch in indices.chunks(STANDING_BATCH) {
            self.budget.renew();
            let _batch = crate::app::profile::span("store block batch checked");
            let standing = (batch.par_iter())
                .map(|index| self.standing(edit, *index))
                .collect::<Result<Vec<_>>>()?;
            written.extend(standing);
        }
        drop(checking);
        let rest = (indices.iter().copied())
            .filter(|index| written[*index].is_none())
            .collect::<Vec<_>>();
        let writing = crate::app::profile::span("store blocks written anew");
        for batch in rest.chunks(RESTRUCTURED_BATCH.max(rayon::current_num_threads())) {
            self.budget.renew();
            let _batch = crate::app::profile::span("store block batch written");
            // Blocks whose rows stay put can be read, rebuilt and dropped
            // independently. Moved rows still share one read of their sources.
            let group = if edit.kept { 1 } else { batch.len() };
            let parts = batch
                .par_chunks(group)
                .map(|part| self.rewritten(edit, part))
                .collect::<Result<Vec<_>>>()?;
            for (index, block) in batch.iter().zip(parts.into_iter().flatten()) {
                written[*index] = Some(Some(block));
            }
        }
        drop(writing);
        let _counted = crate::app::profile::span("store pool entries counted");
        for (index, written) in written.into_iter().enumerate() {
            let Some(Some(written)) = written else {
                continue;
            };
            self.unname(&mut counts, written.before)?;
            for (hash, text) in written.now {
                *counts.entry(hash).or_default() += 1;
                let Some(text) = text else {
                    continue;
                };
                let held = brought.entry(hash).or_insert_with(|| text.clone());
                anyhow::ensure!(*held == text, "Two strings of a store share a hash");
            }
            sections[index] = Some(written.section);
        }
        Ok((counts, brought, sections))
    }

    /// The file after `patch` changed, in the rows `rows` marks, values of the
    /// properties `names` takes, `Attributes` for the attributes: each block
    /// of such a row keeps its table and its other property groups as they
    /// stand and takes those properties written anew from its rows, so every
    /// other frame is copied and no pool frame is read. Another writer's file
    /// or a new long string or reference needs `EditedStore::encode_patched`.
    pub(crate) fn patched(
        &self,
        rows: &[bool],
        names: &(dyn Fn(&str) -> bool + Sync),
        patch: &(dyn Fn(usize, &mut SettingsBytecodeInstance) + Sync),
    ) -> Result<Option<Vec<u8>>> {
        if !self.of_this_writer() {
            return Ok(None);
        }
        let lookup = SettingsBinaryInstanceLookup::default();
        let written = |index: usize, block: &Block| -> Result<Option<Section<'_>>> {
            if !rows[block.rows()].contains(&true) {
                return self.raw(block.frame).map(Some);
            }
            let open = self.open_block(index)?;
            let mut held = (0..block.count)
                .map(|_| DecodedRowValues::default())
                .collect::<Vec<_>>();
            self.values(
                &open,
                &mut held,
                |_| true,
                |name, _| names(name),
                Texts::Marked,
            )?;
            let mut held = (held.into_iter())
                .map(|values| SettingsBytecodeInstance {
                    settings_id: String::new(),
                    name: String::new(),
                    class_name: String::new(),
                    parent_index: None,
                    properties: values.properties,
                    attributes: values.attributes,
                })
                .collect::<Vec<_>>();
            let mut refers = false;
            for row in block.rows().filter(|row| rows[*row]) {
                patch(row, &mut held[row - block.first]);
            }
            let mut collected = SettingsBinaryCollection::default();
            for (row, instance) in held.iter().enumerate() {
                let values = instance.properties.values();
                for value in values.chain(instance.attributes.values()) {
                    for_each_reference(value, &mut |_| refers = true);
                }
                if refers {
                    return Ok(None);
                }
                collect_settings_instance_values(&mut collected, &lookup, row, instance)?;
            }
            let table = (open.strings.iter())
                .map(|string| match string {
                    BlockString::Own(text) => Cow::Borrowed(text.as_str()),
                    BlockString::Pool(entry) => Cow::Owned(marker(&self.hashes[*entry])),
                })
                .collect::<Vec<_>>();
            let mut string_ids = build_id_map(&table);
            let mut property_ids = (open.properties.iter().zip(0..))
                .map(|(id, place)| (table[*id].as_ref(), place))
                .collect::<SettingsStringIdMap<'_>>();
            let (mut added, mut named) = (Vec::new(), Vec::new());
            for name in collected.property_counts.keys() {
                if !property_ids.contains_key(name.as_ref()) {
                    property_ids.insert(name, (open.properties.len() + named.len()) as u64);
                    named.push(name.as_ref());
                }
            }
            for text in collected
                .string_counts
                .keys()
                .map(Cow::as_ref)
                .chain(named.iter().copied())
            {
                if !string_ids.contains_key(text) {
                    refers |= text.len() >= POOL_MIN_BYTES;
                    string_ids.insert(text, (table.len() + added.len()) as u64);
                    added.push(text);
                }
            }
            if refers {
                return Ok(None);
            }
            let mut content = Vec::with_capacity(open.content.len() + 64);
            if added.is_empty() && named.is_empty() {
                content.extend_from_slice(&open.content[..open.rest]);
            } else {
                let mut reader = BytecodeReader::new(&open.content);
                reader.read_len("string count")?;
                write_var_u64(&mut content, (table.len() + added.len()) as u64)?;
                for string in &open.strings {
                    let from = reader.position();
                    match string {
                        BlockString::Own(_) => drop(
                            reader
                                .read_len("string")
                                .and_then(|tag| reader.read_bytes(tag >> 1))?,
                        ),
                        BlockString::Pool(_) => drop(reader.read_bytes(1 + 16)?),
                    }
                    content.extend_from_slice(&open.content[from..reader.position()]);
                }
                for text in &added {
                    write_var_u64(&mut content, (text.len() as u64) << 1)?;
                    content.extend_from_slice(text.as_bytes());
                }
                write_var_u64(&mut content, (open.properties.len() + named.len()) as u64)?;
                for id in (open.properties.iter().map(|id| *id as u64))
                    .chain(named.iter().map(|name| string_ids[name]))
                {
                    write_var_u64(&mut content, id)?;
                }
            }
            let mut reader = BytecodeReader::new(&open.content[open.rest..]);
            let mut kept = Vec::new();
            let mut count = 0;
            for _ in 0..reader.read_len("property group count")? {
                let from = reader.position();
                let property = reader.read_len("property id")?;
                reader.read_u8()?;
                reader.read_len("property value count")?;
                let body = reader.read_len("property group byte length")?;
                reader.read_bytes(body)?;
                if !names(&table[open.properties[property]]) {
                    kept.extend_from_slice(
                        &open.content[open.rest + from..open.rest + reader.position()],
                    );
                    count += 1;
                }
            }
            let groups = sorted_settings_property_groups(collected.property_groups, &property_ids);
            let mut anew = Vec::new();
            write_settings_binary_property_groups(
                &mut anew,
                &groups,
                &property_ids,
                &string_ids,
                &lookup,
            )?;
            let mut reader = BytecodeReader::new(&anew);
            reader.read_var_u64()?;
            write_var_u64(&mut content, (count + groups.len()) as u64)?;
            content.extend_from_slice(&kept);
            content.extend_from_slice(&anew[reader.position()..]);
            compressed(&content).map(Some)
        };
        let blocks = (self.blocks.par_iter().enumerate())
            .map(|(index, block)| Ok(written(index, block)?.map(|section| (block.count, section))))
            .collect::<Result<Option<Vec<_>>>>()?;
        let Some(blocks) = blocks else {
            return Ok(None);
        };
        let entries = (0..self.hashes.len())
            .map(|entry| (self.hashes[entry], self.counts[entry], self.alone[entry]))
            .collect::<Vec<_>>();
        let pool =
            (self.pool.iter().map(|held| self.raw(held.frame))).collect::<Result<Vec<_>>>()?;
        assemble(self.raw(self.structure)?, &entries, &pool, &blocks).map(Some)
    }

    /// Block `index` of the file `edit` writes where the block the store
    /// holds there gives it without a write from its rows: none where that
    /// block stands as it is, its rows holding their stored values at their
    /// places and its table none of the strings the edit moved. A block whose
    /// rows all stand where they stood, whose references by position name the
    /// rows they named, and which names no instance of the store otherwise
    /// (`block_references`) holds the same values too; where rows moved it is
    /// copied, with the pool entries it names. `None` for a block `rewritten`
    /// writes.
    fn standing(&self, edit: &Rewrite<'_>, index: usize) -> Result<Option<Option<Written<'_>>>> {
        let range = edit.ranges[index].clone();
        let Placed { from, to, held, .. } = edit.placed;
        let patched = |row: usize| edit.patch.is_some_and(|(rows, _)| rows[row]);
        let untouched =
            !edit.whole && edit.kept && !range.clone().any(|row| held[row] || patched(row));
        let stays = edit.standing
            && !edit.whole
            && !edit.kept
            && (self.blocks.get(index)).is_some_and(|block| block.rows() == range)
            && range
                .clone()
                .all(|row| !held[row] && from[row] == Some(row));
        if !untouched && !stays {
            return Ok(None);
        }
        if untouched && edit.moved.is_empty() {
            return Ok(Some(None));
        }
        let _checking = crate::app::profile::span("store block checked");
        let root_service = edit.lookup.root_service.as_deref();
        let long = |entry: usize| edit.long.contains(&self.hashes[entry]);
        let stands = |row: &usize| to.get(*row) == Some(&Some(*row));
        let known = (self.referring.get()).filter(|(_, root, _)| root.as_deref() == root_service);
        let entries = if let Some((hasher, _, blocks)) = known {
            let block = &blocks[index];
            let holds = |text: &&str| block.texts.binary_search(&hasher.hash_one(*text)).is_ok();
            let names = || edit.moved.iter().any(holds) || block.entries.iter().copied().any(long);
            if !(block.alike && block.named.iter().all(stands) || untouched && !names()) {
                return Ok(None);
            }
            block.entries.clone()
        } else {
            let open = self.open_block(index)?;
            let names = |string: &BlockString| match string {
                BlockString::Own(text) => edit.moved.contains(text.as_str()),
                BlockString::Pool(entry) => long(*entry),
            };
            if !untouched || open.strings.iter().any(names) {
                let (named, alike) = self.block_references((&open, index), root_service)?;
                if !(alike && named.iter().all(|(_, named)| stands(named))) {
                    return Ok(None);
                }
            }
            open.pool_entries().collect()
        };
        if untouched {
            return Ok(Some(None));
        }
        let named = entries.into_iter().map(|entry| self.hashes[entry]);
        let section = self.raw(self.blocks[index].frame)?;
        let now = (named.collect::<AHashSet<_>>().into_iter())
            .map(|hash| (hash, None))
            .collect();
        Ok(Some(Some(Written {
            section,
            before: Vec::new(),
            now,
        })))
    }

    /// The blocks `batch` of the file `edit` writes, from the blocks that
    /// held their rows and the values the document holds. Each block that
    /// held rows of the batch is read once, for all of them.
    fn rewritten(&self, edit: &Rewrite<'_>, batch: &[usize]) -> Result<Vec<Written<'_>>> {
        let Placed { from, to, held, .. } = edit.placed;
        let mut sources = Vec::with_capacity(batch.len());
        for index in batch {
            let mut own = Vec::new();
            let rows = edit.ranges[*index].clone().filter(|row| !held[*row]);
            own.extend(
                rows.filter_map(|row| from[row])
                    .map(|row| self.block_of(row)),
            );
            if edit.kept && *index < self.blocks.len() {
                own.push(*index);
            }
            own.sort_unstable();
            own.dedup();
            sources.push(own);
        }
        let mut read = sources.iter().flatten().copied().collect::<Vec<_>>();
        read.sort_unstable();
        read.dedup();
        let target = |now: usize| {
            let place = batch.partition_point(|index| edit.ranges[*index].end <= now);
            (batch.get(place))
                .is_some_and(|index| edit.ranges[*index].start <= now)
                .then_some(place)
        };
        let placed = |source: usize, row: usize| {
            to[self.blocks[source].first + row].filter(|now| !held[*now] && target(*now).is_some())
        };
        let resolved = |hash: &[u8; 16]| edit.long.contains(hash);
        let texts = match edit.long.is_empty() {
            true => Texts::Marked,
            false => Texts::Resolved(&resolved),
        };
        let opened = (read.par_iter())
            .map(|source| {
                let _reading = crate::app::profile::span("store block rows read");
                let open = self.open_block(*source)?;
                let mut values = (0..self.blocks[*source].count)
                    .map(|_| DecodedRowValues::default())
                    .collect::<Vec<_>>();
                let keep = |row: usize| placed(*source, row).is_some();
                self.block_into(&open, &mut values, keep, texts)?;
                Ok((open, values))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut rows = (batch.par_iter())
            .map(|index| edit.document.instances[edit.ranges[*index].clone()].to_vec())
            .collect::<Vec<_>>();
        let mut blocks = Vec::with_capacity(opened.len());
        for (source, (open, values)) in read.iter().zip(opened) {
            for (row, values) in values.into_iter().enumerate() {
                let Some(now) = placed(*source, row) else {
                    continue;
                };
                let place = target(now).context("A row left the blocks it was read for")?;
                let instance = &mut rows[place][now - edit.ranges[batch[place]].start];
                instance.properties = values.properties;
                instance.attributes = values.attributes;
            }
            blocks.push(open);
        }
        let open = |source: &usize| read.binary_search(source).ok().map(|place| &blocks[place]);
        (batch.par_iter().zip(rows).zip(&sources))
            .map(|((index, mut rows), sources)| {
                let _encoding = crate::app::profile::span("store block encoded");
                for (instance, now) in rows.iter_mut().zip(edit.ranges[*index].clone()) {
                    if held[now] {
                        continue;
                    }
                    if !edit.kept && from[now].is_some() {
                        edit.placed.remap(now, instance);
                    }
                    if let Some((_, patch)) = edit.patch.filter(|(rows, _)| rows[now]) {
                        patch(now, instance);
                    }
                    for value in instance.attributes.values_mut() {
                        if let Some(canonical) = canonical_attribute_value(value) {
                            *value = canonical;
                        }
                    }
                    settle_forced_properties(&mut instance.properties);
                }
                if edit.patch.is_some() {
                    validate_settings_record_properties(&rows)?;
                }
                let block = prepared(&rows, &edit.lookup)?;
                let content = block.content(&edit.lookup)?;
                let stands = (sources.contains(index).then(|| open(index)).flatten())
                    .is_some_and(|open| open.content == content);
                let section = match stands {
                    true => self.raw(self.blocks[*index].frame)?,
                    false => compressed(&content)?,
                };
                let before = match edit.kept {
                    true => (sources.iter().filter_map(open))
                        .flat_map(OpenBlock::pool_entries)
                        .collect(),
                    false => Vec::new(),
                };
                let now = (block.strings.pooled())
                    .map(|(hash, text)| {
                        let brought = text.filter(|_| self.entry_of(&hash).is_err());
                        (hash, brought.map(str::to_string))
                    })
                    .collect();
                Ok(Written {
                    section,
                    before,
                    now,
                })
            })
            .collect()
    }

    /// The rows of each block of this store but the last, which a file that
    /// gains rows keeps.
    fn block_rows(&self) -> usize {
        match self.blocks.as_slice() {
            [first, _, ..] => first.count,
            _ => BLOCK_ROWS.max(self.rows),
        }
    }

    /// Takes from `counts` one count of each pool entry of `named`, a block
    /// that named them.
    fn unname(
        &self,
        counts: &mut BTreeMap<[u8; 16], usize>,
        named: impl IntoIterator<Item = usize>,
    ) -> Result<()> {
        let named = (named.into_iter())
            .map(|entry| self.hashes[entry])
            .collect::<AHashSet<_>>();
        for hash in named {
            let count = counts.get_mut(&hash).context("A pool entry is missing")?;
            *count = count
                .checked_sub(1)
                .context("A pool entry is named by more blocks than its count")?;
        }
        Ok(())
    }

    /// The rows `wanted` takes by their stored values that may hold a
    /// reference, a marker in place of each pool entry: of the blocks whose
    /// table holds one of `strings`, or of every block where there are none.
    /// Blocks are read a few at a time, each batch on a budget of its own.
    fn rows_where(
        &self,
        strings: Option<&AHashSet<&str>>,
        wanted: impl Fn(&DecodedRowValues) -> bool + Sync,
    ) -> Result<Vec<usize>> {
        let long = (strings.into_iter().flatten())
            .filter(|text| text.len() >= POOL_MIN_BYTES)
            .map(|text| digest(&[text.as_bytes()]))
            .collect::<AHashSet<_>>();
        let names = |string: &BlockString| match (string, strings) {
            (_, None) => true,
            (BlockString::Own(text), Some(strings)) => strings.contains(text.as_str()),
            (BlockString::Pool(entry), _) => long.contains(&self.hashes[*entry]),
        };
        let indices = (0..self.blocks.len()).collect::<Vec<_>>();
        let mut rows = Vec::new();
        for batch in indices.chunks(STANDING_BATCH) {
            self.budget.renew();
            let _batch = crate::app::profile::span("store rows batch searched");
            let found = (batch.par_iter())
                .map(|index| {
                    let open = self.open_block(*index)?;
                    if strings.is_some() && !open.strings.iter().any(names) {
                        return Ok(Vec::new());
                    }
                    let block = &self.blocks[*index];
                    let mut values = (0..block.count)
                        .map(|_| DecodedRowValues::default())
                        .collect::<Vec<_>>();
                    self.values(&open, &mut values, |_| true, may_refer, Texts::Marked)?;
                    let rows = block.rows().zip(&values);
                    Ok((rows.filter(|(_, values)| wanted(values)))
                        .map(|(row, _)| row)
                        .collect::<Vec<_>>())
                })
                .collect::<Result<Vec<_>>>()?;
            rows.extend(found.into_iter().flatten());
        }
        Ok(rows)
    }

    /// The rows that refer to others by their position, each with one it
    /// names. What the pass learns of each block stays for `standing`.
    fn positions(&self, root_service: Option<&str>) -> Result<Vec<(usize, usize)>> {
        let hasher = ahash::RandomState::new();
        let mut positions = Vec::new();
        let mut blocks = Vec::with_capacity(self.blocks.len());
        let indices = (0..self.blocks.len()).collect::<Vec<_>>();
        for batch in indices.chunks(STANDING_BATCH) {
            self.budget.renew();
            let read = batch.par_iter().map(|index| {
                let open = self.open_block(*index)?;
                let (named, alike) = self.block_references((&open, *index), root_service)?;
                let mut texts = (open.strings.iter())
                    .filter_map(|string| match string {
                        BlockString::Own(text) => Some(hasher.hash_one(text.as_str())),
                        BlockString::Pool(_) => None,
                    })
                    .collect::<Vec<_>>();
                texts.sort_unstable();
                let block = Referring {
                    texts,
                    entries: open.pool_entries().collect(),
                    alike,
                    named: named.iter().map(|(_, named)| *named).collect(),
                };
                Ok((named, block))
            });
            for (named, block) in read.collect::<Result<Vec<_>>>()? {
                positions.extend(named);
                blocks.push(block);
            }
        }
        let root_service = root_service.map(str::to_string);
        let _ = self.referring.set((hasher, root_service, blocks));
        Ok(positions)
    }

    /// Whether the store holds every string of one of the sets in `required`:
    /// a string counts where the structure, a block or a pool entry holds it.
    /// Each frame is read by itself.
    pub(crate) fn holds_any(&self, required: &[Vec<String>]) -> Result<bool> {
        let needles = (required.iter().flatten())
            .map(String::as_str)
            .collect::<AHashSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let found = |holds: &(dyn Fn(&str) -> bool + Sync)| {
            needles
                .iter()
                .map(|needle| holds(needle))
                .collect::<Vec<_>>()
        };
        let frames = std::iter::once(self.structure)
            .chain(self.blocks.iter().map(|block| block.frame))
            .collect::<Vec<_>>();
        let in_frames = (frames.par_iter()).map(|frame| {
            let content = self.content(*frame)?;
            Ok(found(&|needle| {
                memmem::find(&content, needle.as_bytes()).is_some()
            }))
        });
        let in_pool = (0..self.pool.len()).into_par_iter().map(|index| {
            let texts = self.pool_texts(index)?;
            Ok(found(&|needle| {
                texts.iter().any(|text| text.contains(needle))
            }))
        });
        let held = (in_frames.chain(in_pool)).try_reduce(
            || vec![false; needles.len()],
            |mut held: Vec<bool>, found| {
                (held.iter_mut().zip(found)).for_each(|(held, found)| *held |= found);
                Ok::<_, anyhow::Error>(held)
            },
        )?;
        let held = (needles.iter().zip(held))
            .filter_map(|(needle, held)| held.then_some(*needle))
            .collect::<AHashSet<_>>();
        Ok(required
            .iter()
            .any(|set| set.iter().all(|needle| held.contains(needle.as_str()))))
    }

    /// The place of the pool entry of hash `hash`.
    fn entry_of(&self, hash: &[u8; 16]) -> Result<usize> {
        (self.hashes.binary_search(hash).ok()).context("A pool entry the store keeps is missing")
    }

    /// Whether each block of this store is, byte for byte, the block `other`
    /// holds there, and its rows are the same instances in both, under one
    /// name and parent and with the same values, the instances they name
    /// included. The structures of the two say so where they are the same
    /// bytes too: an index and an id then name one instance in both.
    pub(crate) fn blocks_held_by(&self, other: &BlockStore<'_>) -> Result<Vec<bool>> {
        self.blocks_beside(other, true)
    }

    /// `blocks_held_by`, or where not `by_name` whether the rows have the same
    /// digests in both: those tell a reference by an id or a path as it is
    /// written, whatever it names. Where each instance stands at its row in
    /// both then, only the values are said to be the same.
    pub(crate) fn blocks_beside(&self, other: &BlockStore<'_>, by_name: bool) -> Result<Vec<bool>> {
        let framed = (self.blocks.iter().enumerate())
            .map(|(index, mine)| {
                other.blocks.get(index).is_some_and(|theirs| {
                    mine.rows() == theirs.rows()
                        && self.holds_frame(mine.frame, (other, theirs.frame))
                })
            })
            .collect::<Vec<_>>();
        if self.holds_structure_of(other) || !framed.contains(&true) {
            return Ok(framed);
        }
        let (mine, theirs) = rayon::join(|| self.held_structure(), || other.held_structure());
        let (mine, theirs) = (mine?, theirs?);
        let same_id = |row: usize| {
            (mine.instances.get(row).zip(theirs.instances.get(row)))
                .is_some_and(|(mine, theirs)| mine.settings_id == theirs.settings_id)
        };
        let same = |row: usize| {
            let (mine, theirs) = (&mine.instances[row], &theirs.instances[row]);
            same_id(row)
                && mine.name == theirs.name
                && mine.class_name == theirs.class_name
                && mine.parent_index == theirs.parent_index
                && mine.parent_index.is_none_or(same_id)
        };
        let in_place = !by_name && (0..self.rows).into_par_iter().all(same_id);
        let root = mine.instances.iter().find(|row| row.parent_index.is_none());
        let root = root.map(|root| root.name.as_str());
        (framed.into_par_iter().enumerate())
            .map(|(index, framed)| {
                if !framed || in_place {
                    return Ok(framed);
                }
                if !self.blocks[index].rows().all(same) {
                    return Ok(false);
                }
                let open = self.open_block(index)?;
                let (named, alike) = self.block_references((&open, index), root)?;
                Ok((alike || !by_name) && named.iter().all(|(_, row)| same_id(*row)))
            })
            .collect()
    }

    /// The blocks that are not, byte for byte, one of `other` with the values
    /// of the same instances.
    fn blocks_beyond(&self, other: &BlockStore<'_>) -> Result<Vec<usize>> {
        let mut held = AHashMap::<[u8; 16], Vec<&Block>>::new();
        for block in &other.blocks {
            held.entry(block.frame.digest).or_default().push(block);
        }
        let trees = if self.holds_structure_of(other) {
            None
        } else {
            let (mine, theirs) = rayon::join(|| self.held_structure(), || other.held_structure());
            Some((mine?, theirs?))
        };
        let same_rows = |mine: &Block, theirs: &Block| {
            let Some((tree, other)) = &trees else {
                return mine.rows() == theirs.rows();
            };
            let rows = tree.instances.get(mine.rows());
            let rows = rows.zip(other.instances.get(theirs.rows()));
            rows.is_some_and(|(mine, theirs)| {
                let ids = theirs.iter().map(|row| &row.settings_id);
                mine.iter().map(|row| &row.settings_id).eq(ids)
            })
        };
        let is_held = |mine: &Block| {
            let theirs = held.get(&mine.frame.digest);
            theirs.into_iter().flatten().any(|theirs| {
                self.holds_frame(mine.frame, (other, theirs.frame)) && same_rows(mine, theirs)
            })
        };
        let blocks = self.blocks.par_iter().enumerate();
        Ok(blocks
            .filter(|(_, block)| !is_held(block))
            .map(|(index, _)| index)
            .collect())
    }

    /// Whether the two hold the same instances: the same structure frame.
    /// The digest of its instances without their values.
    pub(crate) fn tree(&self) -> [u8; 16] {
        self.structure.digest
    }

    /// The stored value of the property `name` of each of `rows`, in rising
    /// order.
    pub(crate) fn property_of(&self, rows: &[usize], name: &str) -> Result<Vec<Option<Value>>> {
        let mut given = Vec::with_capacity(rows.len());
        let named = |held: &str| held == name;
        self.read(rows, STANDING_BATCH, named, |_, mut values| {
            given.push(values.properties.remove(name));
            Ok(true)
        })?;
        Ok(given)
    }

    pub(crate) fn holds_structure_of(&self, other: &BlockStore<'_>) -> bool {
        self.holds_frame(self.structure, (other, other.structure))
    }

    fn holds_frame(&self, mine: Frame, (other, theirs): (&BlockStore<'_>, Frame)) -> bool {
        mine.digest == theirs.digest
            && self.bytes[mine.at..mine.at + mine.len]
                == other.bytes[theirs.at..theirs.at + theirs.len]
    }

    /// `property_edit::row_digests`, or `whole_row_digests` where `whole`
    /// says so, of this store: each block decoded whole, digested and given
    /// back without its values. A block `shared` takes is one another store
    /// holds too (`blocks_held_by`), digested beside that store alone: each
    /// of its rows has the digest of the block and its place there, which is
    /// the same in both and no other row's, and none of them is given as
    /// naming an instance. `structure` is the instances of this store without
    /// their values, where they were read before.
    pub(crate) fn row_digests(
        &self,
        whole: bool,
        shared: &[bool],
        structure: Option<Vec<SettingsBytecodeInstance>>,
        plan: impl FnOnce(&[SettingsBytecodeInstance]) -> Option<(Option<usize>, Option<Moved>)>,
    ) -> Result<Option<StoreRows>> {
        self.row_digests_inner(whole, false, shared, structure, plan)
    }

    fn row_digests_inner(
        &self,
        whole: bool,
        keep_structure: bool,
        shared: &[bool],
        structure: Option<Vec<SettingsBytecodeInstance>>,
        plan: impl FnOnce(&[SettingsBytecodeInstance]) -> Option<(Option<usize>, Option<Moved>)>,
    ) -> Result<Option<StoreRows>> {
        let instances = match structure {
            Some(instances) if instances.len() == self.rows => instances,
            _ => self.structure()?.instances,
        };
        let Some((kept, moved)) = plan(&instances) else {
            return Ok(None);
        };
        self.row_digests_of_instances_inner(instances, whole, keep_structure, shared, kept, moved)
            .map(Some)
    }

    pub(crate) fn extract_unique_ids_and_root_camera(
        &self,
        instances: &mut [SettingsBytecodeInstance],
    ) -> Result<Vec<Option<Box<str>>>> {
        let blocks = (0..self.blocks.len())
            .into_par_iter()
            .map(|index| self.block_unique_ids(index, instances))
            .collect::<Result<Vec<_>>>()?;
        let mut all_uids = Vec::with_capacity(self.rows);
        for (uids, cams) in blocks {
            all_uids.extend(uids);
            for (row, cam) in cams {
                instances[row]
                    .properties
                    .insert("CurrentCamera".into(), cam);
            }
        }
        Ok(all_uids)
    }

    /// The UniqueId of each row of the block at `index`, and the viewport
    /// camera a root of `instances` there names.
    fn block_unique_ids(
        &self,
        index: usize,
        instances: &[SettingsBytecodeInstance],
    ) -> Result<BlockUniqueIds> {
        use super::captured::UNIQUE_ID;

        let block = &self.blocks[index];
        let open = self.open_block(index)?;
        let mut uids: Vec<Option<Box<str>>> = vec![None; block.count];
        let mut root_cameras: Vec<(usize, Value)> = Vec::new();
        let has_root = instances[block.rows()]
            .iter()
            .any(|inst| inst.parent_index.is_none());
        if has_root {
            let mut values = (0..block.count)
                .map(|_| DecodedRowValues::default())
                .collect::<Vec<_>>();
            self.values(
                &open,
                &mut values,
                |local| instances[block.first + local].parent_index.is_none(),
                |name, _| name == "CurrentCamera",
                Texts::Resolved(&|_| true),
            )?;
            for (local, mut row_vals) in values.into_iter().enumerate() {
                if let Some(cam) = row_vals.properties.remove("CurrentCamera") {
                    root_cameras.push((block.first + local, cam));
                }
            }
        }
        let Some((str_opts, prop_names)) = build_block_string_meta(&open) else {
            return self.extract_block_unique_ids_fallback(index, &open, root_cameras);
        };
        let (specs, _, _) = parse_block_group_specs(&open, &prop_names, &self.budget)?;
        for (name, kind, value_count, body) in specs {
            if name != UNIQUE_ID {
                continue;
            }
            if kind != 8 {
                return self.extract_block_unique_ids_fallback(index, &open, root_cameras);
            }
            let mut grp = BytecodeReader::new(body);
            let mut prev_row = 0_usize;
            for position in 0..value_count {
                let local = next_group_instance(
                    prev_row,
                    grp.read_len("property instance index")?,
                    position,
                )?;
                prev_row = local;
                anyhow::ensure!(
                    local < block.count,
                    "A value block gives a value to a row it does not hold"
                );
                let Some((k0, v0_id, k1, v1_id)) =
                    read_two_string_object_header(&mut grp, &str_opts)
                else {
                    return self.extract_block_unique_ids_fallback(index, &open, root_cameras);
                };
                let Some(uid) = extract_two_field_unique_id(&str_opts, k0, v0_id, k1, v1_id) else {
                    return self.extract_block_unique_ids_fallback(index, &open, root_cameras);
                };
                let trimmed = uid.trim();
                if !trimmed.is_empty() && !trimmed.chars().all(|c| c == '0') {
                    uids[local] = Some(trimmed.into());
                }
            }
            grp.finish()?;
        }
        Ok((uids, root_cameras))
    }

    /// This store with the ids `other` gives its instances, where every
    /// instance of either is the one at its place in the other and its id,
    /// its UniqueId or its name under its parent alone says so. `None` where
    /// it is not, or where a value of this store holds an id it would take.
    pub(crate) fn with_ids_of(&self, other: &BlockStore<'_>) -> Result<Option<Vec<u8>>> {
        let ranges =
            |store: &BlockStore<'_>| store.blocks.iter().map(Block::rows).collect::<Vec<_>>();
        if !self.of_this_writer() || !other.of_this_writer() || ranges(self) != ranges(other) {
            return Ok(None);
        }
        let (mine, theirs) = rayon::join(|| self.held_structure(), || other.held_structure());
        let (mine, theirs) = (mine?, theirs?);
        let (mine, theirs) = (&mine.instances, &theirs.instances);
        let in_place = (mine.par_iter().zip(theirs)).all(|(mine, theirs)| {
            mine.parent_index == theirs.parent_index
                && mine.name == theirs.name
                && mine.class_name == theirs.class_name
        });
        if !in_place {
            return Ok(None);
        }
        let shared = |index: usize| {
            self.holds_frame(self.blocks[index].frame, (other, other.blocks[index].frame))
        };
        let unique_ids = (0..self.blocks.len())
            .into_par_iter()
            .map(|index| {
                let theirs = other.block_unique_ids(index, theirs)?;
                let same = shared(index) || self.block_unique_ids(index, mine)? == theirs;
                Ok(same.then_some(theirs.0))
            })
            .collect::<Result<Option<Vec<_>>>>()?;
        let Some(unique_ids) = unique_ids else {
            return Ok(None);
        };
        let unique_ids = unique_ids.into_iter().flatten().collect::<Vec<_>>();
        let (told_alone, ids) = rayon::join(
            || {
                let (mut ids, mut named) = (AHashSet::with_capacity(self.rows), AHashSet::new());
                (unique_ids.iter().zip(theirs)).all(|(id, row)| match id {
                    Some(id) => ids.insert(&**id),
                    None => named.insert((row.parent_index, &*row.name, &*row.class_name)),
                })
            },
            || (theirs.iter().map(|row| row.settings_id.as_str())).collect::<AHashSet<_>>(),
        );
        let told_alone = told_alone
            && (mine.par_iter().zip(theirs)).all(|(mine, theirs)| {
                mine.settings_id == theirs.settings_id || !ids.contains(mine.settings_id.as_str())
            });
        let holds_id = |index: usize| {
            let open = self.open_block(index)?;
            Ok(open.strings.iter().any(|string| match string {
                BlockString::Own(text) => ids.contains(text.as_str()),
                BlockString::Pool(_) => false,
            }))
        };
        if !told_alone
            || ids.iter().any(|id| id.len() >= POOL_MIN_BYTES)
            || (0..self.blocks.len())
                .into_par_iter()
                .filter(|index| !shared(*index))
                .map(holds_id)
                .collect::<Result<Vec<_>>>()?
                .contains(&true)
        {
            return Ok(None);
        }
        let entries = (self.hashes.iter().zip(&self.counts).zip(&self.alone))
            .map(|((hash, count), alone)| (*hash, *count, *alone))
            .collect::<Vec<_>>();
        let pool = (self.pool.par_iter())
            .map(|pool| self.raw(pool.frame))
            .collect::<Result<Vec<_>>>()?;
        let blocks = (self.blocks.par_iter())
            .map(|block| Ok((block.count, self.raw(block.frame)?)))
            .collect::<Result<Vec<_>>>()?;
        assemble(other.raw(other.structure)?, &entries, &pool, &blocks).map(Some)
    }

    fn extract_block_unique_ids_fallback(
        &self,
        index: usize,
        open: &OpenBlock,
        root_cameras: Vec<(usize, Value)>,
    ) -> Result<BlockUniqueIds> {
        use super::captured::UNIQUE_ID;

        let mut values = (0..self.blocks[index].count)
            .map(|_| DecodedRowValues::default())
            .collect::<Vec<_>>();
        self.values(
            open,
            &mut values,
            |_| true,
            |name, _| name == UNIQUE_ID,
            Texts::Resolved(&|_| true),
        )?;
        let uids = values
            .into_iter()
            .map(|vals| {
                vals.properties
                    .get(UNIQUE_ID)
                    .and_then(|v| {
                        v.as_object()
                            .filter(|o| o.get("_type").and_then(Value::as_str) == Some("UniqueId"))
                            .and_then(|o| o.get("value").and_then(Value::as_str))
                    })
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.chars().all(|c| c == '0'))
                    .map(Box::<str>::from)
            })
            .collect();
        Ok((uids, root_cameras))
    }

    pub(crate) fn row_digests_of_instances_with_structure(
        &self,
        instances: Vec<SettingsBytecodeInstance>,
        whole: bool,
        kept: Option<usize>,
        moved: Option<Moved>,
    ) -> Result<StoreRows> {
        self.row_digests_of_instances_inner(instances, whole, true, &[], kept, moved)
    }

    fn row_digests_of_instances_inner(
        &self,
        mut instances: Vec<SettingsBytecodeInstance>,
        whole: bool,
        keep_structure: bool,
        shared: &[bool],
        kept: Option<usize>,
        moved: Option<Moved>,
    ) -> Result<StoreRows> {
        use super::captured::{UNIQUE_ID, value_digest};
        let kept = kept.filter(|kept| *kept < instances.len());
        // The rows of a shared block are not read, and neither is a pool
        // frame they alone name: a damaged one fails here as it fails their
        // read.
        if shared.contains(&true) {
            (self.pool.par_iter()).try_for_each(|pool| self.frame_bytes(pool.frame).map(drop))?;
        }
        let database = rbx_reflection_database::get().ok();
        let blocks = crate::app::profile::span("store blocks digested");
        let digested = self
            .split(&mut instances)
            .into_par_iter()
            .zip(&self.blocks)
            .enumerate()
            .map(|(index, (rows, block))| {
                let shared_block =
                    whole && kept.is_none() && moved.is_none() && shared.get(index) == Some(&true);
                let open = self.open_block(index)?;
                let pool_entries = if keep_structure {
                    open.pool_entries().collect::<Vec<_>>()
                } else {
                    Vec::new()
                };
                if shared_block {
                    self.values(
                        &open,
                        rows,
                        |_| true,
                        |name, _| name == UNIQUE_ID,
                        Texts::Marked,
                    )?;
                    let block_rows = (0_u64..)
                        .zip(rows)
                        .map(|(place, instance)| {
                            (
                                digest(&[&block.frame.digest, &place.to_le_bytes()]),
                                (instance.properties.get(UNIQUE_ID)).map_or([0; 16], value_digest),
                                [0u8; 16],
                                None,
                            )
                        })
                        .collect();
                    return Ok((block_rows, pool_entries));
                }
                let (streamed, given) = self.digest_block_streaming(
                    &open,
                    block,
                    rows,
                    DigestBlockOpts {
                        budget: &self.budget.drawing(),
                        whole,
                        unique_ids_alone: false,
                        kept,
                        moved: moved.as_ref(),
                        database,
                    },
                )?;
                for (row, name, value) in given.properties {
                    rows[row].properties.insert(name, value);
                }
                if let Some((row, attributes)) = given.attributes {
                    rows[row].attributes = attributes;
                }
                Ok((streamed, pool_entries))
            })
            .collect::<Result<Vec<_>>>()?;
        drop(blocks);
        let mut digests = Vec::with_capacity(self.rows);
        let mut unique_ids = Vec::with_capacity(self.rows);
        let mut engine_digests = if whole {
            Vec::new()
        } else {
            Vec::with_capacity(self.rows)
        };
        let mut named = Vec::new();
        let mut block_pool_entries = if keep_structure {
            Vec::with_capacity(self.blocks.len())
        } else {
            Vec::new()
        };
        for (block_rows, pool_entries) in digested {
            if keep_structure {
                block_pool_entries.push(pool_entries);
            }
            for (sum, unique_id, engine, row) in block_rows {
                digests.push(sum);
                unique_ids.push(unique_id);
                if !whole {
                    engine_digests.push(engine);
                }
                named.extend(row);
            }
        }
        let kept = kept.map(|kept| {
            let mut instance = instances[kept].clone();
            if !whole && let Some(moved) = &moved {
                moved.parent_in_state(&mut instance);
            }
            if keep_structure && !whole {
                instances[kept].properties.clear();
                instances[kept].attributes.clear();
            }
            instance
        });
        let (ids, instances, retained_structure) = if whole {
            (Vec::new(), instances, None)
        } else if keep_structure {
            let ids = if instances.len() >= SETTINGS_BINARY_PARALLEL_MIN_INSTANCES {
                instances
                    .par_iter()
                    .map(|instance| instance.settings_id.clone())
                    .collect()
            } else {
                instances
                    .iter()
                    .map(|instance| instance.settings_id.clone())
                    .collect()
            };
            (ids, Vec::new(), Some(instances))
        } else {
            let ids = instances.into_iter().map(|instance| instance.settings_id);
            (ids.collect(), Vec::new(), None)
        };
        Ok(StoreRows {
            digests,
            unique_ids,
            engine_digests,
            kept,
            ids,
            structure: retained_structure,
            block_pool_entries,
            moved,
            instances,
            named,
        })
    }

    /// What `row_digests` gives whole of each row of the block at `index` of
    /// this store, which holds `instances`, or of its UniqueId alone.
    pub(crate) fn block_digests(
        &self,
        index: usize,
        instances: &[SettingsBytecodeInstance],
        moved: Option<&Moved>,
        unique_ids_alone: bool,
    ) -> Result<Vec<StreamedRowDigest>> {
        let block = &self.blocks[index];
        let opts = DigestBlockOpts {
            budget: &self.budget.drawing(),
            whole: true,
            unique_ids_alone,
            kept: None,
            moved,
            database: None,
        };
        let (open, rows) = (self.open_block(index)?, &instances[block.rows()]);
        let (digests, _) = self.digest_block_streaming(&open, block, rows, opts)?;
        Ok(digests)
    }

    fn digest_block_streaming(
        &self,
        open: &OpenBlock,
        block: &Block,
        rows: &[SettingsBytecodeInstance],
        opts: DigestBlockOpts<'_>,
    ) -> Result<(Vec<StreamedRowDigest>, GivenValues)> {
        use super::captured::{
            EMPTY_ATTRIBUTES_DIGEST, RowHasher, StrOrHash, UNIQUE_ID, row_digest_header,
        };

        let eager_pool: std::cell::OnceCell<PoolRead> = std::cell::OnceCell::new();
        let whole_pool = opts.whole && !opts.unique_ids_alone;
        let prop_pool_read = self.load_digest_prop_pool(open, whole_pool, &eager_pool)?;

        let mut str_items: Vec<StrOrHash<'_>> = Vec::with_capacity(open.strings.len());
        let mut table_bytes = 0_usize;
        for string in &open.strings {
            match string {
                BlockString::Own(text) => {
                    table_bytes = table_bytes.saturating_add(text.len());
                    str_items.push(StrOrHash::Text(text.as_str()));
                }
                BlockString::Pool(entry) => {
                    table_bytes = table_bytes.saturating_add(16);
                    str_items.push(StrOrHash::Hash(self.hashes[*entry]));
                }
            }
        }
        let mut prop_names: Vec<&str> = Vec::with_capacity(open.properties.len());
        for &id in &open.properties {
            let text = match &open.strings[id] {
                BlockString::Own(text) => text.as_str(),
                BlockString::Pool(entry) => {
                    let pool = eager_pool
                        .get()
                        .or(prop_pool_read.as_ref())
                        .expect("pool loaded for pooled property name");
                    self.entry(pool, *entry)?
                }
            };
            table_bytes = table_bytes.saturating_add(text.len());
            prop_names.push(text);
        }
        opts.budget.take(table_bytes)?;

        let (specs, mut attr_groups, mut prop_order) =
            parse_block_group_specs(open, &prop_names, opts.budget)?;
        if opts.unique_ids_alone {
            attr_groups.clear();
            prop_order.retain(|group| specs[*group].0 == UNIQUE_ID);
        }
        let count = rows.len();
        let mut hashers: Vec<RowHasher> = Vec::with_capacity(count);
        for instance in rows {
            let parent = match opts.moved {
                Some(m) => m.parent_index_in_state(instance.parent_index),
                None => instance.parent_index,
            };
            hashers.push(row_digest_header(
                &instance.name,
                &instance.class_name,
                parent,
            ));
        }

        let mut state = StreamDigestState {
            unique_ids: vec![[0u8; 16]; count],
            attr_digests: vec![*EMPTY_ATTRIBUTES_DIGEST; count],
            engine_hashers: if opts.whole {
                Vec::new()
            } else {
                (0..count).map(|_| None).collect()
            },
            named_flags: if opts.whole {
                vec![false; count]
            } else {
                Vec::new()
            },
            multi_slot: Vec::new(),
            string_digests: vec![None; str_items.len()],
            enum_digests: vec![None; str_items.len()],
            pair_obj_digests: AHashMap::new(),
            given: GivenValues::default(),
            hashers,
        };

        let resolved_str_refs: std::cell::OnceCell<Vec<&str>> = std::cell::OnceCell::new();
        let get_resolved_refs = || -> Result<&[&str]> {
            if let Some(refs) = resolved_str_refs.get() {
                return Ok(refs.as_slice());
            }
            let pool = match eager_pool.get() {
                Some(p) => p,
                None => {
                    let loaded = self.pool_read(open.pool_entries())?;
                    let _ = eager_pool.set(loaded);
                    eager_pool.get().unwrap()
                }
            };
            let refs: Vec<&str> = open
                .strings
                .iter()
                .map(|s| match s {
                    BlockString::Own(t) => Ok(t.as_str()),
                    BlockString::Pool(entry) => self.entry(pool, *entry),
                })
                .collect::<Result<Vec<_>>>()?;
            let _ = resolved_str_refs.set(refs);
            Ok(resolved_str_refs.get().unwrap().as_slice())
        };
        let kept_local = opts
            .kept
            .and_then(|k| k.checked_sub(block.first).filter(|&l| l < count));

        if !attr_groups.is_empty() {
            self.digest_attr_groups(
                (open, &specs, &attr_groups),
                rows,
                &mut state,
                (opts, kept_local),
                &get_resolved_refs,
            )?;
        }

        let mut run_start = 0_usize;
        while run_start < prop_order.len() {
            let name = specs[prop_order[run_start]].0;
            let mut run_end = run_start + 1;
            while run_end < prop_order.len() && specs[prop_order[run_end]].0 == name {
                run_end += 1;
            }
            let multi = run_end - run_start > 1;
            if multi && state.multi_slot.len() != count {
                state.multi_slot.resize(count, None);
            }
            let is_unique_id = name == UNIQUE_ID;

            for &group_idx in &prop_order[run_start..run_end] {
                self.digest_property_group(
                    specs[group_idx],
                    rows,
                    &str_items,
                    &mut state,
                    (opts, kept_local, multi, is_unique_id),
                    &get_resolved_refs,
                )?;
            }

            if multi {
                for (row, instance) in rows.iter().enumerate() {
                    if let Some(val_digest) = state.multi_slot[row].take() {
                        record_row_property_digest(
                            &mut state,
                            row,
                            &instance.class_name,
                            name,
                            is_unique_id,
                            val_digest,
                            opts,
                        );
                    }
                }
            }
            run_start = run_end;
        }

        for (row, _, value) in &mut state.given.properties {
            if kept_local == Some(*row) {
                crate::settings::held::resolve_all(value);
            }
        }

        let mut digests = Vec::with_capacity(count);
        for row in 0..count {
            let mut h = std::mem::replace(&mut state.hashers[row], RowHasher::new());
            h.update(&[0]);
            h.update(&state.attr_digests[row]);
            let engine = if opts.whole {
                [0; 16]
            } else {
                state.engine_hashers[row]
                    .take()
                    .map_or([0; 16], RowHasher::finish)
            };
            let named_row = (opts.whole && state.named_flags[row]).then_some(block.first + row);
            digests.push((h.finish(), state.unique_ids[row], engine, named_row));
        }
        Ok((digests, state.given))
    }

    fn load_digest_prop_pool(
        &self,
        open: &OpenBlock,
        whole: bool,
        eager_pool: &std::cell::OnceCell<PoolRead>,
    ) -> Result<Option<PoolRead>> {
        if whole {
            let _ = eager_pool.set(self.pool_read(open.pool_entries())?);
            return Ok(None);
        }
        let prop_pool: Vec<usize> = open
            .properties
            .iter()
            .filter_map(|&id| match open.strings[id] {
                BlockString::Pool(entry) => Some(entry),
                BlockString::Own(_) => None,
            })
            .collect();
        if prop_pool.is_empty() {
            Ok(None)
        } else {
            Ok(Some(self.pool_read(prop_pool)?))
        }
    }

    fn digest_attr_groups<'b>(
        &self,
        (open, specs, attr_groups): (&OpenBlock, &[BlockGroupSpec<'_>], &[usize]),
        rows: &[SettingsBytecodeInstance],
        state: &mut StreamDigestState,
        (opts, kept_local): (DigestBlockOpts<'_>, Option<usize>),
        get_resolved_refs: &dyn Fn() -> Result<&'b [&'b str]>,
    ) -> Result<()> {
        use super::captured::attributes_digest;

        let count = rows.len();
        let mut full_needed = opts.whole || kept_local.is_some();
        if !full_needed {
            let marked_table: Vec<Cow<'_, str>> = open
                .strings
                .iter()
                .map(|s| match s {
                    BlockString::Own(t) => Cow::Borrowed(t.as_str()),
                    BlockString::Pool(entry) => Cow::Owned(marker(&self.hashes[*entry])),
                })
                .collect();
            let marked_refs: Vec<&str> = marked_table.iter().map(Cow::as_ref).collect();
            let scope = ValueScope::from_borrowed(&marked_refs, self.rows, opts.budget, None);
            'marked: for &group_idx in attr_groups {
                let (name, kind, value_count, body) = specs[group_idx];
                opts.budget.property_group(value_count, name, kind)?;
                let mut reader = BytecodeReader::new(body);
                let _ = decode_cframe_group_header(kind, &mut reader)?;
                let mut prev_row = 0_usize;
                for position in 0..value_count {
                    let row = next_group_instance(
                        prev_row,
                        reader.read_len("property instance index")?,
                        position,
                    )?;
                    prev_row = row;
                    anyhow::ensure!(
                        row < count,
                        "A value block gives a value to a row it does not hold"
                    );
                    let attributes = decode_attributes_payload(&mut reader, scope)?;
                    if attributes.values().any(holds_marker)
                        || attributes.keys().any(|k| marked(k).is_some())
                    {
                        full_needed = true;
                        break 'marked;
                    }
                    state.attr_digests[row] =
                        match opts.moved.and_then(|m| m.values_in_state(&attributes)) {
                            Some(placed) => attributes_digest(&placed),
                            None => attributes_digest(&attributes),
                        };
                }
                reader.finish()?;
            }
        }
        if !full_needed {
            return Ok(());
        }
        let str_refs = get_resolved_refs()?;
        let scope = ValueScope::from_borrowed(str_refs, self.rows, opts.budget, None);
        for &group_idx in attr_groups {
            let (name, kind, value_count, body) = specs[group_idx];
            opts.budget.property_group(value_count, name, kind)?;
            let mut reader = BytecodeReader::new(body);
            let _ = decode_cframe_group_header(kind, &mut reader)?;
            let mut prev_row = 0_usize;
            for position in 0..value_count {
                let row = next_group_instance(
                    prev_row,
                    reader.read_len("property instance index")?,
                    position,
                )?;
                prev_row = row;
                anyhow::ensure!(
                    row < count,
                    "A value block gives a value to a row it does not hold"
                );
                let attributes = decode_attributes_payload(&mut reader, scope)?;
                if opts.whole && attributes.values().any(names_an_instance_by_id) {
                    state.named_flags[row] = true;
                }
                state.attr_digests[row] =
                    match opts.moved.and_then(|m| m.values_in_state(&attributes)) {
                        Some(placed) => attributes_digest(&placed),
                        None => attributes_digest(&attributes),
                    };
                if kept_local == Some(row) {
                    state.given.attributes = Some((row, attributes));
                }
            }
            reader.finish()?;
        }
        Ok(())
    }

    fn digest_property_group<'b>(
        &self,
        (name, kind, value_count, body): BlockGroupSpec<'_>,
        rows: &[SettingsBytecodeInstance],
        str_items: &[super::captured::StrOrHash<'_>],
        state: &mut StreamDigestState,
        (opts, kept_local, multi, is_unique_id): (DigestBlockOpts<'_>, Option<usize>, bool, bool),
        get_resolved_refs: &dyn Fn() -> Result<&'b [&'b str]>,
    ) -> Result<()> {
        use super::captured::value_digest;

        let count = rows.len();
        opts.budget.property_group(value_count, name, kind)?;
        let mut reader = BytecodeReader::new(body);
        let cframe = decode_cframe_group_header(kind, &mut reader)?;
        let mut prev_row = 0_usize;
        let mut prev_ref = 0_usize;
        let mut charged = 0_usize;

        for position in 0..value_count {
            let row = next_group_instance(
                prev_row,
                reader.read_len("property instance index")?,
                position,
            )?;
            prev_row = row;
            anyhow::ensure!(
                row < count,
                "A value block gives a value to a row it does not hold"
            );
            let keep_value =
                kept_local == Some(row) || opts.whole && is_unique_id && !opts.unique_ids_alone;
            let val_digest = if keep_value {
                let str_refs = get_resolved_refs()?;
                let scope = ValueScope::from_borrowed(str_refs, self.rows, opts.budget, None);
                let entry = decode_property_group_entry(
                    &mut reader,
                    name,
                    kind,
                    row,
                    scope,
                    &cframe,
                    &mut prev_ref,
                )?;
                let DecodedGroupEntry::Property(_, value) = entry else {
                    unreachable!("non-Attributes group decoded as Attributes");
                };
                if opts.whole && names_an_instance_by_id(&value) {
                    state.named_flags[row] = true;
                }
                let d = match opts.moved.and_then(|m| m.value_in_state(&value)) {
                    Some(placed) => value_digest(&placed),
                    None => value_digest(&value),
                };
                state.given.properties.push((row, name.to_string(), value));
                d
            } else {
                self.digest_wire_value_fast(
                    &mut reader,
                    (kind, row, &cframe, &mut prev_ref),
                    str_items,
                    state,
                    (&mut charged, opts),
                    get_resolved_refs,
                )?
            };

            if multi {
                state.multi_slot[row] = Some(val_digest);
            } else {
                record_row_property_digest(
                    state,
                    row,
                    &rows[row].class_name,
                    name,
                    is_unique_id,
                    val_digest,
                    opts,
                );
            }
        }
        opts.budget.take(charged)?;
        reader.finish()?;
        Ok(())
    }

    fn digest_wire_value_fast<'b>(
        &self,
        reader: &mut BytecodeReader<'_>,
        (kind, row, cframe, prev_ref): (u8, usize, &CFrameGroupDecoder, &mut usize),
        str_items: &[super::captured::StrOrHash<'_>],
        state: &mut StreamDigestState,
        (charged, opts): (&mut usize, DigestBlockOpts<'_>),
        get_resolved_refs: &dyn Fn() -> Result<&'b [&'b str]>,
    ) -> Result<[u8; 16]> {
        use super::captured::{
            BOOL_FALSE_DIGEST, BOOL_TRUE_DIGEST, NULL_VALUE_DIGEST, StrOrHash,
            digest_cframe_f64_value, digest_enum_value, digest_f64_value,
            digest_fixed_floats_value, digest_i64_value, digest_long_string_hash,
            digest_ref_one_based, digest_string_value, digest_two_string_object_with_hashes,
            digest_u64_value,
        };

        match kind {
            0 => Ok(*NULL_VALUE_DIGEST),
            1 => Ok(*BOOL_FALSE_DIGEST),
            2 => Ok(*BOOL_TRUE_DIGEST),
            3 => Ok(digest_i64_value(unzigzag_i64(reader.read_var_u64()?))),
            4 => Ok(digest_u64_value(reader.read_var_u64()?)),
            5 => Ok(digest_f64_value(read_f64(reader)?)),
            20 => Ok(digest_f64_value(f64::from(read_f32(reader)?))),
            6 => {
                let id = reader.read_len("value string id")?;
                let item = *str_items
                    .get(id)
                    .with_context(|| format!("Invalid value string id {id}"))?;
                Ok(match item {
                    StrOrHash::Text(text) => {
                        *charged = charged.saturating_add(text.len());
                        *state.string_digests[id].get_or_insert_with(|| digest_string_value(text))
                    }
                    StrOrHash::Hash(hash) => {
                        *charged = charged.saturating_add(16);
                        *state.string_digests[id]
                            .get_or_insert_with(|| digest_long_string_hash(&hash))
                    }
                })
            }
            19 => {
                let id = reader.read_len("enum item string id")?;
                let item = *str_items
                    .get(id)
                    .with_context(|| format!("Invalid enum item string id {id}"))?;
                Ok(match item {
                    StrOrHash::Text(text) => {
                        *charged = charged.saturating_add(text.len());
                        *state.enum_digests[id].get_or_insert_with(|| digest_enum_value(text))
                    }
                    StrOrHash::Hash(hash) => {
                        *charged = charged.saturating_add(16);
                        *state.enum_digests[id].get_or_insert_with(|| {
                            digest_two_string_object_with_hashes(
                                "_type",
                                StrOrHash::Text("EnumItem"),
                                "name",
                                StrOrHash::Hash(hash),
                            )
                        })
                    }
                })
            }
            11 | 13 => Ok(digest_fixed_floats_value(
                kind,
                &[read_f32(reader)?, read_f32(reader)?],
            )),
            12 | 15 => Ok(digest_fixed_floats_value(
                kind,
                &[read_f32(reader)?, read_f32(reader)?, read_f32(reader)?],
            )),
            14 | 18 => Ok(digest_fixed_floats_value(
                kind,
                &[
                    read_f32(reader)?,
                    read_f32(reader)?,
                    read_f32(reader)?,
                    read_f32(reader)?,
                ],
            )),
            16 => match cframe {
                CFrameGroupDecoder::Inline => {
                    let mut c = [0.0_f32; 12];
                    for slot in &mut c {
                        *slot = read_f32(reader)?;
                    }
                    Ok(digest_fixed_floats_value(16, &c))
                }
                CFrameGroupDecoder::RotationTable(rotations) => {
                    let pos = [read_f32(reader)?, read_f32(reader)?, read_f32(reader)?];
                    let rot_idx = reader.read_len("CFrame rotation index")?;
                    let rot = rotations
                        .get(rot_idx)
                        .with_context(|| format!("Invalid CFrame rotation index {rot_idx}"))?;
                    Ok(digest_cframe_f64_value(pos, rot))
                }
            },
            17 => {
                let target = decode_resolved_ref_target(reader, self.rows, prev_ref)?;
                let one_based = match opts.moved {
                    Some(m) => m.in_state(target).map_or(0, |idx| idx as u64 + 1),
                    None => target as u64 + 1,
                };
                Ok(digest_ref_one_based(one_based))
            }
            7 => {
                let save_pos = reader.position();
                if let Some(d) = try_digest_string_array_wire(reader, str_items, charged) {
                    return Ok(d);
                }
                reader.set_position(save_pos);
                self.digest_fallback_wire_value(reader, 7, row, state, opts, get_resolved_refs)
            }
            8 => {
                let save_pos = reader.position();
                if let Some(d) = try_digest_two_string_object_wire(
                    reader,
                    str_items,
                    opts.whole,
                    charged,
                    &mut state.pair_obj_digests,
                ) {
                    return Ok(d);
                }
                reader.set_position(save_pos);
                self.digest_fallback_wire_value(reader, 8, row, state, opts, get_resolved_refs)
            }
            _ => self.digest_fallback_wire_value(reader, kind, row, state, opts, get_resolved_refs),
        }
    }

    fn digest_fallback_wire_value<'b>(
        &self,
        reader: &mut BytecodeReader<'_>,
        kind: u8,
        row: usize,
        state: &mut StreamDigestState,
        opts: DigestBlockOpts<'_>,
        get_resolved_refs: &dyn Fn() -> Result<&'b [&'b str]>,
    ) -> Result<[u8; 16]> {
        use super::captured::value_digest;
        let str_refs = get_resolved_refs()?;
        let scope = ValueScope::from_borrowed(str_refs, self.rows, opts.budget, None);
        let value = decode_raw_value_payload(reader, kind, scope, 0)?;
        if opts.whole && names_an_instance_by_id(&value) {
            state.named_flags[row] = true;
        }
        Ok(match opts.moved.and_then(|m| m.value_in_state(&value)) {
            Some(placed) => value_digest(&placed),
            None => value_digest(&value),
        })
    }

    /// `rows` in rising order and each once, every one a row of the store.
    fn chosen(&self, rows: &[usize]) -> Result<Vec<usize>> {
        let mut rows = rows.to_vec();
        rows.sort_unstable();
        rows.dedup();
        if let Some(row) = rows.last().filter(|row| **row >= self.rows) {
            bail!("The store has no instance {row}");
        }
        Ok(rows)
    }

    fn block_of(&self, row: usize) -> usize {
        self.blocks.partition_point(|block| block.rows().end <= row)
    }

    /// `rows`, every row of the store, as the rows of each block.
    fn split<'r, T>(&self, mut rows: &'r mut [T]) -> Vec<&'r mut [T]> {
        self.blocks
            .iter()
            .map(|block| {
                let (part, rest) = std::mem::take(&mut rows).split_at_mut(block.count);
                rows = rest;
                part
            })
            .collect()
    }

    /// The bytes of a frame, which match their digest.
    fn frame_bytes(&self, frame: Frame) -> Result<&[u8]> {
        let bytes = &self.bytes[frame.at..frame.at + frame.len];
        anyhow::ensure!(
            digest(&[bytes]) == frame.digest,
            "A frame of the block store does not match its digest"
        );
        Ok(bytes)
    }

    /// A frame of this file as it stands, to be written again.
    fn raw(&self, frame: Frame) -> Result<Section<'_>> {
        Ok(Section {
            decoded: frame.decoded,
            digest: frame.digest,
            bytes: Cow::Borrowed(self.frame_bytes(frame)?),
        })
    }

    /// Verifies `frame` once and returns its raw compressed bytes if its decoded content
    /// equals `expected`, reusing `codec`'s zstd decompressor.
    fn matches_content_with(
        &self,
        frame: Frame,
        expected: &[u8],
        codec: &mut FrameCodec,
    ) -> Result<Option<&[u8]>> {
        let bytes = self.frame_bytes(frame)?;
        anyhow::ensure!(
            zstd::zstd_safe::find_frame_compressed_size(bytes) == Ok(bytes.len()),
            "A frame of the block store is not one zstd frame"
        );
        anyhow::ensure!(
            bytes[..4] == ZSTD_MAGIC && bytes[4] & 4 != 0,
            "A frame of the block store carries no checksum of its content"
        );
        anyhow::ensure!(
            matches!(
                zstd::zstd_safe::get_frame_content_size(bytes),
                Ok(Some(size)) if size == frame.decoded as u64
            ),
            "A frame of the block store does not state the length its head gives"
        );
        #[cfg(test)]
        DECOMPRESSED.fetch_add(frame.decoded, Ordering::Relaxed);
        self.budget.take(frame.decoded)?;
        let most = FRAME_READ_START.max(bytes.len().saturating_mul(FRAME_READ_RATIO));
        let content = if frame.decoded <= most {
            codec.decompress_exact(bytes, frame.decoded)?
        } else {
            let mut content = Vec::new();
            content.reserve_exact(most);
            zstd::stream::read::Decoder::with_buffer(bytes).and_then(|decoder| {
                let mut decoder = decoder.take(frame.decoded as u64 + 1);
                decoder.read_to_end(&mut content).map(drop)
            })?;
            content
        };
        #[cfg(test)]
        self.reserved
            .fetch_max(content.capacity(), Ordering::Relaxed);
        anyhow::ensure!(
            content.len() == frame.decoded,
            "A frame of the block store holds {} bytes, not the {} its head gives",
            content.len(),
            frame.decoded
        );
        Ok((content == expected).then_some(bytes))
    }

    /// What a frame holds, charged to the store's budget. A frame that does
    /// not state the length its head gives is refused before any of it is
    /// read; see `FRAME_READ_START` for what its read reserves.
    fn content(&self, frame: Frame) -> Result<Vec<u8>> {
        let bytes = self.frame_bytes(frame)?;
        anyhow::ensure!(
            zstd::zstd_safe::find_frame_compressed_size(bytes) == Ok(bytes.len()),
            "A frame of the block store is not one zstd frame"
        );
        anyhow::ensure!(
            bytes[..4] == ZSTD_MAGIC && bytes[4] & 4 != 0,
            "A frame of the block store carries no checksum of its content"
        );
        anyhow::ensure!(
            matches!(
                zstd::zstd_safe::get_frame_content_size(bytes),
                Ok(Some(size)) if size == frame.decoded as u64
            ),
            "A frame of the block store does not state the length its head gives"
        );
        #[cfg(test)]
        DECOMPRESSED.fetch_add(frame.decoded, Ordering::Relaxed);
        self.budget.take(frame.decoded)?;
        let most = FRAME_READ_START.max(bytes.len().saturating_mul(FRAME_READ_RATIO));
        let mut content = Vec::new();
        let read = if frame.decoded <= most {
            zstd::bulk::decompress(bytes, frame.decoded).map(|read| content = read)
        } else {
            content.reserve_exact(most);
            zstd::stream::read::Decoder::with_buffer(bytes).and_then(|decoder| {
                let mut decoder = decoder.take(frame.decoded as u64 + 1);
                decoder.read_to_end(&mut content).map(drop)
            })
        };
        #[cfg(test)]
        self.reserved
            .fetch_max(content.capacity(), Ordering::Relaxed);
        read?;
        anyhow::ensure!(
            content.len() == frame.decoded,
            "A frame of the block store holds {} bytes, not the {} its head gives",
            content.len(),
            frame.decoded
        );
        Ok(content)
    }

    /// The frames that hold the pool entries `entries`, each read at most once
    /// for this reader.
    fn pool_read(&self, entries: impl IntoIterator<Item = usize>) -> Result<PoolRead> {
        let mut needed = vec![false; self.pool.len()];
        for entry in entries {
            needed[self.frame_of(entry)] = true;
        }
        needed
            .into_par_iter()
            .enumerate()
            .map(|(index, needed)| needed.then(|| self.pool_frame(index)).transpose())
            .collect()
    }

    fn frame_of(&self, entry: usize) -> usize {
        self.slots[entry].0
    }

    fn entry<'p>(&self, read: &'p PoolRead, entry: usize) -> Result<&'p str> {
        let (frame, place) = self.slots[entry];
        read.get(frame)
            .and_then(Option::as_ref)
            .and_then(|texts| texts.get(place))
            .map(String::as_str)
            .with_context(|| format!("Pool entry {entry} was not read"))
    }

    /// The entries of pool frame `index`, read once for this reader.
    fn pool_frame(&self, index: usize) -> Result<Arc<Vec<String>>> {
        let mut read = self.read_pool[index].lock_recover();
        if let Some(texts) = &*read {
            return Ok(Arc::clone(texts));
        }
        let texts = Arc::new(self.pool_texts(index)?);
        *read = Some(Arc::clone(&texts));
        Ok(texts)
    }

    /// The entries of pool frame `index`, read from the file.
    fn pool_texts(&self, index: usize) -> Result<Vec<String>> {
        let frame = &self.pool[index];
        let content = self.content(frame.frame)?;
        let mut reader = BytecodeReader::new(&content);
        let mut texts = Vec::with_capacity(reader.capacity(frame.entries.len(), 1));
        for _ in 0..frame.entries.len() {
            let first = reader.read_len("pool entry")?;
            let tag = if first < 2 {
                let tag = reader.read_len("packed pool entry")?;
                anyhow::ensure!(
                    self.bytes[SETTINGS_BINARY_MAGIC.len()] >= 13 + first as u8 && tag & 1 == 1,
                    "Invalid packed pool entry"
                );
                tag
            } else {
                first
            };
            let (len, binary) = (tag >> 1, tag & 1 == 1);
            let text = if first < 2 {
                self.budget.take(len)?;
                BASE64.encode(if first == 0 {
                    unpack_hull(&mut reader, len)?
                } else {
                    hulls::unpack(&mut reader, len)?
                })
            } else if binary {
                BASE64.encode(reader.read_bytes(len)?)
            } else {
                String::from_utf8(reader.read_bytes(len)?.to_vec())
                    .context("Invalid UTF-8 pool entry")?
            };
            anyhow::ensure!(
                text.len() >= POOL_MIN_BYTES,
                "A pool entry is shorter than the pool holds"
            );
            texts.push(text);
        }
        reader.finish()?;
        let hashes = frame.entries.iter().map(|entry| &self.hashes[*entry]);
        anyhow::ensure!(
            (texts.iter().zip(hashes)).all(|(text, hash)| digest(&[text.as_bytes()]) == *hash),
            "A pool entry of the block store does not match its hash"
        );
        Ok(texts)
    }

    fn open_blocks(&self, blocks: Range<usize>) -> Result<Vec<OpenBlock>> {
        blocks
            .into_par_iter()
            .map(|index| self.open_block(index))
            .collect()
    }

    fn open_block(&self, index: usize) -> Result<OpenBlock> {
        let content = self.content(self.blocks[index].frame)?;
        let mut reader = BytecodeReader::new(&content);
        let (count, mut strings) = reader.read_table("string count", 1, &self.budget)?;
        for _ in 0..count {
            let tag = reader.read_len("string")?;
            let (index, pooled) = (tag >> 1, tag & 1 == 1);
            if pooled {
                anyhow::ensure!(index == 0, "Invalid pooled string tag {tag}");
                let hash = read_digest(&mut reader)?;
                let entry = (self.hashes.binary_search(&hash).ok())
                    .context("A value block names a pool entry the pool lacks")?;
                strings.push(BlockString::Pool(entry));
                continue;
            }
            anyhow::ensure!(
                index < POOL_MIN_BYTES,
                "A value block holds a string the pool should hold"
            );
            let text = reader.read_bytes(index)?.to_vec();
            strings.push(BlockString::Own(
                String::from_utf8(text).context("Invalid UTF-8 settings string")?,
            ));
        }
        let (count, mut properties) = reader.read_table("property count", 1, &self.budget)?;
        for _ in 0..count {
            let id = reader.read_len("property string id")?;
            anyhow::ensure!(id < strings.len(), "Invalid property string id {id}");
            properties.push(id);
        }
        let rest = reader.position();
        Ok(OpenBlock {
            content,
            strings,
            properties,
            rest,
        })
    }

    /// The name and kind of each property group of an opened block, each
    /// pair once, as the v11 groups name them; a name the pool holds is read
    /// from it. The names are copied on the budget.
    fn group_heads(&self, open: &OpenBlock) -> Result<Vec<(String, u8)>> {
        let pooled = open
            .properties
            .iter()
            .filter_map(|id| match open.strings[*id] {
                BlockString::Pool(entry) => Some(entry),
                BlockString::Own(_) => None,
            });
        let read = self.pool_read(pooled)?;
        let names = (open.properties.iter())
            .map(|id| match &open.strings[*id] {
                BlockString::Own(text) => Ok(text.as_str()),
                BlockString::Pool(entry) => self.entry(&read, *entry),
            })
            .collect::<Result<Vec<_>>>()?;
        let copied = names.iter().map(|name| name.len());
        self.budget.take(copied.fold(0, usize::saturating_add))?;
        let names = names.into_iter().map(str::to_string).collect::<Vec<_>>();
        let mut reader = BytecodeReader::new(&open.content[open.rest..]);
        let groups = read_settings_property_groups(&mut reader, &names, &self.budget)?;
        let heads = (groups.into_iter())
            .map(|(name, kind, ..)| (name.as_str(), kind))
            .collect::<AHashSet<_>>();
        let copied = heads.iter().map(|(name, _)| name.len());
        self.budget.take(copied.fold(0, usize::saturating_add))?;
        Ok((heads.into_iter())
            .map(|(name, kind)| (name.to_string(), kind))
            .collect())
    }

    /// The values of every row of block `index`, of the rows `keep` takes:
    /// the block is read before its rows are made.
    fn block_values(
        &self,
        index: usize,
        keep: impl Fn(usize) -> bool + Sync,
        texts: Texts<'_>,
    ) -> Result<Vec<DecodedRowValues>> {
        let open = self.open_block(index)?;
        let mut values = (0..self.blocks[index].count)
            .map(|_| DecodedRowValues::default())
            .collect::<Vec<_>>();
        self.block_into(&open, &mut values, keep, texts)?;
        Ok(values)
    }

    /// Gives `rows`, the rows of an opened block in order, the values the
    /// block holds for the rows `keep` takes, with `texts` for the pool
    /// entries they name.
    fn block_into<T: DecodedPropertyTarget>(
        &self,
        open: &OpenBlock,
        rows: &mut [T],
        keep: impl Fn(usize) -> bool + Sync,
        texts: Texts<'_>,
    ) -> Result<()> {
        self.values(open, rows, keep, |_, _| true, texts)
    }

    /// The references of block `index`, opened as `open`: each row that names
    /// another by position with the row it names, and whether no reference
    /// names an instance of the store of the root `root_service` by an id or
    /// a path. A write finds such an instance again in the store as the edit
    /// leaves it (`references_alike`): a namesake removed, renamed or moved
    /// ahead of one changes what a path with ordinals names.
    fn block_references(
        &self,
        (open, index): (&OpenBlock, usize),
        root_service: Option<&str>,
    ) -> Result<(Vec<(usize, usize)>, bool)> {
        let block = &self.blocks[index];
        let budget = self.budget.not_holding();
        let texts = (open.strings.iter())
            .map(|string| match string {
                BlockString::Own(text) => Cow::Borrowed(text.as_str()),
                BlockString::Pool(entry) => Cow::Owned(marker(&self.hashes[*entry])),
            })
            .collect::<Vec<_>>();
        let texts = texts.iter().map(Cow::as_ref).collect::<Vec<_>>();
        let copied = open.properties.iter().map(|id| texts[*id].len());
        budget.take(copied.fold(0, usize::saturating_add))?;
        let names = (open.properties.iter())
            .map(|id| texts[*id].to_string())
            .collect::<Vec<_>>();
        let scope = ValueScope::from_borrowed(&texts, self.rows, &budget, None);
        let mut reader = BytecodeReader::new(&open.content[open.rest..]);
        let groups = read_settings_property_groups(&mut reader, &names, &self.budget)?;
        reader.finish()?;
        let (mut named, mut alike) = (Vec::new(), true);
        for (name, kind, count, body) in groups {
            if !may_refer(name, kind) || kind != 17 && !group_refers(body, kind, count, scope)? {
                continue;
            }
            let mut held = |named: &mut Vec<_>, row: usize, value: &Value| {
                alike = alike && references_alike(value, root_service);
                let rows = positions_named(std::iter::once(value)).into_iter();
                named.extend(rows.map(|named| (block.first + row, named)));
            };
            match decode_property_group_raw(body, name, kind, count, block.count, scope)? {
                DecodedRawGroup::Properties(_, values) => {
                    for (row, value) in values {
                        match value {
                            RawBlockValue::RefIndex(at) => named.push((block.first + row, at)),
                            RawBlockValue::Json(value) => held(&mut named, row, &value),
                            _ => {}
                        }
                    }
                }
                DecodedRawGroup::Attributes(rows) => {
                    for (row, attributes) in rows {
                        let values = attributes.values();
                        values.for_each(|value| held(&mut named, row, value));
                    }
                }
            }
        }
        Ok((named, alike))
    }

    pub(crate) fn rows_of_block(&self, index: usize) -> Range<usize> {
        self.blocks[index].rows()
    }

    pub(crate) fn block_count(&self) -> usize {
        self.blocks.len()
    }

    pub(crate) fn visit_block_raw<R>(
        &self,
        index: usize,
        visit: impl FnOnce(
            usize,
            &[Vec<(&str, RawBlockValue<'_>)>],
            &[Option<Map<String, Value>>],
        ) -> Result<R>,
    ) -> Result<R> {
        let block = &self.blocks[index];
        let open = self.open_block(index)?;
        let read = self.pool_read(open.pool_entries())?;
        let table = open
            .strings
            .iter()
            .map(|string| match string {
                BlockString::Own(text) => Ok(text.as_str()),
                BlockString::Pool(entry) => self.entry(&read, *entry),
            })
            .collect::<Result<Vec<_>>>()?;
        let property_names = open.properties.iter().map(|id| table[*id]);
        self.budget.take(
            table
                .iter()
                .copied()
                .chain(property_names)
                .map(str::len)
                .fold(0, usize::saturating_add),
        )?;
        let properties = open
            .properties
            .iter()
            .map(|id| table[*id].to_string())
            .collect::<Vec<_>>();
        let mut reader = BytecodeReader::new(&open.content[open.rest..]);
        let specs = read_settings_property_groups(&mut reader, &properties, &self.budget)?;
        reader.finish()?;
        let budget = self.budget.drawing();
        let scope = ValueScope::from_borrowed(&table, self.rows, &budget, None);
        let mut row_props: Vec<Vec<(&str, RawBlockValue<'_>)>> =
            (0..block.count).map(|_| Vec::new()).collect();
        let mut row_attrs: Vec<Option<Map<String, Value>>> =
            (0..block.count).map(|_| None).collect();
        let mut seen_names = AHashSet::with_capacity(specs.len());
        let mut has_dup = false;
        for &(name, ..) in &specs {
            if !seen_names.insert(name.as_str()) {
                has_dup = true;
                break;
            }
        }
        for &(name, kind, count, body) in &specs {
            let prop_name = name.as_str();
            match decode_property_group_raw(body, prop_name, kind, count, block.count, scope)? {
                DecodedRawGroup::Properties(name, entries) => {
                    if has_dup {
                        for (row, value) in entries {
                            if let Some(existing) =
                                row_props[row].iter_mut().find(|(k, _)| *k == name)
                            {
                                existing.1 = value;
                            } else {
                                row_props[row].push((name, value));
                            }
                        }
                    } else {
                        for (row, value) in entries {
                            row_props[row].push((name, value));
                        }
                    }
                }
                DecodedRawGroup::Attributes(entries) => {
                    for (row, attrs) in entries {
                        row_attrs[row] = Some(attrs);
                    }
                }
            }
        }
        visit(block.first, &row_props, &row_attrs)
    }

    pub(crate) fn renew_budget(&self) {
        self.budget.renew();
    }

    /// Gives `rows`, the rows of one block in order, the values the block
    /// holds for the rows `keep` takes of the property groups `groups` takes
    /// by name and kind, with `texts` for the pool entries they name; a
    /// property name is always its own text. The table and the property
    /// names are copied on the budget, as v11 copies its property names,
    /// before any copy is made.
    fn values<T: DecodedPropertyTarget>(
        &self,
        open: &OpenBlock,
        rows: &mut [T],
        keep: impl Fn(usize) -> bool + Sync,
        groups: impl Fn(&str, u8) -> bool + Sync,
        texts: Texts<'_>,
    ) -> Result<()> {
        let all = matches!(texts, Texts::All);
        let named = open.properties.iter().copied().collect::<AHashSet<_>>();
        let pooled = |id: usize, string: &BlockString| match string {
            BlockString::Pool(entry) if all || named.contains(&id) => Some(*entry),
            _ => None,
        };
        let read = self.pool_read(
            (open.strings.iter().enumerate()).filter_map(|(id, string)| pooled(id, string)),
        )?;
        let table = (open.strings.iter().enumerate())
            .map(|(id, string)| match (string, pooled(id, string)) {
                (BlockString::Own(text), _) => Ok(Cow::Borrowed(text.as_str())),
                (_, Some(entry)) => self.entry(&read, entry).map(Cow::Borrowed),
                (BlockString::Pool(entry), None) => Ok(Cow::Owned(marker(&self.hashes[*entry]))),
            })
            .collect::<Result<Vec<_>>>()?;
        let property_names = open.properties.iter().map(|id| &table[*id]);
        self.budget.take(
            (table.iter().chain(property_names))
                .map(|text| text.len())
                .fold(0, usize::saturating_add),
        )?;
        let string_refs = table.iter().map(Cow::as_ref).collect::<Vec<_>>();
        let properties = (open.properties.iter())
            .map(|id| string_refs[*id].to_string())
            .collect::<Vec<_>>();
        let mut reader = BytecodeReader::new(&open.content[open.rest..]);
        let specs = read_settings_property_groups(&mut reader, &properties, &self.budget)?;
        reader.finish()?;
        let specs = specs
            .into_iter()
            .filter(|(name, kind, ..)| groups(name, *kind))
            .collect::<Vec<_>>();
        // A marker is no payload: a store that holds payloads holds them once
        // the markers of the rows read have their texts. The decode charges
        // the store's own budget as it goes, so blocks read in parallel
        // together take no more than it holds.
        let marked_budget = (!all).then(|| self.budget.not_holding());
        let budget = marked_budget.as_ref().unwrap_or(&self.budget);
        let held_ids = budget.holds_payloads.then(|| {
            (0..string_refs.len())
                .map(|_| std::sync::atomic::AtomicU64::new(u64::MAX))
                .collect::<Vec<_>>()
        });
        let scope = ValueScope::from_borrowed(&string_refs, self.rows, budget, held_ids.as_deref());
        let held = rows.len();
        let groups = specs
            .par_iter()
            .map(|&(name, kind, count, body)| {
                decode_property_group_body_filtered(
                    body,
                    name,
                    kind,
                    count,
                    scope,
                    Some(held),
                    &keep,
                )
            })
            .collect::<Result<Vec<_>>>()?;
        apply_decoded_property_groups_in_range(rows, 0, &specs, groups, 256);
        if all {
            return Ok(());
        }
        // A key stands where its text orders its object, so it is never a
        // marker.
        let text = |hash: [u8; 16], key: bool| -> Result<Option<String>> {
            if !key && !matches!(texts, Texts::Resolved(real) if real(&hash)) {
                return Ok(None);
            }
            self.pool_text(&hash).map(Some)
        };
        let has_pool = open.pool_entries().next().is_some();
        if has_pool || self.budget.holds_payloads {
            let resolve_shared =
                has_pool && matches!(texts, Texts::Resolved(_)) && self.budget.holds_payloads;
            let shared_handles: Mutex<AHashMap<[u8; 16], Value>> = Mutex::new(AHashMap::new());
            (rows.par_iter_mut().enumerate())
                .filter(|(row, _)| keep(*row))
                .try_for_each(|(_, row)| {
                    let (properties, attributes) = row.maps();
                    if has_pool {
                        if resolve_shared {
                            for value in properties.values_mut() {
                                if let Some(obj) = value.as_object()
                                    && obj.len() == 2
                                    && obj.get("_type").and_then(Value::as_str)
                                        == Some("SharedString")
                                    && let Some(b64) = obj.get("base64").and_then(Value::as_str)
                                    && let Some(hash) = marked(b64)
                                    && matches!(texts, Texts::Resolved(real) if real(&hash))
                                {
                                    let cached = shared_handles.lock_recover().get(&hash).cloned();
                                    let handle = match cached {
                                        Some(h) => h,
                                        None => {
                                            let real = self.pool_text(&hash)?;
                                            let h = self.budget.property(json!({
                                                "_type": "SharedString",
                                                "base64": real,
                                            }));
                                            shared_handles.lock_recover().insert(hash, h.clone());
                                            h
                                        }
                                    };
                                    *value = handle;
                                    continue;
                                }
                                unmark_value(value, &text)?;
                            }
                        } else {
                            unmark(properties, &text)?;
                        }
                        unmark(attributes, &text)?;
                    }
                    if self.budget.holds_payloads {
                        for value in properties.values_mut() {
                            if let Some(obj) = value.as_object()
                                && obj.len() == 2
                                && !crate::settings::held::is_handle(obj)
                                && obj.get("_type").and_then(Value::as_str) == Some("SharedString")
                            {
                                *value = self.budget.property(std::mem::take(value));
                            }
                        }
                    }
                    Ok::<_, anyhow::Error>(())
                })?;
        }
        Ok(())
    }

    /// The text of the pool entry of hash `hash`, copied on the budget.
    fn pool_text(&self, hash: &[u8; 16]) -> Result<String> {
        let (frame, place) = self.slots[self.entry_of(hash)?];
        let text = self.pool_frame(frame)?[place].clone();
        self.budget.take(text.len())?;
        Ok(text)
    }

    /// Gives `each`, in rising order, each row at `rows` with its values of
    /// the properties `names` takes, as the whole decode gives them, until
    /// `each` gives false. The blocks of those rows are decoded `at_once` at
    /// a time with a marker for each pool entry, and a row's markers take
    /// their texts as the row is given. A call is a pass on a budget of its
    /// own, as a whole decode is.
    pub(super) fn read(
        &self,
        rows: &[usize],
        at_once: usize,
        names: impl Fn(&str) -> bool + Sync,
        mut each: impl FnMut(usize, DecodedRowValues) -> Result<bool>,
    ) -> Result<()> {
        self.budget.renew();
        let rows = self.chosen(rows)?;
        let blocks = rows
            .chunk_by(|left, right| self.block_of(*left) == self.block_of(*right))
            .collect::<Vec<_>>();
        let text = |hash: [u8; 16], _| self.pool_text(&hash).map(Some);
        for few in blocks.chunks(at_once) {
            let read = few
                .par_iter()
                .map(|rows| {
                    let index = self.block_of(rows[0]);
                    let first = self.blocks[index].first;
                    let open = self.open_block(index)?;
                    let mut values = (0..self.blocks[index].count)
                        .map(|_| DecodedRowValues::default())
                        .collect::<Vec<_>>();
                    let keep = |row: usize| rows.binary_search(&(first + row)).is_ok();
                    let named = |name: &str, _| names(name);
                    self.values(&open, &mut values, keep, named, Texts::Marked)?;
                    Ok((first, values))
                })
                .collect::<Result<Vec<_>>>()?;
            for ((first, mut values), rows) in read.into_iter().zip(few) {
                for row in *rows {
                    let mut given = std::mem::take(&mut values[row - first]);
                    unmark(&mut given.properties, &text)?;
                    unmark(&mut given.attributes, &text)?;
                    if !each(*row, given)? {
                        return Ok(());
                    }
                }
            }
        }
        Ok(())
    }
}

/// Gives each marker among the keys and texts of `map` the text `text` gives
/// it, told whether it is a key, where it gives one.
fn unmark(
    map: &mut Map<String, Value>,
    text: &impl Fn([u8; 16], bool) -> Result<Option<String>>,
) -> Result<()> {
    for value in map.values_mut() {
        unmark_value(value, text)?;
    }
    if map.keys().any(|key| marked(key).is_some()) {
        for (key, value) in std::mem::take(map) {
            let key = match marked(&key) {
                Some(hash) => text(hash, true)?.unwrap_or(key),
                None => key,
            };
            map.insert(key, value);
        }
    }
    Ok(())
}

fn unmark_value(
    value: &mut Value,
    text: &impl Fn([u8; 16], bool) -> Result<Option<String>>,
) -> Result<()> {
    match value {
        value if !holds_marker(value) => {}
        Value::String(held) => {
            if let Some(hash) = marked(held)
                && let Some(real) = text(hash, false)?
            {
                *held = real;
            }
        }
        Value::Array(items) => {
            for item in items {
                unmark_value(item, text)?;
            }
        }
        Value::Object(map) => unmark(map, text)?,
        _ => {}
    }
    Ok(())
}

/// Whether `value` holds, at any depth, a text that stands for a pool entry
/// (`Texts::Marked`).
pub(crate) fn holds_marker(value: &Value) -> bool {
    match value {
        Value::String(text) => marked(text).is_some(),
        Value::Array(items) => items.iter().any(holds_marker),
        Value::Object(map) => {
            (map.iter()).any(|(key, value)| marked(key).is_some() || holds_marker(value))
        }
        _ => false,
    }
}

impl Block {
    fn rows(&self) -> Range<usize> {
        self.first..self.first + self.count
    }
}

impl OpenBlock {
    fn pool_entries(&self) -> impl Iterator<Item = usize> + '_ {
        self.strings.iter().filter_map(|string| match string {
            BlockString::Pool(index) => Some(*index),
            BlockString::Own(_) => None,
        })
    }
}

/// `decode_if_contains_any_string_set` of a v12 file. A string counts where
/// the structure, a block or a pool entry a block names holds it.
pub(crate) fn decode_if_contains(
    bytes: &[u8],
    required: &[Vec<String>],
) -> Result<Option<SettingsBytecode>> {
    let store = BlockStore::open(bytes)?;
    let (structure, opened) = rayon::join(
        || store.content(store.structure),
        || store.open_blocks(0..store.blocks.len()),
    );
    let (structure, opened) = (structure?, opened?);
    if !required.is_empty() {
        let named = opened
            .iter()
            .flat_map(OpenBlock::pool_entries)
            .collect::<AHashSet<_>>();
        let read = store.pool_read(named.iter().copied())?;
        let holds = |needle: &str| {
            std::iter::once(&structure)
                .chain(opened.iter().map(|open| &open.content))
                .any(|content| memmem::find(content, needle.as_bytes()).is_some())
                || named.iter().any(|entry| {
                    store
                        .entry(&read, *entry)
                        .is_ok_and(|text| text.contains(needle))
                })
        };
        if !super::holds_any_set(required, holds) {
            return Ok(None);
        }
    }
    store.decode_opened(structure, opened).map(Some)
}

impl BlockStore<'_> {
    /// `text` as the store's values hold it: the pooled string a marker names.
    fn text(&self, text: &str) -> Result<String> {
        match marked(text) {
            Some(hash) => self.pool_text(&hash),
            None => Ok(text.to_string()),
        }
    }

    /// The path a reference names, or none where a segment of it is no text.
    fn reference_path(&self, reference: &Map<String, Value>) -> Result<Option<Vec<String>>> {
        let Some(segments) = reference.get("pathSegments").and_then(Value::as_array) else {
            return Ok(None);
        };
        (segments.iter())
            .map(|segment| segment.as_str().map(|text| self.text(text)).transpose())
            .collect()
    }

    /// What `visit` gathers of each reference the values of each row hold,
    /// read a batch of blocks at a time and only from the property groups
    /// that can hold one: `may_refer`, or `may_refer_out` for the references
    /// that lead by more than a position. A block `wanted` refuses is not
    /// read, and nothing more is once `stop` answers true.
    fn references<T: Send>(
        &self,
        may_refer: fn(&str, u8) -> bool,
        stop: impl Fn() -> bool + Sync,
        wanted: impl Fn(&OpenBlock) -> bool + Sync,
        visit: impl Fn(usize, &Map<String, Value>, &mut Vec<T>) -> Result<()> + Sync,
    ) -> Result<Vec<T>> {
        let every = (0..self.blocks.len()).collect::<Vec<_>>();
        self.references_in(&every, may_refer, stop, wanted, visit)
    }

    /// `references` of `blocks` alone.
    fn references_in<T: Send>(
        &self,
        blocks: &[usize],
        may_refer: fn(&str, u8) -> bool,
        stop: impl Fn() -> bool + Sync,
        wanted: impl Fn(&OpenBlock) -> bool + Sync,
        visit: impl Fn(usize, &Map<String, Value>, &mut Vec<T>) -> Result<()> + Sync,
    ) -> Result<Vec<T>> {
        let mut gathered = Vec::new();
        for batch in blocks.chunks(STANDING_BATCH) {
            if stop() {
                break;
            }
            self.budget.renew();
            let found = batch
                .par_iter()
                .map(|&index| -> Result<Vec<T>> {
                    let mut found = Vec::new();
                    if stop() {
                        return Ok(found);
                    }
                    let open = self.open_block(index)?;
                    if !wanted(&open) {
                        return Ok(found);
                    }
                    let mut values = (0..self.blocks[index].count)
                        .map(|_| DecodedRowValues::default())
                        .collect::<Vec<_>>();
                    self.values(&open, &mut values, |_| true, may_refer, Texts::Marked)?;
                    let mut failed = None;
                    for (row, values) in (self.blocks[index].first..).zip(&values) {
                        for value in values.properties.values().chain(values.attributes.values()) {
                            for_each_reference(value, &mut |reference| {
                                if failed.is_none() && !stop() {
                                    failed = visit(row, reference, &mut found).err();
                                }
                            });
                        }
                    }
                    failed.map_or(Ok(found), Err)
                })
                .collect::<Result<Vec<_>>>()?;
            gathered.extend(found.into_iter().flatten());
        }
        Ok(gathered)
    }
}

/// Whether any reference in a v12 block store has `pathSegments` matching
/// `matches`, scanning only blocks whose string table contains every exact
/// string of at least one set in `required` and decoding only property groups
/// that can hold a path reference.
pub(crate) fn has_reference_path_matching(
    bytes: &[u8],
    required: &[Vec<String>],
    matches: impl Fn(&[String]) -> bool + Sync,
) -> Result<bool> {
    let _span = crate::app::profile::span("store reference path scan");
    let store = BlockStore::open(bytes)?;
    let long_hashes: AHashMap<&str, [u8; 16]> = required
        .iter()
        .flatten()
        .filter(|needle| needle.len() >= POOL_MIN_BYTES)
        .map(|needle| (needle.as_str(), digest(&[needle.as_bytes()])))
        .collect();
    let found = std::sync::atomic::AtomicBool::new(false);
    let holds_required = |open: &OpenBlock| {
        if required.is_empty() {
            return true;
        }
        let mut own = AHashSet::with_capacity(open.strings.len());
        let mut pooled = AHashSet::new();
        for string in &open.strings {
            match string {
                BlockString::Own(text) => {
                    own.insert(text.as_str());
                }
                BlockString::Pool(entry) => {
                    pooled.insert(store.hashes[*entry]);
                }
            }
        }
        required.iter().any(|set| {
            set.iter()
                .all(|needle| match long_hashes.get(needle.as_str()) {
                    Some(hash) => pooled.contains(hash),
                    None => own.contains(needle.as_str()),
                })
        })
    };
    store.references(
        may_refer_out,
        || found.load(Ordering::Relaxed),
        holds_required,
        |_, reference, _: &mut Vec<()>| {
            if (store.reference_path(reference)?).is_some_and(|path| matches(&path)) {
                found.store(true, Ordering::Relaxed);
            }
            Ok(())
        },
    )?;
    Ok(found.load(Ordering::Relaxed))
}

pub(crate) struct ExternalRefTarget {
    pub(crate) ids: Vec<String>,
    pub(crate) path_segments: Option<Vec<String>>,
    pub(crate) path_ordinals: Option<Vec<usize>>,
}

/// References in a v12 block store that leave its service and may point into
/// `excluded_service`, streamed a batch of blocks at a time without decoding
/// the whole document.
pub(crate) fn external_reference_targets(
    bytes: &[u8],
    excluded_service: Option<&str>,
) -> Result<(Option<String>, Vec<ExternalRefTarget>)> {
    let store = BlockStore::open(bytes)?;
    let structure = store.structure()?;
    let service = structure
        .instances
        .iter()
        .find(|inst| inst.parent_index.is_none())
        .map(|inst| inst.name.clone());
    let local: AHashSet<&str> = structure
        .instances
        .iter()
        .map(|inst| inst.settings_id.as_str())
        .collect();
    let targets = store.references(
        may_refer_out,
        || false,
        |_| true,
        |_, reference, found| {
            let segments = (store.reference_path(reference)?).filter(|path| !path.is_empty());
            let target = segments.as_ref().map(|path| path[0].as_str());
            if let (Some(target), Some(excluded)) = (target, excluded_service)
                && target != excluded
            {
                return Ok(());
            }
            let leaves_by_path = target.is_some_and(|target| service.as_deref() != Some(target));
            let mut ids = Vec::new();
            for selector in ["settingsId", "instanceId"] {
                if let Some(id) = reference.get(selector).and_then(Value::as_str) {
                    let id = store.text(id)?;
                    if leaves_by_path || !local.contains(id.as_str()) {
                        ids.push(id);
                    }
                }
            }
            if !ids.is_empty() || leaves_by_path {
                let path_ordinals = (reference.get("pathOrdinals"))
                    .and_then(Value::as_array)
                    .and_then(|items| {
                        (items.iter())
                            .map(|item| item.as_u64().map(|value| value as usize))
                            .collect()
                    });
                found.push(ExternalRefTarget {
                    ids,
                    path_segments: segments,
                    path_ordinals,
                });
            }
            Ok(())
        },
    )?;
    Ok((service, targets))
}

/// The rows of a v12 file with a reference `leads` accepts, by the id, the
/// row and the path it names.
pub(crate) fn rows_referring(
    bytes: &[u8],
    leads: impl Fn(Option<&str>, Option<usize>, &[String]) -> bool + Sync,
) -> Result<Vec<usize>> {
    let store = BlockStore::open(bytes)?;
    let mut rows = store.references(
        may_refer,
        || false,
        |_| true,
        |row, reference, found| {
            let id = (["settingsId", "instanceId"].iter())
                .find_map(|selector| reference.get(*selector)?.as_str())
                .map(|id| store.text(id))
                .transpose()?;
            let place = reference.get("instanceIndex");
            let place = place.and_then(super::settings_reference_index);
            let path = store.reference_path(reference)?.unwrap_or_default();
            if leads(id.as_deref(), place, &path) {
                found.push(row);
            }
            Ok(())
        },
    )?;
    rows.dedup();
    Ok(rows)
}

/// The strings a reference out of a store has where it leads to one of some
/// instances: an id of that one, or its service and the name of one of
/// `names` on its path.
pub(crate) struct SoughtStrings<'s> {
    kinds: AHashMap<&'s str, u8>,
    /// The hashes of those as long as a pool entry.
    pooled: AHashMap<[u8; 16], u8>,
}

impl<'s> SoughtStrings<'s> {
    const ID: u8 = 1;
    const SERVICE: u8 = 2;
    const NAME: u8 = 4;

    pub(crate) fn of(
        ids: impl Iterator<Item = &'s str>,
        services: impl Iterator<Item = &'s str>,
        names: impl Iterator<Item = &'s str>,
    ) -> Self {
        let mut kinds = AHashMap::new();
        let sought = (ids.map(|text| (text, Self::ID)))
            .chain(services.map(|text| (text, Self::SERVICE)))
            .chain(names.map(|text| (text, Self::NAME)));
        for (text, kind) in sought {
            *kinds.entry(text).or_default() |= kind;
        }
        let pooled = (kinds.iter())
            .filter(|(text, _)| text.len() >= POOL_MIN_BYTES)
            .map(|(text, kind)| (digest(&[text.as_bytes()]), *kind))
            .collect();
        Self { kinds, pooled }
    }

    fn may_lead(&self, store: &BlockStore, open: &OpenBlock) -> bool {
        let mut held = 0;
        open.strings.iter().any(|string| {
            let kind = match string {
                BlockString::Own(text) => self.kinds.get(text.as_str()),
                BlockString::Pool(entry) => self.pooled.get(&store.hashes[*entry]),
            };
            held |= kind.copied().unwrap_or_default();
            held & Self::ID != 0 || held & Self::SERVICE != 0 && held & Self::NAME != 0
        })
    }
}

/// The rows of a store with a reference by an id or a path that `leads`
/// accepts. Only the strings are read of a block without those `sought`, and
/// nothing of one that is in the store `beside` too, with the values of the
/// same instances: none of its rows is given.
pub(crate) fn rows_led_out(
    bytes: &[u8],
    beside: Option<&[u8]>,
    sought: &SoughtStrings,
    leads: impl Fn(&Map<String, Value>) -> bool + Sync,
) -> Result<Vec<usize>> {
    let store = BlockStore::open(bytes)?;
    let blocks = match beside {
        Some(beside) => store.blocks_beyond(&BlockStore::open(beside)?)?,
        None => (0..store.blocks.len()).collect(),
    };
    let mut rows = store.references_in(
        &blocks,
        may_refer_out,
        || false,
        |open| sought.may_lead(&store, open),
        |row, reference, found| {
            let mut reference = reference.clone();
            unmark(&mut reference, &|hash, _| store.pool_text(&hash).map(Some))?;
            if leads(&reference) {
                found.push(row);
            }
            Ok(())
        },
    )?;
    rows.dedup();
    Ok(rows)
}

pub(crate) const CUT_OFF: &str = "The frames of the block store run past its end";

/// Whether a whole decode refuses the file at `path` where a read of some
/// of its rows may not: a store in blocks with a frame that is not as its
/// head says, or a file that cannot be read. A command that read its store
/// whole before it read rows still decodes such a file whole.
pub(crate) fn damaged(path: &std::path::Path) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return true;
    };
    let intact = || BlockStore::open(bytes.as_slice()).is_ok_and(|store| store.intact());
    is_block_store(&bytes) && !intact()
}

/// The file a whole encode gives of the document a v12 file holds, written
/// from a few blocks at a time and never from the document. `None` for a
/// file another writer wrote or one cut into other blocks than this writer
/// cuts, which is decoded whole.
pub(crate) fn encode_again(bytes: &[u8]) -> Result<Option<Vec<u8>>> {
    encode_again_cut(bytes, BLOCK_ROWS)
}

/// `encode_again` for a whole encode in blocks of `block_rows` rows.
pub(crate) fn encode_again_cut(bytes: &[u8], block_rows: usize) -> Result<Option<Vec<u8>>> {
    let store = BlockStore::open(bytes)?;
    if !store.cut_in(block_rows) {
        return Ok(None);
    }
    let rows = (0..store.rows).map(Some).collect::<Vec<_>>();
    let placed = Placed {
        from: &rows,
        to: &rows,
        held: &vec![false; store.rows],
        cut: None,
    };
    let written = store.rewrite(&store.structure()?, placed, &[], (true, false), None)?;
    Ok(Some(written))
}

/// Rows with the names of some of their properties.
pub(crate) type UnlikeValues = BTreeMap<usize, BTreeSet<String>>;

/// Whether two v12 files hold the same tree: the same structure frame.
pub(crate) fn same_structure_frame(left: &[u8], right: &[u8]) -> bool {
    let (Ok(left), Ok(right)) = (BlockStore::open(left), BlockStore::open(right)) else {
        return false;
    };
    left.holds_structure_of(&right)
}

/// The rows that two v12 files of one tree hold other values in, each with the
/// names of those of its properties; `None` where the trees differ.
pub(crate) fn values_unlike(left: &[u8], right: &[u8]) -> Result<Option<UnlikeValues>> {
    let unlike = |(row, left, right): UnlikeRow| {
        let names = (left.properties.keys().chain(right.properties.keys()))
            .filter(|name| left.properties.get(*name) != right.properties.get(*name))
            .cloned()
            .collect();
        (row, names)
    };
    Ok(rows_unlike(left, right)?.map(|rows| rows.into_iter().map(unlike).collect()))
}

type UnlikeRow = (usize, DecodedRowValues, DecodedRowValues);

/// The rows to read of two stores of one tree to tell what they hold otherwise.
fn rows_apart(left: &BlockStore<'_>, right: &BlockStore<'_>) -> Result<Vec<usize>> {
    let apart = bulk_diff::rows_unlike((left, right), &[])?;
    Ok(apart.into_keys().map(|(row, _)| row).collect())
}

/// The rows that `values_unlike` names, as each of the files has them.
pub(crate) fn rows_unlike(left: &[u8], right: &[u8]) -> Result<Option<Vec<UnlikeRow>>> {
    let (left, right) = (BlockStore::open(left)?, BlockStore::open(right)?);
    if !left.holds_structure_of(&right) {
        return Ok(None);
    }
    let rows = rows_apart(&left, &right)?;
    let (left, right) = rayon::join(|| left.rows(&rows), || right.rows(&rows));
    let unlike = (left?.into_iter().zip(right?))
        .filter(|((_, left), (_, right))| {
            left.properties != right.properties || left.attributes != right.attributes
        })
        .map(|((row, left), (_, right))| (row, left, right));
    Ok(Some(unlike.collect()))
}

/// The instances at `rows` of a v12 file whose `structure` is already read.
pub(crate) fn decode_rows_with_structure(
    bytes: &[u8],
    structure: &[SettingsBytecodeInstance],
    rows: &[usize],
) -> Result<Vec<SettingsBytecodeInstance>> {
    let store = BlockStore::open(bytes)?.holding();
    rows_of(&store, structure, rows)
}

/// `property_edit::decode_rows` of a v12 file: the instances at `rows`, each
/// as the whole decode gives it, and the id of every instance.
pub(crate) fn decode_rows(
    bytes: &[u8],
    rows: &[usize],
) -> Result<(Vec<SettingsBytecodeInstance>, Vec<String>)> {
    let store = BlockStore::open(bytes)?;
    let structure = store.structure()?.instances;
    let instances = rows_of(&store, &structure, rows)?;
    let ids = structure.into_iter().map(|row| row.settings_id);
    Ok((instances, ids.collect()))
}

/// The instances at `rows` of `store`, whose instances without their values
/// are `structure`.
fn rows_of(
    store: &BlockStore<'_>,
    structure: &[SettingsBytecodeInstance],
    rows: &[usize],
) -> Result<Vec<SettingsBytecodeInstance>> {
    let read = store.rows(rows)?;
    let whole = |row: usize, properties, attributes| SettingsBytecodeInstance {
        properties,
        attributes,
        ..structure[row].bare()
    };
    if rows.windows(2).all(|pair| pair[0] < pair[1]) {
        let read = read.into_iter();
        return Ok(read
            .map(|(row, values)| whole(row, values.properties, values.attributes))
            .collect());
    }
    let read = read.into_iter().collect::<AHashMap<_, _>>();
    let rows = rows.iter();
    Ok(rows
        .map(|row| {
            whole(
                *row,
                read[row].properties.clone(),
                read[row].attributes.clone(),
            )
        })
        .collect())
}

/// `decode_rows` of one v12 file a batch of rows at a time: its head, pool cache,
/// and instances are kept across all batches, and each batch runs on a renewed budget.
pub(crate) struct RowBatches<'a> {
    store: BlockStore<'a>,
    structure: Arc<SettingsBytecode>,
}

impl<'a> RowBatches<'a> {
    pub(crate) fn open_holding(bytes: &'a [u8]) -> Result<Self> {
        let store = BlockStore::open(bytes)?.holding();
        let structure = store.held_structure()?;
        Ok(Self { store, structure })
    }

    pub(crate) fn from_opened(
        store: BlockStore<'a>,
        structure: Vec<SettingsBytecodeInstance>,
    ) -> Self {
        let structure = Arc::new(SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: structure,
        });
        Self { store, structure }
    }

    pub(crate) fn structure(&self) -> &[SettingsBytecodeInstance] {
        &self.structure.instances
    }

    pub(crate) fn into_store(self) -> BlockStore<'a> {
        let Self { store, structure } = self;
        if let Ok(structure) = Arc::try_unwrap(structure) {
            crate::settings::equivalence::drop_settings_document(structure);
        }
        store
    }

    /// The id of every instance of the file.
    pub(crate) fn ids(&self) -> Vec<String> {
        (self.structure().par_iter())
            .map(|row| row.settings_id.clone())
            .collect()
    }

    /// The UniqueId of every instance of the file that has one.
    pub(crate) fn unique_ids(&self) -> Result<Vec<Option<Box<str>>>> {
        self.store.budget.renew();
        let blocks = (0..self.store.blocks.len())
            .into_par_iter()
            .map(|index| Ok(self.store.block_unique_ids(index, self.structure())?.0))
            .collect::<Result<Vec<_>>>()?;
        Ok(blocks.into_iter().flatten().collect())
    }

    pub(crate) fn read(&self, rows: &[usize]) -> Result<Vec<SettingsBytecodeInstance>> {
        self.store.budget.renew();
        rows_of(&self.store, self.structure(), rows)
    }

    /// What each of `changed` and the stored row at its place say of each
    /// other, where `encoded` holds the same rows in the same blocks. Both are
    /// read in the property groups that differ between a block and the one at
    /// its place, with those that can hold a reference or go by a name of
    /// another day, each pool entry as its marker. None for a row whose
    /// answer takes more than that: one whose properties change names, or
    /// one where a collision hull, a terrain cache or a pool entry differs.
    pub(super) fn compare_changed(
        &self,
        encoded: &[u8],
        records: &[SettingsBinaryInstance<'_>],
        changed: &[usize],
        root_service: Option<&str>,
    ) -> Result<Vec<super::captured::FastCompareEntry>> {
        use crate::settings::equivalence::CanonicalizeCache;
        let _span = crate::app::profile::span("changed rows fast compare");
        self.store.budget.renew();
        let new = BlockStore::open(encoded)?;
        let mut order = (0..changed.len()).collect::<Vec<_>>();
        order.sort_unstable_by_key(|at| changed[*at]);
        let block_of = |at: &usize| self.store.block_of(changed[*at]);
        let read = order
            .chunk_by(|left, right| block_of(left) == block_of(right))
            .collect::<Vec<_>>()
            .into_par_iter()
            .map_init(CanonicalizeCache::new, |cache, at| {
                self.compare_block(&new, records, (changed, at), root_service, cache)
            })
            .collect::<Result<Vec<_>>>()?;
        let mut out = vec![None; changed.len()];
        for (at, entry) in read.into_iter().flatten() {
            out[at] = entry;
        }
        Ok(out)
    }

    fn compare_block(
        &self,
        new: &BlockStore<'_>,
        records: &[SettingsBinaryInstance<'_>],
        (changed, at): (&[usize], &[usize]),
        root_service: Option<&str>,
        cache: &mut crate::settings::equivalence::CanonicalizeCache<'_>,
    ) -> Result<Vec<(usize, super::captured::FastCompareEntry)>> {
        use crate::rbx::encode::COLLISION_HULL_PROPERTY;
        use crate::settings::held::{resolve, same};
        let index = self.store.block_of(changed[at[0]]);
        let (first, count) = (
            self.store.blocks[index].first,
            self.store.blocks[index].count,
        );
        let (open_stored, open_new) = (self.store.open_block(index)?, new.open_block(index)?);
        let classes =
            (at.iter().map(|at| records[changed[*at]].class_name)).collect::<AHashSet<_>>();
        let names = bulk_diff::block_property_names(&self.store, &open_stored)?;
        let mut references = vec![(false, false); count];
        let mut unscanned = AHashSet::new();
        let mut groups = BytecodeReader::new(&open_stored.content[open_stored.rest..]);
        for (name, kind, values, body) in
            read_settings_property_groups(&mut groups, &names, &self.store.budget)?
        {
            let scanned = match (name.as_str(), kind) {
                ("Attributes", 8) => plain_attributes(values, body)?,
                ("Attributes", _) => false,
                (_, 7 | 8 | 17) => {
                    scan_references(&open_stored, (kind, values, body), &mut references)?
                }
                _ => true,
            };
            if !scanned {
                unscanned.insert(name.as_str());
            }
        }
        let mut columns = bulk_diff::changed_columns(
            (&self.store, &open_stored),
            (new, &open_new),
            None,
            |name, kind| {
                kind == 10
                    || matches!(name, "TextScaled" | "TextWrapped")
                    || unscanned.contains(name)
            },
        )?;
        let new_names = bulk_diff::block_property_names(new, &open_new)?;
        let mut together = AHashSet::new();
        for class in &classes {
            for name in names.iter().chain(&new_names) {
                let (renamed, with) = cache.rewritten(class, name);
                if *renamed || !with.is_empty() {
                    together.insert(name.clone());
                    together.extend(with.iter().cloned());
                }
            }
        }
        if columns.iter().any(|name| together.contains(name)) {
            columns.extend(together);
        }
        let mut mask = vec![false; count];
        for at in at {
            mask[changed[*at] - first] = true;
        }
        let values = |store: &BlockStore<'_>, open: &OpenBlock| {
            let mut values = (0..count)
                .map(|_| DecodedRowValues::default())
                .collect::<Vec<_>>();
            store.values(
                open,
                &mut values,
                |row| mask[row],
                |name, _| columns.contains(name),
                Texts::Marked,
            )?;
            anyhow::Ok(values)
        };
        let (mut stored, mut captured) =
            (values(&self.store, &open_stored)?, values(new, &open_new)?);
        let unread = |values: &Map<String, Value>, other: &Map<String, Value>| {
            values.iter().any(|(name, value)| {
                !other.get(name).is_some_and(|other| same(value, other))
                    && (name == COLLISION_HULL_PROPERTY
                        || name == "PhysicsGrid"
                        || holds_marker(&resolve(value)))
            })
        };
        at.iter()
            .map(|at| {
                let row = changed[*at];
                let give = |values: &mut [DecodedRowValues], bare: SettingsBytecodeInstance| {
                    let values = std::mem::take(&mut values[row - first]);
                    SettingsBytecodeInstance {
                        properties: values.properties,
                        attributes: values.attributes,
                        ..bare
                    }
                };
                let record = &records[row];
                let stored = give(&mut stored, self.structure()[row].bare());
                let captured = give(
                    &mut captured,
                    SettingsBytecodeInstance::new(
                        String::new(),
                        record.name.to_string(),
                        record.class_name.to_string(),
                        record.parent_index,
                    ),
                );
                let (holds_reference, odd) = references[row - first];
                if odd
                    || unread(&stored.properties, &captured.properties)
                    || unread(&captured.properties, &stored.properties)
                    || unread(&stored.attributes, &captured.attributes)
                    || unread(&captured.attributes, &stored.attributes)
                {
                    return Ok((*at, None));
                }
                let (mut pair, compared) =
                    super::captured::compared_pair(&stored, &captured, root_service, cache);
                pair.holds_reference |= holds_reference;
                Ok((*at, compared?.map(|compared| (pair, compared))))
            })
            .collect()
    }

    pub(crate) fn store(&self) -> &BlockStore<'a> {
        &self.store
    }
}

fn read_two_string_object_header<'a>(
    reader: &mut BytecodeReader<'_>,
    str_opts: &[Option<&'a str>],
) -> Option<(&'a str, usize, &'a str, usize)> {
    if reader.read_len("object field count").ok()? != 2 {
        return None;
    }
    let k0_id = reader.read_len("object key string id").ok()?;
    if reader.read_u8().ok()? != 6 {
        return None;
    }
    let v0_id = reader.read_len("value string id").ok()?;
    let k1_id = reader.read_len("object key string id").ok()?;
    if reader.read_u8().ok()? != 6 {
        return None;
    }
    let v1_id = reader.read_len("value string id").ok()?;
    Some((
        (*str_opts.get(k0_id)?)?,
        v0_id,
        (*str_opts.get(k1_id)?)?,
        v1_id,
    ))
}

fn extract_two_field_unique_id<'a>(
    str_opts: &[Option<&'a str>],
    k0: &str,
    v0_id: usize,
    k1: &str,
    v1_id: usize,
) -> Option<&'a str> {
    if k0 == "_type" && str_opts.get(v0_id).copied().flatten() == Some("UniqueId") && k1 == "value"
    {
        str_opts.get(v1_id).copied().flatten()
    } else if k1 == "_type"
        && str_opts.get(v1_id).copied().flatten() == Some("UniqueId")
        && k0 == "value"
    {
        str_opts.get(v0_id).copied().flatten()
    } else {
        None
    }
}

type BlockStringMeta<'a> = (Vec<Option<&'a str>>, Vec<&'a str>);

fn build_block_string_meta(open: &OpenBlock) -> Option<BlockStringMeta<'_>> {
    let str_opts: Vec<Option<&str>> = open
        .strings
        .iter()
        .map(|s| match s {
            BlockString::Own(t) => Some(t.as_str()),
            BlockString::Pool(_) => None,
        })
        .collect();
    let mut prop_names: Vec<&str> = Vec::with_capacity(open.properties.len());
    for &id in &open.properties {
        prop_names.push(str_opts[id]?);
    }
    Some((str_opts, prop_names))
}

/// Whether every attribute of a group of attributes is a boolean, a number
/// or a string, which a store holds as documents write them today.
fn plain_attributes(values: usize, body: &[u8]) -> Result<bool> {
    let mut reader = BytecodeReader::new(body);
    for _ in 0..values {
        reader.read_var_u64()?;
        for _ in 0..reader.read_len("collection length")? {
            reader.read_var_u64()?;
            match reader.read_u8().context("Missing value kind")? {
                1 | 2 => {}
                3 | 4 | 6 => drop(reader.read_var_u64()?),
                5 => drop(reader.read_bytes(8)?),
                _ => return Ok(false),
            }
        }
    }
    Ok(true)
}

/// Marks each row a group of arrays, objects or references by position gives
/// a value: whether the value holds a reference, and whether it holds one in
/// a form that only its decoded value tells how a store writes today. False
/// where the group holds a value this reading cannot follow.
fn scan_references(
    open: &OpenBlock,
    (kind, values, body): (u8, usize, &[u8]),
    rows: &mut [(bool, bool)],
) -> Result<bool> {
    fn value(
        open: &OpenBlock,
        reader: &mut BytecodeReader<'_>,
        kind: u8,
        found: &mut (bool, bool),
    ) -> Result<bool> {
        let text = |id: usize| match open.strings.get(id) {
            Some(BlockString::Own(text)) => text.as_str(),
            _ => "",
        };
        let fixed = match kind {
            0..=2 => 0,
            20 => 4,
            5 | 11 | 13 => 8,
            12 | 15 => 12,
            14 | 18 => 16,
            16 => 48,
            9 => reader.read_len("numeric array length")? * 8,
            21 => reader.read_len("numeric array length")? * 4,
            3 | 4 | 6 | 17 | 19 | NESTED_ENUM_ITEM_KIND => {
                for _ in 0..if kind == NESTED_ENUM_ITEM_KIND { 2 } else { 1 } {
                    reader.read_var_u64()?;
                }
                found.0 |= kind == 17;
                return Ok(true);
            }
            7 | 8 => {
                for _ in 0..reader.read_len("collection length")? {
                    let key = if kind == 8 {
                        text(reader.read_len("object key string id")?)
                    } else {
                        ""
                    };
                    let nested = reader.read_u8().context("Missing value kind")?;
                    if key == "Ref" || SETTINGS_REFERENCE_SELECTOR_KEYS.contains(&key) {
                        *found = (true, true);
                    }
                    if key == "_type" && nested == 6 {
                        if text(reader.read_len("value string id")?) == "Ref" {
                            *found = (true, true);
                        }
                    } else if !value(open, reader, nested, found)? {
                        return Ok(false);
                    }
                }
                return Ok(true);
            }
            _ => return Ok(false),
        };
        reader.read_bytes(fixed)?;
        Ok(true)
    }
    let mut reader = BytecodeReader::new(body);
    let mut row = 0;
    for position in 0..values {
        row = next_group_instance(row, reader.read_len("property instance index")?, position)?;
        let found = rows
            .get_mut(row)
            .context("A value block gives a value to a row it does not hold")?;
        if !value(open, &mut reader, kind, found)? {
            return Ok(false);
        }
    }
    Ok(true)
}

impl BlockStore<'static> {
    pub(crate) fn settle_ids_and_rows(
        self,
        records: Vec<SettingsBytecodeInstance>,
        ids: &[String],
        written: &BTreeMap<usize, SettingsBytecodeInstance>,
    ) -> Result<Vec<u8>> {
        anyhow::ensure!(
            records.len() == ids.len(),
            "A captured store changed while it was verified; retry the sync"
        );
        let mut document = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: records.clone(),
        };
        for (instance, id) in document.instances.iter_mut().zip(ids) {
            instance.settings_id.clone_from(id);
        }
        let mut complete = vec![false; records.len()];
        for (index, verified) in written {
            let instance = &mut document.instances[*index];
            instance.properties.clone_from(&verified.properties);
            instance.attributes.clone_from(&verified.attributes);
            complete[*index] = true;
        }
        let structure = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: records,
        };
        let edited = EditedStore {
            store: self,
            structure: Arc::new(structure),
            given: AHashMap::new(),
            complete,
            standing: true,
        };
        let encoded = edited.encode(&document);
        rayon::spawn(move || drop((document, edited)));
        encoded
    }
}

pub(crate) struct EditedStore {
    store: BlockStore<'static>,
    /// The instances as the store holds them, without values.
    structure: Arc<SettingsBytecode>,
    /// The values the document is given beside its records, by row: the
    /// viewport camera its root names, which the camera checks read on any
    /// row, and each property `give` read.
    given: AHashMap<usize, Map<String, Value>>,
    complete: Vec<bool>,
    /// `Rewrite::standing` of the files it writes: an edit leaves the
    /// instances it does not touch as they are.
    standing: bool,
}

impl EditedStore {
    /// This store writing, where rows moved, every block that holds rows
    /// from its rows, as a merge does to give the whole encode of what it
    /// merged.
    pub(crate) fn rewriting_moved_blocks(mut self) -> Self {
        self.standing = false;
        self
    }

    /// The structure of a v12 file, with the root's viewport camera.
    pub(crate) fn decode(bytes: &[u8]) -> Result<(SettingsBytecode, Self)> {
        let _span = crate::app::profile::span("store structure read");
        let store = BlockStore::open(bytes.to_vec())?;
        let structure = store.held_structure()?;
        let mut document = structure.copied();
        let root = structure
            .instances
            .iter()
            .position(|row| row.parent_index.is_none());
        let mut edited = Self {
            store,
            complete: vec![false; structure.instances.len()],
            structure,
            given: AHashMap::new(),
            standing: true,
        };
        edited.give(&mut document, root.as_slice(), "CurrentCamera")?;
        Ok((document, edited))
    }

    /// The store of a v12 file, whose `structure` is read, for a document that
    /// holds the rows at `rows` whole and no value of another.
    pub(crate) fn with_rows(
        bytes: &[u8],
        structure: Arc<SettingsBytecode>,
        rows: &[usize],
    ) -> Result<Self> {
        let store = BlockStore::open(bytes.to_vec())?;
        let mut complete = vec![false; structure.instances.len()];
        for row in rows {
            complete[*row] = true;
        }
        Ok(Self {
            store,
            structure,
            given: AHashMap::new(),
            complete,
            standing: true,
        })
    }

    /// Whether this is the store of the file `bytes`.
    pub(crate) fn is_of(&self, bytes: &[u8]) -> bool {
        self.store.bytes.as_ref() == bytes
    }

    fn records(&self) -> &[SettingsBytecodeInstance] {
        &self.structure.instances
    }

    /// Gives the rows at `rows` their stored value of the property `name`
    /// beside their records, for an edit that reads it and leaves it alone.
    pub(crate) fn give(
        &mut self,
        document: &mut SettingsBytecode,
        rows: &[usize],
        name: &str,
    ) -> Result<()> {
        let _span = crate::app::profile::span("store property read");
        self.in_place(document)?;
        let (given, complete) = (&mut self.given, &self.complete);
        let rows = (rows.iter().copied())
            .filter(|row| complete.get(*row) != Some(&true))
            .collect::<Vec<_>>();
        let named = |held: &str| held == name;
        self.store
            .read(&rows, STANDING_BATCH, named, |row, values| {
                let held = &mut document.instances[row].properties;
                held.extend(values.properties.clone());
                given.entry(row).or_default().extend(values.properties);
                Ok(true)
            })
    }

    /// Gives the instances at `indices` their stored values whole. Each call
    /// is a pass on a budget of its own, as `encode` is: a pass reads each
    /// block it needs once, and so takes no more than a whole decode. A
    /// document may hold new instances behind the store's rows.
    pub(crate) fn materialize(
        &mut self,
        document: &mut SettingsBytecode,
        indices: &[usize],
    ) -> Result<()> {
        let _span = crate::app::profile::span("store rows read");
        anyhow::ensure!(
            document.instances.len() >= self.records().len(),
            "An edit of values changed how many instances the store holds"
        );
        self.store.budget.renew();
        for (row, values) in self.store.rows(indices)? {
            document.instances[row].properties = values.properties;
            document.instances[row].attributes = values.attributes;
            self.complete[row] = true;
        }
        Ok(())
    }

    /// The UniqueIds of the instances the store holds.
    pub(crate) fn unique_ids(&self) -> Result<AHashSet<Box<str>>> {
        let _span = crate::app::profile::span("store UniqueIds read");
        let mut ids = AHashSet::new();
        for batch in (0..self.store.blocks.len())
            .collect::<Vec<_>>()
            .chunks(STANDING_BATCH)
        {
            self.store.budget.renew();
            let read = (batch.par_iter())
                .map(|index| Ok(self.store.block_unique_ids(*index, self.records())?.0))
                .collect::<Result<Vec<_>>>()?;
            ids.extend(read.into_iter().flatten().flatten());
        }
        Ok(ids)
    }

    /// `materialize` of instances that may stand in every block, the
    /// instances of a few blocks at a time.
    pub(crate) fn materialize_in_passes(
        &mut self,
        document: &mut SettingsBytecode,
        indices: &[usize],
    ) -> Result<()> {
        let rows = self.store.chosen(indices)?;
        let pass = |row: &usize| self.store.block_of(*row) / READ_AHEAD_BLOCKS;
        let passes = (rows.chunk_by(|left, right| pass(left) == pass(right)))
            .map(<[usize]>::to_vec)
            .collect::<Vec<_>>();
        (passes.iter()).try_for_each(|rows| self.materialize(document, rows))
    }

    /// `materialize` of each instance that holds a value `wanted` takes,
    /// which sees only the values that may hold a reference (arrays, objects
    /// and references) and a marker in place of each pool entry: of the
    /// blocks that hold one of `strings`, or of every block where there are
    /// none.
    pub(crate) fn materialize_where(
        &mut self,
        document: &mut SettingsBytecode,
        strings: Option<&AHashSet<&str>>,
        wanted: impl Fn(&Value) -> bool + Sync,
    ) -> Result<()> {
        let _span = crate::app::profile::span("store rows found by values");
        let rows = self
            .store
            .rows_where(strings, |row| values_of(row).any(&wanted))?;
        let rows = (rows.into_iter())
            .filter(|row| !self.complete[*row])
            .collect::<Vec<_>>();
        self.materialize(document, &rows)
    }

    /// Each instance not made complete that refers to others by position,
    /// with each row it names.
    pub(crate) fn positions_held(&self) -> Result<Vec<(usize, usize)>> {
        let _span = crate::app::profile::span("references by position found");
        let root = self.records().iter().find(|row| row.parent_index.is_none());
        let mut held = (self.store).positions(root.map(|root| root.name.as_str()))?;
        held.retain(|(row, _)| !self.complete[*row]);
        Ok(held)
    }

    /// Refuses a read into a document whose rows are no more the store's.
    fn in_place(&self, document: &SettingsBytecode) -> Result<()> {
        anyhow::ensure!(
            document.instances.len() == self.records().len(),
            "An edit of values changed how many instances the store holds"
        );
        Ok(())
    }

    /// The store with `document`'s records, and the document's values in
    /// the instances made complete. Any other instance keeps its stored
    /// values, and a document that changed one is refused. A record may take
    /// another id, name, class or parent; a document whose rows moved, which
    /// would give the stored values of one instance to another, is refused.
    /// A file another writer wrote is written whole, since none of its frames
    /// may be copied.
    pub(crate) fn encode(&self, document: &SettingsBytecode) -> Result<Vec<u8>> {
        self.encode_patched(document, None)
    }

    /// `encode` after `patch` changed the stored values of its rows, which
    /// the document leaves incomplete: each is read with its block as that
    /// is written, so an edit of every row holds a few blocks at a time.
    pub(crate) fn encode_patched(
        &self,
        document: &SettingsBytecode,
        patch: Option<RowPatch<'_>>,
    ) -> Result<Vec<u8>> {
        self.in_place(document)?;
        let from = (0..self.records().len()).map(Some).collect::<Vec<_>>();
        self.written(document, (&from, true), patch, None)
    }

    /// `encode` of a document whose instances an edit added to, removed or
    /// put in another order: each instance is the row of the store with its
    /// id, wherever it stands now, and one with an id the store lacks is new
    /// and holds its values. A reference by position in the values an
    /// instance keeps follows its instance, and names nothing once that is
    /// gone.
    pub(crate) fn encode_restructured(&self, document: &SettingsBytecode) -> Result<Vec<u8>> {
        self.restructured(document, None, None)
    }

    /// `encode_restructured`, where the new instances `patch` names, which
    /// the document holds without values, get them as their blocks are
    /// written.
    pub(crate) fn encode_filling(
        &self,
        document: &SettingsBytecode,
        patch: RowPatch<'_>,
    ) -> Result<Vec<u8>> {
        self.restructured(document, Some(patch), None)
    }

    /// `encode_restructured`, and the instances the document holds without
    /// values that referred to one that is gone.
    pub(super) fn encode_cutting(
        &self,
        document: &SettingsBytecode,
    ) -> Result<(Vec<u8>, Vec<Cut>)> {
        let cut = Mutex::default();
        let written = self.restructured(document, None, Some(&cut))?;
        let cut = std::mem::take(&mut *cut.lock_recover());
        Ok((written, cut))
    }

    fn restructured(
        &self,
        document: &SettingsBytecode,
        patch: Option<RowPatch<'_>>,
        cut: Option<&Mutex<Vec<Cut>>>,
    ) -> Result<Vec<u8>> {
        let placing = crate::app::profile::span("store rows placed");
        let from = crate::settings::instance::rows_by_id(&document.instances, self.records());
        drop(placing);
        self.written(document, (&from, false), patch, cut)
    }

    /// Whether the document holds the values of the instance at `row`.
    pub(super) fn holds(&self, row: usize) -> bool {
        self.complete.get(row) != Some(&false)
    }

    /// The store of `document`, whose instance at each place is the row
    /// `from` gives there.
    fn written(
        &self,
        document: &SettingsBytecode,
        (from, in_place): (&[Option<usize>], bool),
        patch: Option<RowPatch<'_>>,
        cut: Option<&Mutex<Vec<Cut>>>,
    ) -> Result<Vec<u8>> {
        let _span = crate::app::profile::span("store blocks write");
        let mut to = vec![None; self.records().len()];
        for (now, row) in from.iter().enumerate() {
            if let Some(row) = row {
                anyhow::ensure!(
                    to[*row].replace(now).is_none(),
                    "Two instances of an edited store share an id"
                );
            }
        }
        let held = (from.iter().enumerate())
            .map(|(now, row)| match row {
                Some(row) => self.complete[*row],
                None => !patch.is_some_and(|(rows, _)| rows[now]),
            })
            .collect::<Vec<_>>();
        for (now, instance) in document.instances.iter().enumerate() {
            let Some(row) = from[now].filter(|_| !held[now]) else {
                continue;
            };
            let mut given = self.given.get(&row).cloned().unwrap_or_default();
            for value in given.values_mut() {
                remap_ref_indices_in_value(value, &to);
            }
            if !instance.attributes.is_empty() || instance.properties != given {
                bail!("An edit changed the values of instance {now} without reading them whole");
            }
        }
        let placed = Placed {
            from,
            to: &to,
            held: &held,
            cut,
        };
        let moving = crate::app::profile::span("store moved strings");
        let moved = self.moved(document, placed, in_place)?;
        drop(moving);
        self.store.budget.renew();
        if self.store.writer != writer() {
            return self.whole(document, placed, patch);
        }
        self.store
            .rewrite(document, placed, &moved, (false, self.standing), patch)
    }

    /// The strings by which a reference may name an instance that the
    /// records of `document` give or take: the id and name of each new
    /// instance, each id a record takes, and the names a record takes and
    /// leaves with another name, class or parent.
    /// A document edited in place in which an instance took another id
    /// beside another name or class is refused, as one whose rows moved; one
    /// that took another id under its name and class, even that of another
    /// row, keeps the values of its row, as v11 kept them.
    fn moved<'d>(
        &'d self,
        document: &'d SettingsBytecode,
        placed: Placed<'_>,
        in_place: bool,
    ) -> Result<Vec<&'d str>> {
        let texts_of = |(row, now): (usize, &'d SettingsBytecodeInstance)| {
            let [id, name] = [&now.settings_id, &now.name].map(String::as_str);
            let Some(stored) = placed.from[row].map(|row| &self.records()[row]) else {
                return Ok([Some(id), Some(name), None]);
            };
            let parent = stored.parent_index.map(|parent| placed.to[parent]);
            let same_id = now.settings_id == stored.settings_id;
            let same_kind = now.name == stored.name && now.class_name == stored.class_name;
            anyhow::ensure!(
                !in_place || same_id || same_kind,
                "An edit of values moved instance {row}; a store edited in place keeps every instance at its row"
            );
            let is_elsewhere = !same_kind || now.parent_index.map(Some) != parent;
            Ok([
                (!same_id).then_some(id),
                is_elsewhere.then_some(name),
                is_elsewhere.then_some(stored.name.as_str()),
            ])
        };
        let texts = document.instances.par_iter().enumerate().map(texts_of);
        let texts = texts.filter(|texts| !matches!(texts, Ok([None, None, None])));
        let texts = texts.collect::<Result<Vec<_>>>()?;
        Ok(texts.into_iter().flatten().flatten().collect())
    }

    /// The store of `document` written whole, each instance not made
    /// complete with its stored values.
    fn whole(
        &self,
        document: &SettingsBytecode,
        placed: Placed<'_>,
        patch: Option<RowPatch<'_>>,
    ) -> Result<Vec<u8>> {
        let mut stored = self.store.decode()?;
        let mut whole = document.clone();
        for (now, instance) in whole.instances.iter_mut().enumerate() {
            if placed.held[now] {
                continue;
            }
            if let Some(row) = placed.from[now] {
                instance.properties = std::mem::take(&mut stored.instances[row].properties);
                instance.attributes = std::mem::take(&mut stored.instances[row].attributes);
                placed.remap(now, instance);
            }
            if let Some((_, patch)) = patch.filter(|(rows, _)| rows[now]) {
                patch(now, instance);
            }
        }
        encode_document(&whole, true, None)
    }
}

/// The blocks a read of consecutive rows decodes at once, in parallel.
const READ_AHEAD_BLOCKS: usize = 4;

/// `READ_AHEAD_BLOCKS` of a read whose rows stay in memory all the same.
const KEPT_BLOCKS: usize = 16;

/// A v12 store read for `RetainedRowColumns`, each block decoded whole when
/// the first of its rows is read, with the next few beside it.
pub(crate) struct RowBlocks {
    store: BlockStore<'static>,
    /// The blocks decoded and not passed yet, with the values of their rows
    /// not given yet.
    read: VecDeque<(usize, Vec<DecodedRowValues>)>,
    /// The values `references` read of the rows it was asked for and did not
    /// give them, which `select` gives.
    held_back: Vec<(usize, DecodedRowValues)>,
}

impl RowBlocks {
    pub(crate) fn decode(bytes: &[u8]) -> Result<(SettingsBytecode, Self)> {
        let blocks = Self::open(bytes)?;
        Ok((blocks.store.structure()?, blocks))
    }

    /// The blocks alone, for a reader that holds the store's structure.
    pub(crate) fn open(bytes: &[u8]) -> Result<Self> {
        Ok(Self {
            store: BlockStore::open(bytes.to_vec())?.holding(),
            read: VecDeque::new(),
            held_back: Vec::new(),
        })
    }

    pub(crate) fn rows(&self) -> usize {
        self.store.rows
    }

    pub(crate) fn store(&self) -> &BlockStore<'static> {
        &self.store
    }

    pub(crate) fn into_store(self) -> BlockStore<'static> {
        self.store
    }

    /// `RetainedRowColumns::materialize_references` of this store: the rows
    /// `wanted` marks get the values of each property some block holds a
    /// value of one of `kinds` for, and their attributes where some block
    /// holds attributes, as the v11 columns give them; their other values
    /// wait for `select`. A reader of its own reads every block for the heads
    /// of its groups, and the blocks of those rows whole with the pool frames
    /// they name.
    pub(crate) fn references(
        &mut self,
        document: &mut SettingsBytecode,
        wanted: &[bool],
        kinds: &[u8],
    ) -> Result<()> {
        let store = BlockStore::open(&*self.store.bytes)?.holding();
        let headed = (0..store.blocks.len())
            .into_par_iter()
            .map(|index| {
                let open = store.open_block(index)?;
                let heads = store.group_heads(&open)?.into_iter();
                let names = heads
                    .filter(|(_, kind)| kinds.contains(kind))
                    .map(|(name, _)| name);
                let names = names.collect::<Vec<_>>();
                let read = wanted[store.blocks[index].rows()].contains(&true);
                Ok((names, read.then_some((index, open))))
            })
            .collect::<Result<Vec<_>>>()?;
        let (mut names, mut opened) = (AHashSet::new(), Vec::new());
        for (block_names, open) in headed {
            names.extend(block_names);
            opened.extend(open);
        }
        let read = opened
            .into_par_iter()
            .map(|(index, open)| {
                let first = store.blocks[index].first;
                let mut values = (0..store.blocks[index].count)
                    .map(|_| DecodedRowValues::default())
                    .collect::<Vec<_>>();
                let keep = |row| wanted[first + row];
                store.block_into(&open, &mut values, keep, Texts::Resolved(&|_| true))?;
                Ok((first, values))
            })
            .collect::<Result<Vec<_>>>()?;
        let attributes = names.contains("Attributes");
        for (first, values) in read {
            for (row, values) in (first..).zip(values).filter(|(row, _)| wanted[*row]) {
                let (now, later) = (values.properties.into_iter())
                    .partition(|(name, _)| names.contains(name.as_str()));
                let (given, held) = match attributes {
                    true => (values.attributes, Map::new()),
                    false => (Map::new(), values.attributes),
                };
                let now = DecodedRowValues {
                    properties: now,
                    attributes: given,
                };
                give(&mut document.instances[row], now);
                let later = DecodedRowValues {
                    properties: later,
                    attributes: held,
                };
                self.held_back.push((row, later));
            }
        }
        Ok(())
    }

    /// Gives `instances`, the rows at `rows`, their values.
    pub(super) fn fill<T: DecodedPropertyTarget>(
        &mut self,
        instances: &mut [T],
        rows: Range<usize>,
    ) -> Result<()> {
        for (instance, row) in instances.iter_mut().zip(rows) {
            let block = self.store.block_of(row);
            while self.read.front().is_some_and(|(at, _)| *at < block) {
                self.read.pop_front();
            }
            if self.read.is_empty() {
                let next = block..self.store.blocks.len().min(block + READ_AHEAD_BLOCKS);
                self.read = next
                    .into_par_iter()
                    .map(|at| {
                        let values = self.store.block_values(at, |_| true, Texts::All)?;
                        Ok((at, values))
                    })
                    .collect::<Result<_>>()?;
            }
            let (_, values) = self.read.front_mut().context("No block was read")?;
            give(
                instance,
                std::mem::take(&mut values[row - self.store.blocks[block].first]),
            );
        }
        Ok(())
    }

    /// `RetainedRowColumns::give` of this store: only the blocks of those
    /// rows are read.
    pub(super) fn give(
        &self,
        document: &mut SettingsBytecode,
        rows: &[usize],
        name: &str,
    ) -> Result<()> {
        let named = |held: &str| held == name;
        self.store.read(rows, STANDING_BATCH, named, |row, values| {
            document.instances[row].properties.extend(values.properties);
            Ok(true)
        })
    }

    /// `RetainedRowColumns::project_properties` of this store, read on a
    /// budget of its own as the v11 columns are. Only the named properties
    /// are decoded, and of the pool only the entries their values name.
    pub(crate) fn project(
        &self,
        document: &mut SettingsBytecode,
        names: impl Fn(&str) -> bool + Sync,
        project: impl Fn(&SettingsBytecodeInstance, &str, Value) -> Option<Value>,
    ) -> Result<()> {
        let store = &self.store;
        store.budget.renew();
        anyhow::ensure!(
            document.instances.len() == store.rows,
            "Store structure changed during row decoding; restart the store read"
        );
        let indices: Vec<usize> = (0..store.blocks.len()).collect();
        for batch in indices.chunks(STANDING_BATCH) {
            let decoded = batch
                .par_iter()
                .map(|&index| -> Result<(usize, Vec<DecodedRowValues>)> {
                    let block = &store.blocks[index];
                    let open = store.open_block(index)?;
                    let mut rows: Vec<DecodedRowValues> = (0..block.count)
                        .map(|_| DecodedRowValues::default())
                        .collect();
                    store.values(
                        &open,
                        &mut rows,
                        |_| true,
                        |name, _| names(name),
                        Texts::Resolved(&|_| true),
                    )?;
                    Ok((block.first, rows))
                })
                .collect::<Result<Vec<_>>>()?;
            for (first, rows) in decoded {
                for (offset, row_values) in rows.into_iter().enumerate() {
                    let row = first + offset;
                    for (name, value) in row_values.properties {
                        match project(&document.instances[row], &name, value) {
                            Some(value) => document.instances[row].properties.insert(name, value),
                            None => document.instances[row].properties.remove(&name),
                        };
                    }
                }
            }
        }
        store.budget.renew();
        Ok(())
    }

    /// Gives the rows `wanted` marks their values, from their blocks alone,
    /// read in parallel; `after_references` of the same rows, the values
    /// `references` held back. Every other call is a pass on a budget of its
    /// own, as in `BlockStore::read`.
    pub(crate) fn select(
        &mut self,
        document: &mut SettingsBytecode,
        wanted: &[bool],
        after_references: bool,
    ) -> Result<()> {
        let held_back = std::mem::take(&mut self.held_back);
        if after_references {
            for (row, values) in held_back {
                give(&mut document.instances[row], values);
            }
            return Ok(());
        }
        drop(held_back);
        self.store.budget.renew();
        let read = self
            .store
            .blocks
            .par_iter()
            .enumerate()
            .filter(|(_, block)| wanted[block.rows()].contains(&true))
            .map(|(index, block)| {
                let first = block.first;
                let keep = |row| wanted[first + row];
                let values = self
                    .store
                    .block_values(index, keep, Texts::Resolved(&|_| true))?;
                Ok((first, values))
            })
            .collect::<Result<Vec<_>>>()?;
        for (first, values) in read {
            for (row, values) in (first..).zip(values) {
                if wanted[row] {
                    give(&mut document.instances[row], values);
                }
            }
        }
        Ok(())
    }
}

/// A row's values given as the v11 columns give them: each property put in,
/// and the attributes in place of any there were.
fn give<T: DecodedPropertyTarget>(instance: &mut T, values: DecodedRowValues) {
    let (properties, attributes) = instance.maps();
    properties.extend(values.properties);
    if !values.attributes.is_empty() {
        *attributes = values.attributes;
    }
}

/// A v12 store a read command reads by its rows: its document holds every
/// instance without its values, and a row is given them, as the whole decode
/// gives them, only when asked for.
pub(crate) struct RowReader {
    store: BlockStore<'static>,
    /// The rows `fill` gave their values.
    filled: Vec<bool>,
}

impl RowReader {
    /// The instances of a v12 file without their values, and its reader.
    pub(crate) fn decode(bytes: &[u8]) -> Result<(SettingsBytecode, Self)> {
        let store = BlockStore::open(bytes.to_vec())?;
        let document = store.structure()?;
        let filled = vec![false; document.instances.len()];
        Ok((document, Self { store, filled }))
    }

    /// Gives the rows at `rows` their stored values, a few blocks at a time.
    pub(crate) fn fill(&mut self, document: &mut SettingsBytecode, rows: &[usize]) -> Result<()> {
        let rows = (rows.iter().copied())
            .filter(|row| self.filled.get(*row) != Some(&true))
            .collect::<Vec<_>>();
        let filled = &mut self.filled;
        self.store.read(
            &rows,
            KEPT_BLOCKS,
            |_| true,
            |row, values| {
                let instance = &mut document.instances[row];
                instance.properties = values.properties;
                instance.attributes = values.attributes;
                filled[row] = true;
                Ok(true)
            },
        )
    }

    /// Gives the rows at `rows` their stored value of the property `name`
    /// beside the values they hold.
    pub(crate) fn give(
        &self,
        document: &mut SettingsBytecode,
        rows: &[usize],
        name: &str,
    ) -> Result<()> {
        self.give_all(document, rows, |held| held == name)
    }

    /// `give` for every property that `names` takes, and for `attributes`.
    pub(crate) fn give_all(
        &self,
        document: &mut SettingsBytecode,
        rows: &[usize],
        names: impl Fn(&str) -> bool + Sync,
    ) -> Result<()> {
        self.store.read(rows, KEPT_BLOCKS, names, |row, values| {
            let instance = &mut document.instances[row];
            instance.properties.extend(values.properties);
            instance.attributes.extend(values.attributes);
            Ok(true)
        })
    }

    /// Calls `visit` on the rows at `rows` in rising order until it gives
    /// false, each row holding its stored values of the properties `names`
    /// takes while it is visited. One block is read at a time, and the
    /// document holds after what it held before.
    pub(crate) fn walk(
        &self,
        document: &mut SettingsBytecode,
        rows: &[usize],
        names: impl Fn(&str) -> bool + Sync,
        mut visit: impl FnMut(&SettingsBytecode, usize) -> bool,
    ) -> Result<()> {
        self.store.read(rows, 1, names, |row, values| {
            let instance = &mut document.instances[row];
            let properties = std::mem::replace(&mut instance.properties, values.properties);
            let attributes = std::mem::replace(&mut instance.attributes, values.attributes);
            let more = visit(document, row);
            let instance = &mut document.instances[row];
            instance.properties = properties;
            instance.attributes = attributes;
            Ok(more)
        })
    }

    /// Refuses a store one of whose frames does not match its digest, as its
    /// whole decode does, before a row of it is read.
    pub(crate) fn check(&self) -> Result<()> {
        let store = &self.store;
        let frames = (store.pool.iter().map(|pool| pool.frame))
            .chain(store.blocks.iter().map(|block| block.frame))
            .collect::<Vec<_>>();
        (frames.par_iter()).try_for_each(|frame| store.frame_bytes(*frame).map(drop))
    }

    /// Calls `visit` on `rows` in the order given, `at_once` of them at a
    /// time, each row holding its stored values whole while its turn is
    /// visited. The blocks of a turn are read together, on a budget of their
    /// own, and the document holds after what it held before.
    pub(crate) fn walk_turns(
        &self,
        document: &mut SettingsBytecode,
        rows: &[usize],
        at_once: usize,
        mut visit: impl FnMut(&SettingsBytecode, &[usize]) -> Result<()>,
    ) -> Result<()> {
        for turn in rows.chunks(at_once.max(1)) {
            self.store.budget.renew();
            let mut held = Vec::with_capacity(turn.len());
            for (row, values) in self.store.rows(turn)? {
                let instance = &mut document.instances[row];
                held.push((
                    row,
                    std::mem::replace(&mut instance.properties, values.properties),
                    std::mem::replace(&mut instance.attributes, values.attributes),
                ));
            }
            let visited = visit(document, turn);
            for (row, properties, attributes) in held {
                document.instances[row].properties = properties;
                document.instances[row].attributes = attributes;
            }
            visited?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod fast_path_regression_tests {
    use super::*;
    use crate::settings::equivalence::SettingsAlignment;
    use crate::snapshot::import::build_service_state_from_instances;
    use crate::snapshot::types::SnapshotInstance;

    #[test]
    fn a_unique_id_is_read_in_every_form_a_store_may_hold() {
        use crate::tests::support::{settings_document, settings_instance};

        let with = |id: &str, value: Value| {
            let mut row = settings_instance(id, id, "Part", Some(0));
            row.properties.insert("UniqueId".into(), value);
            row
        };
        let document = settings_document(vec![
            settings_instance("ws", "Workspace", "Workspace", None),
            with("plain", json!({ "_type": "UniqueId", "value": "a1" })),
            with(
                "more",
                json!({ "_type": "UniqueId", "value": "a2", "of": 1 }),
            ),
            with(
                "none",
                json!({ "_type": "UniqueId", "value": "000", "of": 1 }),
            ),
            with("other", json!({ "_type": "Other", "value": "a3", "of": 1 })),
        ]);
        let bytes = encode_settings_bytecode(&document).unwrap();
        let found = RowBatches::open_holding(&bytes).unwrap().unique_ids();
        let found = found.unwrap();
        let found = found.iter().map(Option::as_deref).collect::<Vec<_>>();
        assert_eq!(found, [None, Some("a1"), Some("a2"), None, None]);
    }

    fn snapshot_instance(
        id: &str,
        class_name: &str,
        name: &str,
        instance_index: usize,
        parent_index: Option<usize>,
        properties: Map<String, Value>,
    ) -> SnapshotInstance {
        let (path, path_segments, parent_path) = if parent_index.is_some() {
            (
                format!("Workspace.{name}"),
                vec!["Workspace".to_string(), name.to_string()],
                Some("Workspace".to_string()),
            )
        } else {
            (name.to_string(), vec![name.to_string()], None)
        };
        SnapshotInstance {
            path,
            path_segments,
            name: name.to_string(),
            class_name: class_name.into(),
            properties,
            parent_path,
            debug_id: Some(format!("debug:{instance_index}")),
            transported_settings_id: Some(id.to_string()),
            instance_index: Some(instance_index + 1),
            parent_index: parent_index.map(|parent| parent + 1),
            ..Default::default()
        }
    }

    fn doc_instance(
        id: &str,
        class_name: &str,
        name: &str,
        parent_index: Option<usize>,
        properties: Map<String, Value>,
    ) -> SettingsBytecodeInstance {
        let mut instance = SettingsBytecodeInstance::new(
            id.to_string(),
            name.to_string(),
            class_name.to_string(),
            parent_index,
        );
        instance.properties = properties;
        instance
    }

    #[test]
    fn the_structure_is_the_v11_payload_of_its_records() -> Result<()> {
        for count in [0, 1, 40, 2 * BLOCK_ROWS + 9] {
            let instances = (0..count).map(|row| {
                let id = match row % 3 {
                    0 => format!("editor-{row:x}"),
                    1 => format!("debug:0_{}", row * 7),
                    _ => format!("0_{row}"),
                };
                let class = ["Part", "Model", "Folder", "MeshPart"][row * row % 7 % 4];
                let name = match row % 5 {
                    0 => class.to_string(),
                    1 => id.clone(),
                    left => format!("Name{}", row / left % 97),
                };
                let parent = (row > 0).then(|| row - 1 - row % 11 % row);
                doc_instance(&id, class, &name, parent, Map::new())
            });
            let document = SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances: instances.collect(),
            };
            let whole = encode_settings_bytecode_payload(&document)?;
            assert!(structure_content(&document)? == whole, "{count} rows");
        }
        Ok(())
    }

    /// A block has thousands of rows, and a push of one part is not to read them.
    #[test]
    fn only_the_changed_rows_of_a_block_are_read() -> Result<()> {
        let part = |row: usize| {
            let value = Map::from_iter([("Transparency".into(), json!(row as f64 / 4096.0))]);
            let parent = (row > 0).then_some(0);
            doc_instance(
                &format!("p{row}"),
                "Part",
                &format!("P{row}"),
                parent,
                value,
            )
        };
        let mut document = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: (0..BLOCK_ROWS).map(part).collect(),
        };
        let before = encode_settings_bytecode(&document)?;
        (document.instances[70].properties).insert("Transparency".into(), json!(0.5));
        let after = encode_settings_bytecode(&document)?;
        let (before, after) = (BlockStore::open(&before)?, BlockStore::open(&after)?);
        assert_eq!(rows_apart(&before, &after)?, [70]);
        Ok(())
    }

    #[test]
    fn each_pass_renews_the_decode_budget_and_compact_matches_non_twin_refs() -> Result<()> {
        let ref_doc = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![
                doc_instance("ws", "Workspace", "Workspace", None, Map::new()),
                doc_instance(
                    "t1",
                    "Part",
                    "Twin",
                    Some(0),
                    Map::from_iter([("Transparency".into(), json!(0.25))]),
                ),
                doc_instance(
                    "t2",
                    "Part",
                    "Twin",
                    Some(0),
                    Map::from_iter([("Transparency".into(), json!(0.25))]),
                ),
                doc_instance(
                    "w",
                    "WeldConstraint",
                    "Weld",
                    Some(0),
                    Map::from_iter([("Part0".into(), json!({"_type": "Ref", "settingsId": "t1"}))]),
                ),
            ],
        };
        let obs_doc = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![
                doc_instance("o_ws", "Workspace", "Workspace", None, Map::new()),
                doc_instance(
                    "o_t2",
                    "Part",
                    "Twin",
                    Some(0),
                    Map::from_iter([("Transparency".into(), json!(0.25))]),
                ),
                doc_instance(
                    "o_t1",
                    "Part",
                    "Twin",
                    Some(0),
                    Map::from_iter([("Transparency".into(), json!(0.25))]),
                ),
                doc_instance(
                    "o_w",
                    "WeldConstraint",
                    "Weld",
                    Some(0),
                    Map::from_iter([(
                        "Part0".into(),
                        json!({"_type": "Ref", "settingsId": "o_t1"}),
                    )]),
                ),
            ],
        };
        let ref_bytes = encode_document(&ref_doc, false, None)?;
        let obs_bytes = encode_document(&obs_doc, false, None)?;
        let ref_store = BlockStore::open(&ref_bytes)?;
        let obs_store = BlockStore::open(&obs_bytes)?;

        let use_up = |store: &BlockStore<'_>| {
            for step in [1024 * 1024, 1024, 1] {
                while store.budget.take(step).is_ok() {}
            }
        };
        let (mut read, mut rows) = RowBlocks::decode(&ref_bytes)?;
        use_up(&rows.store);
        rows.select(&mut read, &[true; 4], false)?;
        assert_eq!(read, ref_doc);
        use_up(&ref_store);
        let (compact_ref, ids_ref) = ref_store.compact()?;
        assert_eq!(compact_ref.meta.len(), 4);
        assert_eq!(ids_ref, vec!["ws", "t1", "t2", "w"]);

        let (aligned_ids, _) = crate::settings::equivalence::match_opened_block_stores_compact(
            &ref_store, &obs_store,
        )?
        .expect("compact matcher must align identical twins via non-twin Part0 ref");
        assert_eq!(aligned_ids, vec!["ws", "t2", "t1", "w"]);
        Ok(())
    }

    #[test]
    fn fast_compare_detects_changed_inline_source_property() -> Result<()> {
        let uid = json!({"_type": "UniqueId", "value": "00000000000000000000000000000002"});
        let stored_doc = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![
                doc_instance("1", "Workspace", "Workspace", None, Map::new()),
                doc_instance(
                    "sc",
                    "Script",
                    "Main",
                    Some(0),
                    Map::from_iter([
                        ("UniqueId".into(), uid.clone()),
                        ("Source".into(), json!("return 1")),
                    ]),
                ),
            ],
        };
        let stored_bytes = encode_document(&stored_doc, false, None)?;

        for captured_source in [
            json!("return 2"),
            json!(crate::settings::EXTERNAL_SOURCE_MARKER),
        ] {
            let state = build_service_state_from_instances(
                "Workspace",
                vec![
                    snapshot_instance("ws", "Workspace", "Workspace", 0, None, Map::new()),
                    snapshot_instance(
                        "sc",
                        "Script",
                        "Main",
                        1,
                        Some(0),
                        Map::from_iter([
                            ("UniqueId".into(), uid.clone()),
                            ("Source".into(), captured_source.clone()),
                        ]),
                    ),
                ],
                HashMap::new(),
            )?;
            let pulled = super::super::pulled_digest_from_service_state(&state)?;
            let (alignment, _) = super::super::captured::changed_document_rows(
                &state,
                &pulled.rows,
                &stored_bytes,
                None,
            )?
            .expect("changed_document_rows should compare Script row");
            assert!(
                matches!(alignment, SettingsAlignment::Changed(_)),
                "fast compare treated inline Source as metadata for captured={captured_source}"
            );
        }
        Ok(())
    }
}
