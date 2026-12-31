//! Contains an API to get a Roblox reflection database using the types
//! from [`rbx_reflection`]. This crate embeds a database for this purpose.
//!
//! What a newer Studio has is read from a file beside it, [`Additions`] as
//! MessagePack, whose path the program names with [`add_from`]. Nothing of it
//! replaces what the embedded database says.
pub mod dump;

use rbx_reflection::{EnumDescriptor, PropertyKind, PropertySerialization, ReflectionDatabase};
use serde::{Deserialize, Serialize};

use std::{
    collections::HashMap,
    fmt, fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicPtr, Ordering},
        LazyLock, OnceLock,
    },
};

static ENCODED_DATABASE: &[u8] = include_bytes!("../database.msgpack");

static ADDED_FROM: OnceLock<PathBuf> = OnceLock::new();

/// The one in use. It stays when another takes its place, for those who still
/// read it.
static CURRENT: LazyLock<AtomicPtr<Current>> = LazyLock::new(|| AtomicPtr::new(read_current()));

struct Current {
    database: ReflectionDatabase<'static>,
    additions: Option<Additions<'static>>,
}

/// What a newer Studio has and the embedded database lacks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Additions<'a> {
    /// Its new classes, and what is new in the others.
    #[serde(borrow)]
    pub database: ReflectionDatabase<'a>,
    /// Its new methods, events and callbacks, as [`dump::members`] writes them.
    pub members: &'a str,
}

impl Additions<'_> {
    pub fn to_bytes(&self) -> Result<Vec<u8>, rmp_serde::encode::Error> {
        rmp_serde::to_vec(self)
    }
}

/// Decodes the locally bundled [`ReflectionDatabase`]. This database may or may
/// not be up to date, but it will always exist.
pub fn bundled() -> ReflectionDatabase<'static> {
    log::debug!("Loading bundled reflection database");
    rmp_serde::decode::from_slice(ENCODED_DATABASE)
        .unwrap_or_else(|e| panic!("could not decode reflection database because: {}", e))
}

fn read_current() -> *mut Current {
    let mut database = bundled();
    let bytes = ADDED_FROM.get().and_then(|path| fs::read(path).ok());
    let additions = bytes.and_then(|bytes| rmp_serde::from_slice::<Additions>(bytes.leak()).ok());
    let additions = additions.filter(|new| new.database.version > database.version);
    if let Some(new) = &additions {
        add(&mut database, new.database.clone());
    }
    Box::into_raw(Box::new(Current {
        database,
        additions,
    }))
}

fn current() -> &'static Current {
    // SAFETY: the pointer comes from a box that is never freed.
    unsafe { &*CURRENT.load(Ordering::Acquire) }
}

/// Names the file with the [`Additions`]. It has to come before the first
/// [`get`].
pub fn add_from(path: PathBuf) {
    let _ = ADDED_FROM.set(path);
}

/// Reads the file with the [`Additions`] again. Who took a database before
/// keeps that one.
pub fn reload() {
    CURRENT.store(read_current(), Ordering::Release);
}

/// What [`get`] may fail with. The embedded database always reads.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Error;

impl std::error::Error for Error {}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("could not read the reflection database")
    }
}

/// The embedded [`ReflectionDatabase`] and what a newer Studio added to it.
pub fn get() -> Result<&'static ReflectionDatabase<'static>, Error> {
    Ok(&current().database)
}

/// What a newer Studio added.
pub fn additions() -> Option<&'static Additions<'static>> {
    current().additions.as_ref()
}

/// The version of Studio that the file with the [`Additions`] is of.
pub fn kept_version() -> Option<[u32; 4]> {
    let bytes = fs::read(ADDED_FROM.get()?).ok()?;
    let kept = rmp_serde::from_slice::<Additions>(&bytes).ok()?;
    Some(kept.database.version)
}

/// Adds the classes, properties, default values and enum items that `database`
/// lacks. An item with the number of a known one is only another name for it.
pub fn add<'a>(database: &mut ReflectionDatabase<'a>, new: ReflectionDatabase<'a>) {
    database.version = new.version;
    for (name, class) in new.classes {
        let Some(known) = database.classes.get_mut(name) else {
            database.classes.insert(name, class);
            continue;
        };
        for (name, property) in class.properties {
            let Some(known) = known.properties.get_mut(name) else {
                known.properties.insert(name, property);
                continue;
            };
            if is_saved_now(&known.kind, &property.kind) {
                known.kind = property.kind;
            }
        }
        for (name, value) in class.default_properties {
            known.default_properties.entry(name).or_insert(value);
        }
    }
    for (name, new) in new.enums {
        let known = (database.enums.entry(name)).or_insert_with(|| EnumDescriptor::new(name));
        add_items(&mut known.items, new.items);
    }
}

fn add_items<'a>(known: &mut HashMap<&'a str, u32>, new: HashMap<&'a str, u32>) {
    let numbers = known.values().copied().collect::<Vec<_>>();
    for (name, number) in new {
        if !numbers.contains(&number) {
            known.entry(name).or_insert(number);
        }
    }
}

/// Whether a property that was not saved got another that saves it.
fn is_saved_now(known: &PropertyKind, new: &PropertyKind) -> bool {
    use PropertySerialization::{DoesNotSerialize, SerializesAs};
    matches!(
        (known, new),
        (
            PropertyKind::Canonical {
                serialization: DoesNotSerialize
            },
            PropertyKind::Canonical {
                serialization: SerializesAs(_)
            },
        )
    )
}

/// What `newer` has and `known` lacks, for [`add`].
pub fn additions_to<'a>(
    known: &ReflectionDatabase,
    mut newer: ReflectionDatabase<'a>,
) -> ReflectionDatabase<'a> {
    newer.classes.retain(|name, class| {
        let Some(known) = known.classes.get(name) else {
            return true;
        };
        class.properties.retain(|name, property| {
            (known.properties.get(name)).is_none_or(|held| is_saved_now(&held.kind, &property.kind))
        });
        let properties = &class.properties;
        class
            .default_properties
            .retain(|name, _| properties.contains_key(name));
        !properties.is_empty()
    });
    newer.enums.retain(|name, new| {
        let Some(known) = known.enums.get(name) else {
            return true;
        };
        new.items
            .retain(|_, number| !known.items.values().any(|held| held == number));
        !new.items.is_empty()
    });
    newer
}

#[cfg(test)]
mod test {
    use rbx_reflection::ClassDescriptor;

    use super::*;

    #[test]
    fn decodes() {
        let _database = bundled();
    }

    #[test]
    fn superclasses_iter_test() {
        let database = bundled();
        let part_class_descriptor = database.classes.get("Part");
        let mut iter = database.superclasses_iter(part_class_descriptor.unwrap());
        fn class_descriptor_eq(lhs: Option<&ClassDescriptor>, rhs: Option<&ClassDescriptor>) {
            let eq = match (lhs, rhs) {
                (Some(lhs), Some(rhs)) => lhs.name == rhs.name,
                (None, None) => true,
                _ => false,
            };
            assert!(eq, "{:?} != {:?}", lhs, rhs);
        }

        class_descriptor_eq(iter.next(), part_class_descriptor);

        let mut current_class_descriptor = part_class_descriptor.unwrap();
        while let Some(superclass) = current_class_descriptor.superclass {
            let superclass_descriptor = database.classes.get(superclass);
            class_descriptor_eq(iter.next(), superclass_descriptor);
            current_class_descriptor = superclass_descriptor.unwrap();
        }

        class_descriptor_eq(iter.next(), None);
    }

    #[test]
    fn has_superclass_test() {
        let database = bundled();
        let part_class_descriptor = database.classes.get("Part").unwrap();
        let instance_class_descriptor = database.classes.get("Instance").unwrap();
        assert!(database.has_superclass(part_class_descriptor, instance_class_descriptor));
        assert!(!database.has_superclass(instance_class_descriptor, part_class_descriptor));
    }
}
