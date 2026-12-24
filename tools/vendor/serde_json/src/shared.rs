//! The entries of a JSON object, held once by every copy of the object.
//!
//! A document of a large place holds millions of small objects. In a
//! `BTreeMap` each takes the room of eleven entries, and every copy of a
//! document takes it again. Here the entries stand sorted in one allocation
//! of their size, and a copy of the object shares it until one of the two is
//! written to. An object of many entries is still a `BTreeMap`, so that one
//! built in any order costs no more than there.

use crate::value::Value;
use alloc::boxed::Box;
use alloc::collections::{btree_map, BTreeMap};
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::{self, Vec};
use core::borrow::Borrow;
use core::fmt::{self, Debug};
use core::hash::{BuildHasher, Hash, Hasher};
use core::ops::Index;
use core::slice;
use ahash::{AHashMap, AHasher, RandomState};
use std::sync::{Mutex, OnceLock, PoisonError};

/// The most entries that stand in one allocation.
const FEW: usize = 64;

#[derive(Clone)]
enum Entries<K, V> {
    Few(Vec<(K, V)>),
    Many(Box<BTreeMap<K, V>>),
}

pub struct SharedMap<K, V> {
    /// `None` for an object without entries.
    entries: Option<Arc<Entries<K, V>>>,
}

impl<K: Ord + Clone, V: Clone> Entries<K, V> {
    fn find<Q: ?Sized + Ord>(few: &[(K, V)], key: &Q) -> Result<usize, usize>
    where
        K: Borrow<Q>,
    {
        // Entries are mostly added in their order.
        match few.last() {
            Some((last, _)) if last.borrow() < key => Err(few.len()),
            _ => few.binary_search_by(|(held, _)| held.borrow().cmp(key)),
        }
    }

    fn insert(&mut self, key: K, value: V) -> Option<V> {
        let few = match self {
            Entries::Many(many) => return many.insert(key, value),
            Entries::Few(few) => few,
        };
        match Self::find(few, &key) {
            Ok(at) => Some(core::mem::replace(&mut few[at].1, value)),
            Err(at) if few.len() < FEW => {
                if few.len() == few.capacity() {
                    few.reserve_exact(few.len().clamp(4, 16) / 4 * 4);
                }
                few.insert(at, (key, value));
                None
            }
            Err(_) => {
                let mut many: BTreeMap<K, V> = core::mem::take(few).into_iter().collect();
                many.insert(key, value);
                *self = Entries::Many(Box::new(many));
                None
            }
        }
    }
}

impl<K: Ord + Clone, V: Clone> SharedMap<K, V> {
    pub const fn new() -> Self {
        SharedMap { entries: None }
    }

    pub fn with_capacity(capacity: usize) -> Self {
        SharedMap {
            entries: (1..=FEW)
                .contains(&capacity)
                .then(|| Arc::new(Entries::Few(Vec::with_capacity(capacity)))),
        }
    }

    /// The entries as this copy alone holds them.
    fn own(&mut self) -> &mut Entries<K, V> {
        Arc::make_mut(
            self.entries
                .get_or_insert_with(|| Arc::new(Entries::Few(Vec::new()))),
        )
    }

    pub fn clear(&mut self) {
        self.entries = None;
    }

    pub fn get_key_value<Q>(&self, key: &Q) -> Option<(&K, &V)>
    where
        K: Borrow<Q>,
        Q: ?Sized + Ord,
    {
        match &**self.entries.as_ref()? {
            // Keys of another length are told apart without reading them.
            Entries::Few(few) if few.len() <= 16 => few
                .iter()
                .find(|(held, _)| held.borrow() == key)
                .map(|(held, value)| (held, value)),
            Entries::Few(few) => {
                let (key, value) = &few[Entries::find(few, key).ok()?];
                Some((key, value))
            }
            Entries::Many(many) => many.get_key_value(key),
        }
    }

    pub fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: ?Sized + Ord,
    {
        self.get_key_value(key).map(|(_, value)| value)
    }

    pub fn contains_key<Q>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: ?Sized + Ord,
    {
        self.get_key_value(key).is_some()
    }

    pub fn get_mut<Q>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
        Q: ?Sized + Ord,
    {
        if !self.contains_key(key) {
            return None;
        }
        match self.own() {
            Entries::Few(few) => {
                let at = Entries::find(few, key).ok()?;
                Some(&mut few[at].1)
            }
            Entries::Many(many) => many.get_mut(key),
        }
    }

    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        self.own().insert(key, value)
    }

    pub fn remove_entry<Q>(&mut self, key: &Q) -> Option<(K, V)>
    where
        K: Borrow<Q>,
        Q: ?Sized + Ord,
    {
        if !self.contains_key(key) {
            return None;
        }
        match self.own() {
            Entries::Few(few) => {
                let at = Entries::find(few, key).ok()?;
                Some(few.remove(at))
            }
            Entries::Many(many) => many.remove_entry(key),
        }
    }

    pub fn remove<Q>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: ?Sized + Ord,
    {
        self.remove_entry(key).map(|(_, value)| value)
    }

    pub fn append(&mut self, other: &mut Self) {
        self.extend(core::mem::replace(other, Self::new()));
    }

    pub fn entry(&mut self, key: K) -> Entry<'_, K, V> {
        if self.contains_key(&key) {
            Entry::Occupied(OccupiedEntry { map: self, key })
        } else {
            Entry::Vacant(VacantEntry { map: self, key })
        }
    }

    pub fn len(&self) -> usize {
        self.iter().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&K, &mut V) -> bool) {
        if self.is_empty() {
            return;
        }
        match self.own() {
            Entries::Few(few) => few.retain_mut(|(key, value)| keep(key, value)),
            Entries::Many(many) => many.retain(keep),
        }
    }

    pub fn iter(&self) -> Iter<'_, K, V> {
        match self.entries.as_deref() {
            None => Iter::Few([].iter()),
            Some(Entries::Few(few)) => Iter::Few(few.iter()),
            Some(Entries::Many(many)) => Iter::Many(many.iter()),
        }
    }

    pub fn iter_mut(&mut self) -> IterMut<'_, K, V> {
        if self.is_empty() {
            return IterMut::Few([].iter_mut());
        }
        match self.own() {
            Entries::Few(few) => IterMut::Few(few.iter_mut()),
            Entries::Many(many) => IterMut::Many(many.iter_mut()),
        }
    }

    pub fn keys(&self) -> Keys<'_, K, V> {
        Keys(self.iter())
    }

    pub fn values(&self) -> Values<'_, K, V> {
        Values(self.iter())
    }

    pub fn values_mut(&mut self) -> ValuesMut<'_, K, V> {
        ValuesMut(self.iter_mut())
    }

    pub fn into_values(self) -> IntoValues<K, V> {
        IntoValues(self.into_iter())
    }
}

type Held = Entries<String, Value>;

/// The entries that objects shared, by their hash.
#[derive(Default)]
struct Shard {
    held: AHashMap<u64, Weak<Held>>,
    /// The number of entries at which the ones no object holds any more are
    /// let go.
    full: usize,
}

#[derive(Default)]
struct Shared {
    hashing: RandomState,
    shards: [Mutex<Shard>; 32],
}

fn shared() -> &'static Shared {
    static SHARED: OnceLock<Shared> = OnceLock::new();
    SHARED.get_or_init(Shared::default)
}

fn lock(shard: &Mutex<Shard>) -> std::sync::MutexGuard<'_, Shard> {
    shard.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shard {
    fn let_go(&mut self) {
        self.held.retain(|_, held| held.strong_count() > 0);
        self.held.shrink_to_fit();
        self.full = (self.held.len() * 2).max(1 << 10);
    }
}

/// Forgets the entries that no object holds any more.
pub fn let_go_of_dropped() {
    shared().shards.iter().for_each(|shard| lock(shard).let_go());
}

impl SharedMap<String, Value> {
    /// Holds the entries of this object once with every object that holds
    /// exactly the same and was shared before, and those of the objects in it.
    pub fn share(&mut self) {
        let Some(entries) = &mut self.entries else {
            return;
        };
        // Only the table below refers to entries weakly, and entries that are
        // written to leave it.
        if Arc::weak_count(entries) > 0 {
            return;
        }
        if let Some(Entries::Few(few)) = Arc::get_mut(entries) {
            few.iter_mut().for_each(|(_, value)| share_within(value));
        }
        let Entries::Few(few) = &**entries else {
            return;
        };
        let mut hasher = shared().hashing.build_hasher();
        for (key, value) in few {
            key.hash(&mut hasher);
            hash_exactly(value, &mut hasher);
        }
        let hash = hasher.finish();
        let mut shard = lock(&shared().shards[hash as usize % 32]);
        let held = shard.held.get(&hash).and_then(Weak::upgrade);
        let own = match held {
            Some(held) if holds_exactly(&held, few) => core::mem::replace(entries, held),
            _ => {
                if shard.held.len() >= shard.full {
                    shard.let_go();
                }
                shard.held.insert(hash, Arc::downgrade(entries));
                return;
            }
        };
        drop(shard);
        drop(own);
    }

    fn address(&self) -> usize {
        self.entries.as_ref().map_or(0, |held| Arc::as_ptr(held) as usize)
    }
}

fn share_within(value: &mut Value) {
    match value {
        Value::Object(object) => object.share(),
        Value::Array(values) => values.iter_mut().for_each(share_within),
        _ => {}
    }
}

/// The objects in a shared one were shared before it: each is told by where
/// its entries stand.
fn hash_exactly(value: &Value, hasher: &mut AHasher) {
    core::mem::discriminant(value).hash(hasher);
    match value {
        Value::Null => {}
        Value::Bool(value) => value.hash(hasher),
        Value::Number(value) => bits(value).hash(hasher),
        Value::String(value) => value.hash(hasher),
        Value::Array(values) => {
            values.len().hash(hasher);
            values.iter().for_each(|value| hash_exactly(value, hasher));
        }
        Value::Object(object) => object.entries().address().hash(hasher),
    }
}

fn holds_exactly(held: &Held, few: &[(String, Value)]) -> bool {
    let Entries::Few(held) = held else {
        return false;
    };
    held.len() == few.len()
        && (held.iter().zip(few)).all(|(held, own)| held.0 == own.0 && is_exactly(&held.1, &own.1))
}

fn is_exactly(held: &Value, own: &Value) -> bool {
    match (held, own) {
        (Value::Number(held), Value::Number(own)) => bits(held) == bits(own),
        (Value::Array(held), Value::Array(own)) => {
            held.len() == own.len() && held.iter().zip(own).all(|(held, own)| is_exactly(held, own))
        }
        (Value::Object(held), Value::Object(own)) => {
            held.entries().address() == own.entries().address()
        }
        _ => held == own,
    }
}

/// A number and which kind it is: 0.0, -0.0 and 0 are equal, not the same.
fn bits(number: &crate::Number) -> (u8, u64) {
    match (number.as_u64(), number.as_i64()) {
        (Some(whole), _) => (0, whole),
        (None, Some(whole)) => (1, whole as u64),
        (None, None) => (2, number.as_f64().map_or(0, f64::to_bits)),
    }
}

impl<K, V> Clone for SharedMap<K, V> {
    fn clone(&self) -> Self {
        SharedMap {
            entries: self.entries.clone(),
        }
    }
}

impl<K: Ord + Clone, V: Clone + PartialEq> PartialEq for SharedMap<K, V> {
    fn eq(&self, other: &Self) -> bool {
        match (&self.entries, &other.entries) {
            (Some(ours), Some(theirs)) if Arc::ptr_eq(ours, theirs) => true,
            _ => self.len() == other.len() && self.iter().eq(other.iter()),
        }
    }
}

impl<K: Ord + Clone + Hash, V: Clone + Hash> Hash for SharedMap<K, V> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.len().hash(state);
        self.iter().for_each(|entry| entry.hash(state));
    }
}

impl<K: Ord + Clone + Debug, V: Clone + Debug> Debug for SharedMap<K, V> {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.debug_map().entries(self.iter()).finish()
    }
}

impl<K: Ord + Clone + Borrow<Q>, V: Clone, Q: ?Sized + Ord> Index<&Q> for SharedMap<K, V> {
    type Output = V;

    fn index(&self, key: &Q) -> &V {
        self.get(key).expect("no entry found for key")
    }
}

impl<K: Ord + Clone, V: Clone> Extend<(K, V)> for SharedMap<K, V> {
    fn extend<T: IntoIterator<Item = (K, V)>>(&mut self, entries: T) {
        let mut entries = entries.into_iter().peekable();
        if entries.peek().is_some() {
            let own = self.own();
            entries.for_each(|(key, value)| drop(own.insert(key, value)));
        }
    }
}

impl<K: Ord + Clone, V: Clone> FromIterator<(K, V)> for SharedMap<K, V> {
    fn from_iter<T: IntoIterator<Item = (K, V)>>(entries: T) -> Self {
        let entries = entries.into_iter();
        let mut map = SharedMap::with_capacity(entries.size_hint().0);
        map.extend(entries);
        map
    }
}

impl<K: Ord + Clone, V: Clone> IntoIterator for SharedMap<K, V> {
    type Item = (K, V);
    type IntoIter = IntoIter<K, V>;

    fn into_iter(self) -> IntoIter<K, V> {
        match self.entries.map(Arc::unwrap_or_clone) {
            None => IntoIter::Few(Vec::new().into_iter()),
            Some(Entries::Few(few)) => IntoIter::Few(few.into_iter()),
            Some(Entries::Many(many)) => IntoIter::Many(many.into_iter()),
        }
    }
}

pub enum Entry<'a, K, V> {
    Vacant(VacantEntry<'a, K, V>),
    Occupied(OccupiedEntry<'a, K, V>),
}

pub struct VacantEntry<'a, K, V> {
    map: &'a mut SharedMap<K, V>,
    key: K,
}

impl<'a, K: Ord + Clone, V: Clone> VacantEntry<'a, K, V> {
    pub fn key(&self) -> &K {
        &self.key
    }

    pub fn insert(self, value: V) -> &'a mut V {
        self.map.insert(self.key.clone(), value);
        self.map.get_mut(&self.key).expect("the entry just added")
    }
}

pub struct OccupiedEntry<'a, K, V> {
    map: &'a mut SharedMap<K, V>,
    key: K,
}

impl<'a, K: Ord + Clone, V: Clone> OccupiedEntry<'a, K, V> {
    pub fn key(&self) -> &K {
        &self.key
    }

    pub fn get(&self) -> &V {
        &self.map[&self.key]
    }

    pub fn get_mut(&mut self) -> &mut V {
        self.map.get_mut(&self.key).expect("an entry the map holds")
    }

    pub fn into_mut(self) -> &'a mut V {
        self.map.get_mut(&self.key).expect("an entry the map holds")
    }

    pub fn insert(&mut self, value: V) -> V {
        core::mem::replace(self.get_mut(), value)
    }

    pub fn remove(self) -> V {
        self.remove_entry().1
    }

    pub fn remove_entry(self) -> (K, V) {
        self.map.remove_entry(&self.key).expect("an entry the map holds")
    }
}

pub enum Iter<'a, K, V> {
    Few(slice::Iter<'a, (K, V)>),
    Many(btree_map::Iter<'a, K, V>),
}

impl<K, V> Clone for Iter<'_, K, V> {
    fn clone(&self) -> Self {
        match self {
            Iter::Few(few) => Iter::Few(few.clone()),
            Iter::Many(many) => Iter::Many(many.clone()),
        }
    }
}

pub enum IterMut<'a, K, V> {
    Few(slice::IterMut<'a, (K, V)>),
    Many(btree_map::IterMut<'a, K, V>),
}

pub enum IntoIter<K, V> {
    Few(vec::IntoIter<(K, V)>),
    Many(btree_map::IntoIter<K, V>),
}

pub struct Keys<'a, K, V>(Iter<'a, K, V>);
pub struct Values<'a, K, V>(Iter<'a, K, V>);
pub struct ValuesMut<'a, K, V>(IterMut<'a, K, V>);
pub struct IntoValues<K, V>(IntoIter<K, V>);

impl<K, V> Clone for Keys<'_, K, V> {
    fn clone(&self) -> Self {
        Keys(self.0.clone())
    }
}

impl<K, V> Clone for Values<'_, K, V> {
    fn clone(&self) -> Self {
        Values(self.0.clone())
    }
}

macro_rules! entries_iterator {
    ($name:ident [$($generics:tt)*] $item:ty, $of_few:expr) => {
        impl<$($generics)*> Iterator for $name<$($generics)*> {
            type Item = $item;

            #[inline]
            fn next(&mut self) -> Option<$item> {
                match self {
                    $name::Few(few) => few.next().map($of_few),
                    $name::Many(many) => many.next(),
                }
            }

            #[inline]
            fn size_hint(&self) -> (usize, Option<usize>) {
                match self {
                    $name::Few(few) => few.size_hint(),
                    $name::Many(many) => many.size_hint(),
                }
            }
        }

        impl<$($generics)*> DoubleEndedIterator for $name<$($generics)*> {
            #[inline]
            fn next_back(&mut self) -> Option<$item> {
                match self {
                    $name::Few(few) => few.next_back().map($of_few),
                    $name::Many(many) => many.next_back(),
                }
            }
        }

        iterator_traits!($name [$($generics)*]);
    };
}

macro_rules! part_iterator {
    ($name:ident [$($generics:tt)*] $item:ty, $part:expr) => {
        impl<$($generics)*> Iterator for $name<$($generics)*> {
            type Item = $item;

            #[inline]
            fn next(&mut self) -> Option<$item> {
                self.0.next().map($part)
            }

            #[inline]
            fn size_hint(&self) -> (usize, Option<usize>) {
                self.0.size_hint()
            }
        }

        impl<$($generics)*> DoubleEndedIterator for $name<$($generics)*> {
            #[inline]
            fn next_back(&mut self) -> Option<$item> {
                self.0.next_back().map($part)
            }
        }

        iterator_traits!($name [$($generics)*]);
    };
}

macro_rules! iterator_traits {
    ($name:ident [$($generics:tt)*]) => {
        impl<$($generics)*> ExactSizeIterator for $name<$($generics)*> {}

        impl<$($generics)*> Debug for $name<$($generics)*> {
            fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                write!(formatter, "{}({})", stringify!($name), self.len())
            }
        }
    };
}

entries_iterator!(Iter ['a, K, V] (&'a K, &'a V), |(key, value)| (key, value));
entries_iterator!(IterMut ['a, K, V] (&'a K, &'a mut V), |(key, value)| (&*key, value));
entries_iterator!(IntoIter [K, V] (K, V), |entry| entry);
part_iterator!(Keys ['a, K, V] &'a K, |(key, _)| key);
part_iterator!(Values ['a, K, V] &'a V, |(_, value)| value);
part_iterator!(ValuesMut ['a, K, V] &'a mut V, |(_, value)| value);
part_iterator!(IntoValues [K, V] V, |(_, value)| value);
