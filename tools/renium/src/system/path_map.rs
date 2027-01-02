//! A map by path that has its paths in the order of `Path` and finds one by
//! the bytes it is written with. `Path` compares two by taking both apart into
//! their names, which is most of what a lookup in a large project costs.

use std::borrow::Borrow;
use std::cmp::Ordering;
use std::collections::btree_map::{self, BTreeMap};
use std::fmt;
use std::marker::PhantomData;
use std::ops::{Bound, Index};
use std::path::{Path, PathBuf, is_separator};

use rayon::prelude::*;
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Clone)]
pub(crate) struct Key(PathBuf);

#[repr(transparent)]
struct Place(Path);

impl Place {
    fn of(path: &Path) -> &Self {
        // SAFETY: a `Place` is laid out as the `Path` it holds.
        unsafe { &*(std::ptr::from_ref(path) as *const Self) }
    }
}

impl Borrow<Place> for Key {
    fn borrow(&self) -> &Place {
        Place::of(&self.0)
    }
}

impl Ord for Place {
    fn cmp(&self, other: &Self) -> Ordering {
        in_order(&self.0, &other.0)
    }
}

impl PartialOrd for Place {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Place {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Place {}

impl Ord for Key {
    fn cmp(&self, other: &Self) -> Ordering {
        in_order(&self.0, &other.0)
    }
}

impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Key {}

/// How many bytes two paths begin with alike.
fn alike(left: &[u8], right: &[u8]) -> usize {
    let (words, others) = (left.as_chunks::<8>().0, right.as_chunks::<8>().0);
    for (at, (word, other)) in words.iter().zip(others).enumerate() {
        let unlike = u64::from_le_bytes(*word) ^ u64::from_le_bytes(*other);
        if unlike != 0 {
            return at * 8 + unlike.trailing_zeros() as usize / 8;
        }
    }
    let whole = words.len().min(others.len()) * 8;
    let rest = left[whole..].iter().zip(&right[whole..]);
    whole + rest.take_while(|(left, right)| left == right).count()
}

/// The order of `Path`. The first byte in which two paths differ tells it, but
/// where a name may begin or end there that `Path` leaves out or reads in
/// another way, as in `a//b` and `a/./b`: `Path` itself compares those.
pub(crate) fn in_order(left: &Path, right: &Path) -> Ordering {
    let [ours, its] = [left, right].map(|path| path.as_os_str().as_encoded_bytes());
    if cfg!(windows) && !has_like_prefix(ours, its) {
        return left.cmp(right);
    }
    let at = alike(ours, its);
    let last = ours[..at].iter().rev().find(|byte| **byte != b'.');
    let in_name = last.is_some_and(|byte| !parts(*byte));
    let plain = |byte: &u8| !parts(*byte) && *byte != b'.';
    let goes_on = |path: &[u8]| path.get(at + 1).is_some_and(plain);
    let names = |byte: &u8| match in_name {
        true => !parts(*byte),
        false => plain(byte),
    };
    match (ours.get(at), its.get(at)) {
        (None, None) => Ordering::Equal,
        (Some(our), Some(its)) if names(our) && names(its) => our.cmp(its),
        (Some(our), _) if in_name && !parts(*our) => Ordering::Greater,
        (_, Some(its)) if in_name && !parts(*its) => Ordering::Less,
        (Some(_), None) if in_name && goes_on(ours) => Ordering::Greater,
        (None, Some(_)) if in_name && goes_on(its) => Ordering::Less,
        _ => left.cmp(right),
    }
}

fn parts(byte: u8) -> bool {
    is_separator(byte as char)
}

/// Whether neither path begins with a drive or a share, or both with the root
/// of the same drive.
fn has_like_prefix(left: &[u8], right: &[u8]) -> bool {
    let is_drive = |path: &[u8]| path.get(1) == Some(&b':');
    let is_share = |path: &[u8]| path.len() > 1 && parts(path[0]) && parts(path[1]);
    if is_drive(left) && is_drive(right) {
        return left[0] == right[0] && [left, right].iter().all(|path| path.get(2) == Some(&b'\\'));
    }
    ![left, right]
        .iter()
        .any(|path| is_drive(path) || is_share(path))
}

pub(crate) struct PathMap<V>(BTreeMap<Key, V>);

type Of<'a, V> = (&'a Key, &'a V);
type OfMut<'a, V> = (&'a Key, &'a mut V);
type Paths<'a, V> = (&'a PathBuf, &'a V);
type PathsMut<'a, V> = (&'a PathBuf, &'a mut V);
pub(crate) type Iter<'a, V> =
    std::iter::Map<btree_map::Iter<'a, Key, V>, fn(Of<'a, V>) -> Paths<'a, V>>;
pub(crate) type IterMut<'a, V> =
    std::iter::Map<btree_map::IterMut<'a, Key, V>, fn(OfMut<'a, V>) -> PathsMut<'a, V>>;
pub(crate) type IntoIter<V> =
    std::iter::Map<btree_map::IntoIter<Key, V>, fn((Key, V)) -> (PathBuf, V)>;

impl<V> PathMap<V> {
    pub(crate) const fn new() -> Self {
        Self(BTreeMap::new())
    }

    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn get(&self, path: impl AsRef<Path>) -> Option<&V> {
        self.0.get(Place::of(path.as_ref()))
    }

    pub(crate) fn get_mut(&mut self, path: impl AsRef<Path>) -> Option<&mut V> {
        self.0.get_mut(Place::of(path.as_ref()))
    }

    pub(crate) fn get_key_value(&self, path: impl AsRef<Path>) -> Option<(&PathBuf, &V)> {
        let found = self.0.get_key_value(Place::of(path.as_ref()));
        found.map(|(path, value)| (&path.0, value))
    }

    pub(crate) fn contains_key(&self, path: impl AsRef<Path>) -> bool {
        self.0.contains_key(Place::of(path.as_ref()))
    }

    pub(crate) fn insert(&mut self, path: PathBuf, value: V) -> Option<V> {
        self.0.insert(Key(path), value)
    }

    pub(crate) fn remove(&mut self, path: impl AsRef<Path>) -> Option<V> {
        self.0.remove(Place::of(path.as_ref()))
    }

    pub(crate) fn remove_entry(&mut self, path: impl AsRef<Path>) -> Option<(PathBuf, V)> {
        let removed = self.0.remove_entry(Place::of(path.as_ref()));
        removed.map(|(path, value)| (path.0, value))
    }

    /// Takes the entries out that go.
    pub(crate) fn extract_if(&mut self, mut goes: impl FnMut(&PathBuf, &mut V) -> bool) -> Self {
        let gone = self.0.extract_if(.., |path, value| goes(&path.0, value));
        Self(gone.collect())
    }

    pub(crate) fn or_insert(&mut self, path: PathBuf, value: V) -> &mut V {
        self.or_insert_with(path, || value)
    }

    /// The value at `path`, which `make` gives where there is none.
    pub(crate) fn or_insert_with(&mut self, path: PathBuf, make: impl FnOnce() -> V) -> &mut V {
        self.0.entry(Key(path)).or_insert_with(make)
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }

    /// Takes all entries of `other`, whose value stays where both have one.
    pub(crate) fn append(&mut self, other: &mut Self) {
        self.0.append(&mut other.0);
    }

    pub(crate) fn retain(&mut self, mut stays: impl FnMut(&PathBuf, &mut V) -> bool) {
        self.0.retain(|path, value| stays(&path.0, value));
    }

    /// What stands at `path` and below it: the paths go by their names, so
    /// those below one follow it.
    pub(crate) fn at_and_below<'a>(
        &'a self,
        path: &'a Path,
    ) -> impl Iterator<Item = (&'a PathBuf, &'a V)> {
        self.follow(path, Bound::Included(path))
    }

    /// What stands below `folder`.
    pub(crate) fn below<'a>(
        &'a self,
        folder: &'a Path,
    ) -> impl Iterator<Item = (&'a PathBuf, &'a V)> {
        self.follow(folder, Bound::Excluded(folder))
    }

    fn follow<'a>(
        &'a self,
        path: &'a Path,
        from: Bound<&'a Path>,
    ) -> impl Iterator<Item = (&'a PathBuf, &'a V)> {
        let after = (self.0).range::<Place, _>((from.map(Place::of), Bound::Unbounded));
        after
            .map(|(at, value)| (&at.0, value))
            .take_while(move |(at, _)| at.starts_with(path))
    }

    /// Each path of either map once, in order, with what the two have there.
    pub(crate) fn beside<'a>(
        &'a self,
        other: &'a Self,
    ) -> impl Iterator<Item = (&'a PathBuf, [Option<&'a V>; 2])> {
        self.beside_of(other)
            .map(|(path, ours, its)| (path, [ours, its]))
    }

    /// `beside` a map of something else.
    pub(crate) fn beside_of<'a, W>(
        &'a self,
        other: &'a PathMap<W>,
    ) -> impl Iterator<Item = (&'a PathBuf, Option<&'a V>, Option<&'a W>)> {
        let (mut ours, mut its) = (self.0.iter().peekable(), other.0.iter().peekable());
        std::iter::from_fn(move || {
            let order = match (ours.peek(), its.peek()) {
                (Some((our, _)), Some((its, _))) => our.cmp(its),
                (Some(_), None) => Ordering::Less,
                (None, _) => Ordering::Greater,
            };
            let ours = ours.next_if(|_| order.is_le());
            let its = its.next_if(|_| order.is_ge());
            let path = ours.map(|(path, _)| path);
            let path = path.or_else(|| its.map(|(path, _)| path))?;
            let ours = ours.map(|(_, value)| value);
            Some((&path.0, ours, its.map(|(_, value)| value)))
        })
    }

    /// The paths at which this and `other` differ, in order.
    pub(crate) fn unlike<'a>(&'a self, other: &'a Self) -> impl Iterator<Item = &'a PathBuf>
    where
        V: PartialEq,
    {
        (self.beside(other))
            .filter(|(_, [ours, its])| ours != its)
            .map(|(path, _)| path)
    }

    pub(crate) fn iter(&self) -> Iter<'_, V> {
        self.0.iter().map(|(path, value)| (&path.0, value))
    }

    pub(crate) fn iter_mut(&mut self) -> IterMut<'_, V> {
        self.0.iter_mut().map(|(path, value)| (&path.0, value))
    }

    pub(crate) fn keys(
        &self,
    ) -> impl DoubleEndedIterator<Item = &PathBuf> + ExactSizeIterator + Clone {
        self.0.keys().map(|path| &path.0)
    }

    pub(crate) fn into_keys(self) -> impl DoubleEndedIterator<Item = PathBuf> {
        self.0.into_keys().map(|path| path.0)
    }

    pub(crate) fn values(&self) -> btree_map::Values<'_, Key, V> {
        self.0.values()
    }

    pub(crate) fn values_mut(&mut self) -> btree_map::ValuesMut<'_, Key, V> {
        self.0.values_mut()
    }
}

/// Each path of any of `maps` once, in order, with what each has there.
pub(crate) fn together<'a, V, const N: usize>(
    maps: [&'a PathMap<V>; N],
) -> impl Iterator<Item = (&'a PathBuf, [Option<&'a V>; N])> {
    let mut sides = maps.map(|map| map.0.iter().peekable());
    std::iter::from_fn(move || {
        let next = sides.iter_mut().filter_map(|side| Some(side.peek()?.0));
        let first = next.min()?;
        let is_first = |(path, _): &Of<'a, V>| std::ptr::eq(*path, first) || *path == first;
        let held = sides.each_mut().map(|side| Some(side.next_if(is_first)?.1));
        Some((&first.0, held))
    })
}

impl<V> Default for PathMap<V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<V: Clone> Clone for PathMap<V> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<V: PartialEq> PartialEq for PathMap<V> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl<V: Eq> Eq for PathMap<V> {}

impl<V: fmt::Debug> fmt::Debug for PathMap<V> {
    fn fmt(&self, to: &mut fmt::Formatter<'_>) -> fmt::Result {
        to.debug_map().entries(self).finish()
    }
}

impl<V> Extend<(PathBuf, V)> for PathMap<V> {
    fn extend<I: IntoIterator<Item = (PathBuf, V)>>(&mut self, entries: I) {
        let entries = entries.into_iter();
        self.0
            .extend(entries.map(|(path, value)| (Key(path), value)));
    }
}

impl<V> FromIterator<(PathBuf, V)> for PathMap<V> {
    fn from_iter<I: IntoIterator<Item = (PathBuf, V)>>(entries: I) -> Self {
        let entries = entries.into_iter();
        Self(entries.map(|(path, value)| (Key(path), value)).collect())
    }
}

impl<V, const N: usize> From<[(PathBuf, V); N]> for PathMap<V> {
    fn from(entries: [(PathBuf, V); N]) -> Self {
        entries.into_iter().collect()
    }
}

impl<V> IntoIterator for PathMap<V> {
    type Item = (PathBuf, V);
    type IntoIter = IntoIter<V>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter().map(|(path, value)| (path.0, value))
    }
}

impl<'a, V> IntoIterator for &'a PathMap<V> {
    type Item = (&'a PathBuf, &'a V);
    type IntoIter = Iter<'a, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, V> IntoIterator for &'a mut PathMap<V> {
    type Item = (&'a PathBuf, &'a mut V);
    type IntoIter = IterMut<'a, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl<V: Send> FromParallelIterator<(PathBuf, V)> for PathMap<V> {
    fn from_par_iter<I: IntoParallelIterator<Item = (PathBuf, V)>>(entries: I) -> Self {
        let entries = entries.into_par_iter().collect::<Vec<_>>();
        entries.into_iter().collect()
    }
}

impl<V: Send> IntoParallelIterator for PathMap<V> {
    type Item = (PathBuf, V);
    type Iter = rayon::vec::IntoIter<Self::Item>;

    fn into_par_iter(self) -> Self::Iter {
        self.into_iter().collect::<Vec<_>>().into_par_iter()
    }
}

impl<'a, V: Sync> IntoParallelIterator for &'a PathMap<V> {
    type Item = (&'a PathBuf, &'a V);
    type Iter = rayon::vec::IntoIter<Self::Item>;

    fn into_par_iter(self) -> Self::Iter {
        self.iter().collect::<Vec<_>>().into_par_iter()
    }
}

impl<'a, V: Send> IntoParallelIterator for &'a mut PathMap<V> {
    type Item = (&'a PathBuf, &'a mut V);
    type Iter = rayon::vec::IntoIter<Self::Item>;

    fn into_par_iter(self) -> Self::Iter {
        self.iter_mut().collect::<Vec<_>>().into_par_iter()
    }
}

impl<V, P: AsRef<Path>> Index<P> for PathMap<V> {
    type Output = V;

    fn index(&self, path: P) -> &V {
        self.get(path).expect("the path is in the map")
    }
}

impl<V: Serialize> Serialize for PathMap<V> {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        to.collect_map(self)
    }
}

impl<'de, V: Deserialize<'de>> Deserialize<'de> for PathMap<V> {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Entries<V>(PhantomData<V>);
        impl<'de, V: Deserialize<'de>> Visitor<'de> for Entries<V> {
            type Value = PathMap<V>;
            fn expecting(&self, to: &mut fmt::Formatter) -> fmt::Result {
                to.write_str("a map by path")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<PathMap<V>, A::Error> {
                std::iter::from_fn(|| map.next_entry().transpose()).collect()
            }
        }
        from.deserialize_map(Entries(PhantomData))
    }
}

#[test]
fn paths_stand_in_the_order_of_path() {
    let letters = ["a", "b", ".", "-", "/", "\\", ":"];
    let mut paths = vec![String::new()];
    let mut last = paths.clone();
    for _ in 0..4 {
        let longer = last
            .iter()
            .flat_map(|path| letters.map(|letter| path.clone() + letter));
        last = longer.collect();
        paths.extend_from_slice(&last);
    }
    let beside = [
        "src/a b/x.luau",
        "src/a.luau",
        "src/a/x.luau",
        "src/a/x.server.luau",
    ];
    paths.extend(beside.map(str::to_string));
    paths.extend(beside.map(|path| format!("C:\\{path}")));
    let unlike = paths.par_iter().find_map_any(|left| {
        let left = Path::new(left);
        let mut others = paths.iter().map(Path::new);
        others
            .find(|right| in_order(left, right) != left.cmp(right))
            .map(|right| (left, right))
    });
    assert_eq!(unlike, None);

    let [twice, once, other] = ["a//b", "a/b", "a/c"].map(Path::new);
    assert!(Place::of(twice) == Place::of(once) && Place::of(once) < Place::of(other));
    let [once, other] = [once, other].map(|path| Key(path.into()));
    assert!(once < other);
    let one = PathMap::from([(PathBuf::from("a"), 1)]);
    assert_eq!(format!("{one:?}"), r#"{"a": 1}"#);

    let map = PathMap::from(["a/b", "a", "a.b"].map(|path| (PathBuf::from(path), path)));
    assert_eq!(
        map.values().copied().collect::<Vec<_>>(),
        ["a", "a/b", "a.b"]
    );
    assert_eq!(map.get("a//b"), Some(&"a/b"));
    assert_eq!(map.at_and_below(Path::new("a")).count(), 2);
    assert_eq!(map.below(Path::new("a")).count(), 1);
    let other = PathMap::from(["a", "a/c", "b"].map(|path| (PathBuf::from(path), path)));
    let beside = map
        .beside(&other)
        .map(|(_, sides)| sides.map(|side| side.copied()));
    let sides = [
        [Some("a"), Some("a")],
        [Some("a/b"), None],
        [None, Some("a/c")],
        [Some("a.b"), None],
        [None, Some("b")],
    ];
    assert_eq!(beside.collect::<Vec<_>>(), sides);
    let three = together([&map, &other, &map]);
    let three = three.map(|(_, [first, second, _])| [first, second].map(|side| side.copied()));
    assert_eq!(three.collect::<Vec<_>>(), sides);
    let unlike = map.unlike(&other).map(|path| path.to_str().unwrap());
    assert_eq!(unlike.collect::<Vec<_>>(), ["a/b", "a/c", "a.b", "b"]);
}
