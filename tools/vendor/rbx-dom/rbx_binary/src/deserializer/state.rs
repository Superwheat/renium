use std::{
    collections::VecDeque,
    convert::TryInto,
    io::{self, Read},
    sync::{Arc, Mutex},
};

use ahash::{HashMap, HashMapExt, HashSet, HashSetExt};
use rayon::prelude::*;
use rbx_dom_weak::{
    types::{
        Attributes, Axes, BinaryString, BrickColor, CFrame, Color3, Color3uint8, ColorSequence,
        ColorSequenceKeypoint, Content, ContentId, CustomPhysicalProperties, Enum, Faces, Font,
        FontStyle, FontWeight, MaterialColors, Matrix3, NetAssetRef, NumberRange, NumberSequence,
        NumberSequenceKeypoint, PhysicalProperties, Ray, Rect, Ref, SecurityCapabilities,
        SharedString, Tags, UDim, UDim2, UniqueId, Variant, VariantType, Vector2, Vector3,
        Vector3int16,
    },
    InstanceBuilder, Ustr, WeakDom,
};
use rbx_reflection::{ClassDescriptor, PropertyKind, PropertySerialization, ReflectionDatabase};

use crate::{
    chunk::{Chunk, RawChunk, StructureChunk},
    core::{find_property_descriptors, RbxReadExt},
    types::{Type, SESSION_CONTENT},
};

use super::{
    error::InnerError, header::FileHeader, Deserializer, FlatDom, FlatInstance, SparseDom,
};

pub(super) struct DeserializerState<'db, R> {
    /// The user-provided configuration that we should use.
    deserializer: &'db Deserializer<'db>,

    /// The input data encoded as a binary model.
    input: R,

    /// How many instances the file header gives, which may be wrong.
    claimed_instances: usize,

    /// The tree that instances should be written into. Eventually returned to
    /// the user.
    tree: WeakDom,

    /// The metadata contained in the file, which affects how some constructs
    /// are interpreted by Roblox.
    metadata: HashMap<String, String>,

    /// The SharedStrings contained in the file, if any, in the order that they
    /// appear in the file.
    shared_strings: Arc<Vec<SharedString>>,

    /// All of the instance types described by the file so far.
    /// The index is the type_id.
    type_infos: HashMap<u32, TypeInfo<'db>>,

    /// Key into `instances`.  Contains a Ref to sidestep
    /// mutable + immutable aliasing when reading Content and Ref properties.
    instance_key_by_ref: Arc<InstanceKeyLookup>,

    /// All of the instances known by the deserializer.
    instances: Vec<Instance>,

    /// Referents for all of the instances with no parent, in order they appear
    /// in the file.
    root_instances: Vec<(i32, usize)>,

    /// Contains a set of unknown type IDs that we've encountered so far while
    /// deserializing this file. We use this map in order to ensure we only
    /// print one warning per unknown type ID when deserializing a file.
    unknown_type_ids: Arc<Mutex<HashSet<u8>>>,
    flat: bool,
}

/// Represents a unique instance class. Binary models define all their instance
/// types up front and give them a short u32 identifier.
#[derive(Clone)]
struct TypeInfo<'db> {
    /// The common name for this type like `Folder` or `UserInputService`.
    type_name: Ustr,

    /// A slice of `instances` which contains every instance of this class.
    instances: core::ops::Range<usize>,

    /// A reference to the type's class descriptor from rbx_reflection, if this
    /// is a known class.
    class_descriptor: Option<&'db ClassDescriptor<'db>>,

    /// The canonical properties, in lower case, whose values are read, or all
    /// of them.
    wanted: Option<std::collections::HashSet<String>>,

    /// The canonical properties whose values have been read.
    read: HashSet<Ustr>,
}

/// A key into an array of instances which also contains the instance ref
/// to sidestep mutable + immutable aliasing.
#[derive(Clone, Copy)]
struct InstanceKey {
    key: usize,
    referent: Ref,
}

struct InstanceKeyLookup {
    dense: Option<Vec<Option<InstanceKey>>>,
    sparse: HashMap<i32, InstanceKey>,
}

impl InstanceKeyLookup {
    fn new(dense: bool) -> Self {
        Self {
            dense: dense.then(Vec::new),
            sparse: HashMap::new(),
        }
    }

    fn make_room(&mut self, room: usize) {
        let Some(dense) = &mut self.dense else {
            return self.sparse.reserve(room - self.sparse.len());
        };
        dense.reserve_exact(room - dense.len());
        dense.resize(room, None);
        for (referent, key) in core::mem::take(&mut self.sparse) {
            self.insert(referent, key);
        }
    }

    fn insert(&mut self, referent: i32, key: InstanceKey) -> Option<InstanceKey> {
        if referent >= 0 {
            if let Some(slot) = self
                .dense
                .as_mut()
                .and_then(|entries| entries.get_mut(referent as usize))
            {
                return slot.replace(key);
            }
        }
        self.sparse.insert(referent, key)
    }

    fn get(&self, referent: &i32) -> Option<&InstanceKey> {
        if *referent >= 0 {
            if let Some(key) = self
                .dense
                .as_ref()
                .and_then(|entries| entries.get(*referent as usize))
                .and_then(Option::as_ref)
            {
                return Some(key);
            }
        }
        self.sparse.get(referent)
    }

    fn remove(&mut self, referent: &i32) -> Option<InstanceKey> {
        if *referent >= 0 {
            if let Some(slot) = self
                .dense
                .as_mut()
                .and_then(|entries| entries.get_mut(*referent as usize))
            {
                return slot.take();
            }
        }
        self.sparse.remove(referent)
    }
}

/// Contains all the information we need to gather in order to construct an
/// instance. Incrementally built up by the deserializer as we decode different
/// chunks.
struct Instance {
    /// A work-in-progress builder that will be used to construct this instance.
    builder: InstanceBuilder,

    /// Document-defined IDs for the children of this instance.
    children: Vec<(i32, usize)>,
    has_name: bool,
    record_elided_defaults: bool,
    elided_defaults: Vec<Ustr>,

    /// Whether `Deserializer::keep_below` leaves this instance its listed
    /// properties alone.
    bare: bool,

    /// Whether the PRNT chunk has given this instance its parent.
    placed: bool,
}

struct FlatPropChunk {
    index: usize,
    data: Vec<u8>,
}

struct FlatTypeDecodeJob<'db> {
    type_id: u32,
    type_info: TypeInfo<'db>,
    instances: Vec<Instance>,
    chunks: Vec<FlatPropChunk>,
    error: Option<(usize, InnerError)>,
}

/// Properties may be serialized under different names or types than
/// they ultimately should have in the DOM. CanonicalProperty
/// represents the "proper" name and type of a property, and possibly
/// contains a migration for some properties Roblox has replaced with
/// others (like Font, which has been superceded by FontFace).
#[derive(Debug)]
struct CanonicalProperty<'db> {
    name: Ustr,
    is_known: bool,
    ty: VariantType,
    migration: Option<&'db PropertySerialization<'db>>,
    default_value: Option<&'db Variant>,
    migration_default_values: Vec<(Ustr, &'db Variant)>,

    /// Whether an instance that is `bare` keeps this property.
    kept_bare: bool,
}

fn find_canonical_property<'de>(
    database: &'de ReflectionDatabase,
    binary_type: Type,
    class_descriptor: Option<&'de ClassDescriptor<'de>>,
    prop_name: &str,
) -> Option<CanonicalProperty<'de>> {
    match find_property_descriptors(database, class_descriptor, prop_name) {
        Some((_, descriptors)) => {
            // If this descriptor is known but wasn't supposed to be
            // serialized, we should skip it.
            //
            // On 2021-09-07 (v494), BasePart.MaterialVariant was added as a
            // serializable Referent property. It was removed soon after, on
            // 2021-10-12 (v499). Any models saved during that period have
            // BasePart.MaterialVariant present.
            //
            // On 2022-03-08 (v517), BasePart.MaterialVariant was
            // reintroduced as a string property that does not serialize. It
            // serializes as MaterialVariantSerialized.
            //
            // In case we run into a model serialized during that period, or
            // this happens again, we need to make sure that the name we
            // found is the one that's supposed to serialize.
            if let PropertyKind::Canonical { serialization } = &descriptors.canonical.kind {
                if matches!(serialization, PropertySerialization::DoesNotSerialize) {
                    log::debug!(
                        "Skipping property {} as it is canonical and should not serialize.",
                        descriptors.canonical.name
                    );
                    return None;
                }
            }

            // TODO: Do we need an additional fix here?
            let canonical_name = descriptors.canonical.name;
            let canonical_type = descriptors.canonical.data_type.ty();
            let migration = match &descriptors.canonical.kind {
                PropertyKind::Canonical {
                    serialization: migration @ PropertySerialization::Migrate(_),
                } => Some(migration),
                _ => None,
            };

            log::trace!(
                "Known prop, canonical name {canonical_name} and type {canonical_type:?}, with {migration:?} migration",
            );

            Some(CanonicalProperty {
                name: canonical_name.into(),
                is_known: true,
                ty: canonical_type,
                migration,
                default_value: None,
                migration_default_values: Vec::new(),
                kept_bare: true,
            })
        }
        None => {
            let canonical_type = match binary_type.to_default_rbx_type() {
                Some(rbx_type) => rbx_type,
                None => {
                    log::warn!("Unsupported prop type {binary_type:?}, skipping property");
                    return None;
                }
            };

            log::trace!("Unknown prop, using type {canonical_type:?}");

            Some(CanonicalProperty {
                name: prop_name.into(),
                is_known: false,
                ty: canonical_type,
                migration: None,
                default_value: None,
                migration_default_values: Vec::new(),
                kept_bare: true,
            })
        }
    }
}

fn populate_canonical_property_defaults<'db>(
    database: &'db ReflectionDatabase,
    class_descriptor: Option<&'db ClassDescriptor<'db>>,
    property: &mut CanonicalProperty<'db>,
) {
    if property.migration.is_none() {
        property.default_value = class_descriptor
            .and_then(|class| database.find_default_property(class, property.name.as_str()));
        return;
    }
    property.migration_default_values = property
        .migration
        .and_then(|serialization| match serialization {
            PropertySerialization::Migrate(migration) => Some(
                migration
                    .new_property_names()
                    .iter()
                    .filter_map(|name| {
                        class_descriptor
                            .and_then(|class| database.find_default_property(class, name))
                            .map(|value| ((*name).into(), value))
                    })
                    .collect(),
            ),
            _ => None,
        })
        .unwrap_or_default();
}

// PartialEq alone would erase signed zero. Unknown/composite floating types
// stay explicit; adding a Variant never silently broadens the optimization.
fn exact_default(value: &Variant, default: &Variant) -> bool {
    if value != default {
        return false;
    }
    let vector = |v: &Vector3| [v.x.to_bits(), v.y.to_bits(), v.z.to_bits()];
    let frame = |v: &CFrame| {
        [
            vector(&v.position),
            vector(&v.orientation.x),
            vector(&v.orientation.y),
            vector(&v.orientation.z),
        ]
    };
    match (value, default) {
        (Variant::Float32(a), Variant::Float32(b)) => a.to_bits() == b.to_bits(),
        (Variant::Float64(a), Variant::Float64(b)) => a.to_bits() == b.to_bits(),
        (Variant::Vector2(a), Variant::Vector2(b)) => {
            [a.x.to_bits(), a.y.to_bits()] == [b.x.to_bits(), b.y.to_bits()]
        }
        (Variant::Vector3(a), Variant::Vector3(b)) => vector(a) == vector(b),
        (Variant::Color3(a), Variant::Color3(b)) => {
            [a.r.to_bits(), a.g.to_bits(), a.b.to_bits()]
                == [b.r.to_bits(), b.g.to_bits(), b.b.to_bits()]
        }
        (Variant::UDim(a), Variant::UDim(b)) => a.scale.to_bits() == b.scale.to_bits(),
        (Variant::UDim2(a), Variant::UDim2(b)) => {
            [a.x.scale.to_bits(), a.y.scale.to_bits()] == [b.x.scale.to_bits(), b.y.scale.to_bits()]
        }
        (Variant::CFrame(a), Variant::CFrame(b)) => frame(a) == frame(b),
        (Variant::OptionalCFrame(Some(a)), Variant::OptionalCFrame(Some(b))) => {
            frame(a) == frame(b)
        }
        (Variant::OptionalCFrame(None), _)
        | (Variant::PhysicalProperties(PhysicalProperties::Default), _) => true,
        (Variant::Attributes(a), _) => a.is_empty(),
        (
            Variant::Axes(_)
            | Variant::BinaryString(_)
            | Variant::Bool(_)
            | Variant::BrickColor(_)
            | Variant::Color3uint8(_)
            | Variant::ContentId(_)
            | Variant::Enum(_)
            | Variant::Faces(_)
            | Variant::Int32(_)
            | Variant::Int64(_)
            | Variant::Ref(_)
            | Variant::SharedString(_)
            | Variant::String(_)
            | Variant::Tags(_)
            | Variant::Font(_)
            | Variant::UniqueId(_)
            | Variant::MaterialColors(_)
            | Variant::SecurityCapabilities(_)
            | Variant::EnumItem(_)
            | Variant::Content(_)
            | Variant::NetAssetRef(_)
            | Variant::Vector2int16(_)
            | Variant::Vector3int16(_),
            _,
        ) => true,
        _ => false,
    }
}

fn add_property(instance: &mut Instance, canonical_property: &CanonicalProperty, value: Variant) {
    if instance.bare && !canonical_property.kept_bare {
        return;
    }
    if let Some(PropertySerialization::Migrate(migration)) = canonical_property.migration {
        let old_property_name = canonical_property.name;
        match migration.perform(&value) {
            Ok(new_value) => {
                for &new_property_name in migration.new_property_names() {
                    if !instance.record_elided_defaults
                        && canonical_property.migration_default_values.iter().any(
                            |(name, value)| {
                                name.as_str() == new_property_name
                                    && exact_default(&new_value, value)
                            },
                        )
                    {
                        continue;
                    }
                    if !instance.builder.has_property(new_property_name) {
                        log::trace!(
                            "Attempting to migrate property {old_property_name} to {new_property_name}"
                        );

                        instance
                            .builder
                            .add_property(new_property_name, new_value.clone());
                    }
                }
            }

            Err(e) => {
                log::warn!("Failed to migrate property {old_property_name} because: {e}");
            }
        };
    } else {
        let default = canonical_property.default_value;
        let elide = default.is_some_and(|default| {
            (!instance.record_elided_defaults || default.ty() == canonical_property.ty)
                && exact_default(&value, default)
        });
        if elide {
            if instance.record_elided_defaults {
                instance.elided_defaults.push(canonical_property.name);
            }
            return;
        }
        instance
            .builder
            .add_property(canonical_property.name, value)
    }
}

impl<'db, R: Read> DeserializerState<'db, R> {
    pub(super) fn new(
        deserializer: &'db Deserializer<'db>,
        mut input: R,
        flat: bool,
    ) -> Result<Self, InnerError> {
        let header = FileHeader::decode(&mut input)?;

        Ok(DeserializerState {
            deserializer,
            input,
            claimed_instances: header.num_instances as usize,
            tree: WeakDom::new(InstanceBuilder::new("DataModel")),
            metadata: HashMap::new(),
            shared_strings: Arc::new(Vec::new()),
            type_infos: HashMap::with_capacity((header.num_types as usize).min(1 << 12)),
            instance_key_by_ref: Arc::new(InstanceKeyLookup::new(flat)),
            instances: Vec::new(),
            root_instances: Vec::new(),
            unknown_type_ids: Arc::new(Mutex::new(HashSet::new())),
            flat,
        })
    }

    pub(super) fn next_chunk(&mut self) -> Result<Chunk, InnerError> {
        Ok(Chunk::decode(&mut self.input)?)
    }

    pub(super) fn next_raw_chunk(&mut self) -> Result<RawChunk, InnerError> {
        Ok(Chunk::read_raw(&mut self.input)?)
    }

    pub(super) fn next_structure_raw_chunk(
        &mut self,
        scratch_raw: &mut Vec<u8>,
        scratch_out: &mut Vec<u8>,
    ) -> Result<StructureChunk, InnerError> {
        Ok(Chunk::read_structure_raw(
            &mut self.input,
            scratch_raw,
            scratch_out,
        )?)
    }
    #[profiling::function]
    pub(super) fn decode_meta_chunk(&mut self, mut chunk: &[u8]) -> Result<(), InnerError> {
        let len = chunk.read_le_u32()?;

        for _ in 0..len {
            let key = chunk.read_string()?;
            let value = chunk.read_string()?;

            self.metadata.insert(key, value);
        }

        Ok(())
    }

    #[profiling::function]
    pub(super) fn decode_sstr_chunk(&mut self, mut chunk: &[u8]) -> Result<(), InnerError> {
        let version = chunk.read_le_u32()?;

        if version != 0 {
            return Err(InnerError::UnknownChunkVersion {
                chunk_name: "SSTR",
                version,
            });
        }

        let num_entries = chunk.read_le_u32()?;

        for _ in 0..num_entries {
            chunk.read_exact(&mut [0; 16])?; // We don't do anything with the hash.
            let data = chunk.read_binary_string()?;
            Arc::get_mut(&mut self.shared_strings)
                .expect("shared strings cannot be modified while property decoding is active")
                .push(SharedString::new(data));
        }

        Ok(())
    }

    #[profiling::function]
    pub(super) fn decode_inst_chunk(
        &mut self,
        mut chunk: &[u8],
        wanted: &dyn Fn(&str) -> Option<std::collections::HashSet<String>>,
    ) -> Result<(), InnerError> {
        let type_id = chunk.read_le_u32()?;
        let type_name = chunk.read_string()?;
        let object_format = chunk.read_u8()?;
        let number_instances = chunk.read_le_u32()?;

        log::trace!(
            "INST chunk (type ID {type_id}, type name {type_name}, format {object_format}, {number_instances} instances)",
        );

        let referents = chunk.read_referent_array(number_instances as usize)?;

        // A class newer than the database still has what every instance has.
        let classes = &self.deserializer.database.classes;
        let (class_descriptor, prop_capacity) =
            if let Some(class) = classes.get(type_name.as_str()).or_else(|| classes.get("Instance")) {
                (
                    Some(class),
                    if self.deserializer.elide_defaults || self.deserializer.keep_below.is_some() {
                        0
                    } else {
                        class.default_properties.len()
                    },
                )
            } else {
                (None, 0)
            };

        // TODO: Check object_format and check for service markers if it's 1?

        let start = self.instances.len();
        let count = start + number_instances as usize;
        if count > self.instances.capacity() {
            // The header is believed once the file has shown an eighth of what
            // it claims.
            let claimed = 1 + self.claimed_instances;
            let room = if count > claimed {
                count * 2
            } else {
                claimed.min(count * 8)
            };
            self.instances.reserve_exact(room - start);
            Arc::get_mut(&mut self.instance_key_by_ref)
                .expect("referents cannot be modified while property decoding is active")
                .make_room(room);
        }
        for (key, referent) in referents.enumerate() {
            let builder = if self.flat {
                InstanceBuilder::with_referent_and_property_capacity(
                    type_name.as_str(),
                    Ref::some((start + key + 1) as u128),
                    prop_capacity,
                )
            } else {
                InstanceBuilder::with_property_capacity(type_name.as_str(), prop_capacity)
            };

            let replaced_referent = Arc::get_mut(&mut self.instance_key_by_ref)
                .expect("referents cannot be modified while property decoding is active")
                .insert(
                    referent,
                    InstanceKey {
                        key: start + key,
                        referent: builder.referent(),
                    },
                );

            // Every referent should be unique
            if replaced_referent.is_some() {
                return Err(InnerError::DuplicateReferent { referent });
            };

            self.instances.push(Instance {
                builder,
                children: Vec::new(),
                has_name: false,
                record_elided_defaults: self.deserializer.record_elided_defaults,
                elided_defaults: Vec::new(),
                bare: false,
                placed: false,
            });
        }
        let end = self.instances.len();

        let replaced_type_info = self.type_infos.insert(
            type_id,
            TypeInfo {
                wanted: wanted(&type_name),
                type_name: type_name.into(),
                instances: start..end,
                class_descriptor,
                read: HashSet::new(),
            },
        );

        // Every type_id should be unique
        if replaced_type_info.is_some() {
            return Err(InnerError::DuplicateInstChunk { type_id });
        };

        Ok(())
    }

    #[profiling::function]
    pub(super) fn decode_prop_chunk(&mut self, mut chunk: &[u8]) -> Result<(), InnerError> {
        let type_id = chunk.read_le_u32()?;
        let prop_name = chunk.read_string()?;

        let &mut TypeInfo {
            type_name,
            ref instances,
            class_descriptor,
            ref wanted,
            ref mut read,
        } = self
            .type_infos
            .get_mut(&type_id)
            .ok_or(InnerError::InvalidTypeId { type_id })?;

        // PROP chunks that contain no type byte are ignored by Roblox. This can
        // happen when a new type is introduced.
        //
        // On 2021-04-08, OptionalCoordinateFrame was introduced, but its
        // serialized format was just a type ID followed by the prop name. This
        // leads us to believe that Roblox will silently ignore any PROP chunks
        // that end immediately after the prop name, so we do the same.
        let binary_type_byte = match chunk.read_u8() {
            Ok(byte) => byte,
            Err(_) => return Ok(()),
        };

        let binary_type: Type = match binary_type_byte.try_into() {
            Ok(ty) => ty,
            Err(_) => {
                if self
                    .unknown_type_ids
                    .lock()
                    .expect("unknown property type lock was poisoned")
                    .insert(binary_type_byte)
                {
                    log::warn!(
                        "Unknown value type ID {byte:#04x} ({byte}) in Roblox \
                         binary model file. Found in property {class}.{prop}.",
                        byte = binary_type_byte,
                        class = type_name,
                        prop = prop_name,
                    );
                }

                return Ok(());
            }
        };

        log::trace!(
            "PROP chunk ({}.{}, instance type {}",
            type_name,
            prop_name,
            type_id
        );

        let instances = &mut self.instances[instances.start..instances.end];

        // The `Name` prop is special and is routed to a different spot for
        // rbx_dom_weak, so we handle it specially here.
        if prop_name == "Name" {
            // TODO: If an instance is never assigned a name through this code
            // path, we should use the reflection database to figure out its
            // default name. This should be rare: effectively never!

            for instance in instances {
                let binary_string = chunk.read_binary_string()?;
                let value = match String::from_utf8(binary_string) {
                    Ok(value) => value,
                    Err(error) => {
                        log::warn!(
                            "Performing lossy string conversion on property {}.{} because it did not contain UTF-8.
This may cause unexpected or broken behavior in your final results if you rely on this property being non UTF-8.",
                            type_name,
                            prop_name
                        );

                        String::from_utf8_lossy(error.as_bytes()).into_owned()
                    }
                };
                instance.builder.set_name(value);
                instance.has_name = true;
            }

            return Ok(());
        }

        // Strict width checks run before any filter or serialization skip, so a
        // known float property is validated even when this read would drop it.
        if self.deserializer.strict_float_types {
            if let Some((_, descriptors)) =
                find_property_descriptors(self.deserializer.database, class_descriptor, &prop_name)
            {
                let expected = match descriptors.canonical.data_type.ty() {
                    VariantType::Float32 => Some((Type::Float32, "Float32")),
                    VariantType::Float64 => Some((Type::Float64, "Float64")),
                    _ => None,
                };
                if let Some((expected_type, expected_name)) = expected {
                    if binary_type != expected_type {
                        return Err(InnerError::PropTypeMismatch {
                            type_name: type_name.to_string(),
                            prop_name,
                            valid_type_names: expected_name,
                            actual_type_name: format!("{binary_type:?}"),
                        });
                    }
                }
            }
        }

        if self.flat
            && self
                .deserializer
                .flat_property_filter
                .as_ref()
                .and_then(|filter| filter.get(type_name.as_str()))
                .is_some_and(|allowed| !allowed.contains(prop_name.as_str()))
        {
            return Ok(());
        }

        let mut property = if let Some(property) = find_canonical_property(
            self.deserializer.database,
            binary_type,
            class_descriptor,
            &prop_name,
        ) {
            property
        } else {
            return Ok(());
        };

        if self.flat
            && self
                .deserializer
                .flat_property_filter
                .as_ref()
                .and_then(|filter| filter.get(type_name.as_str()))
                .is_some_and(|allowed| {
                    !allowed.contains(property.name.as_str())
                        && !property.migration.is_some_and(|serialization| {
                            let PropertySerialization::Migrate(migration) = serialization else {
                                return false;
                            };
                            migration
                                .new_property_names()
                                .iter()
                                .any(|name| allowed.contains(*name))
                        })
                })
        {
            return Ok(());
        }
        if let Some(wanted) = wanted.as_ref().filter(|_| property.is_known) {
            let is_wanted = |name: &str| wanted.contains(&name.to_ascii_lowercase());
            let is_read = match property.migration {
                Some(PropertySerialization::Migrate(migration)) => (migration.new_property_names())
                    .iter()
                    .any(|name| is_wanted(name)),
                _ => is_wanted(&property.name),
            };
            if !is_read {
                return Ok(());
            }
        }
        if let Some((_, kept)) = &self.deserializer.keep_below {
            let migrated = property.migration.is_some_and(|serialization| {
                let PropertySerialization::Migrate(migration) = serialization else {
                    return false;
                };
                (migration.new_property_names().iter()).any(|name| kept.contains(*name))
            });
            property.kept_bare = migrated || kept.contains(property.name.as_str());
            if !property.kept_bare && instances.iter().all(|instance| instance.bare) {
                return Ok(());
            }
        }
        // Studio sets one after the other, so the last of several values stays.
        if let Some(PropertySerialization::Migrate(migration)) = property.migration {
            read.extend(migration.new_property_names().iter().map(|&name| Ustr::from(name)));
        } else if !read.insert(property.name) {
            for instance in &mut *instances {
                instance.builder.remove_property(property.name);
                instance.elided_defaults.retain(|name| *name != property.name);
            }
        }
        if self.deserializer.elide_defaults
            && !self
                .deserializer
                .retain_defaults_for_properties
                .contains(property.name.as_str())
            && !self
                .deserializer
                .retain_defaults_for_classes
                .contains(type_name.as_str())
        {
            populate_canonical_property_defaults(
                self.deserializer.database,
                class_descriptor,
                &mut property,
            );
        }

        let canonical_type = property.ty;

        let can_elide_default = property.migration.is_none();

        match binary_type {
            Type::String => match canonical_type {
                VariantType::String => {
                    let default_bytes = match property.default_value {
                        Some(Variant::String(default)) => Some(default.as_bytes()),
                        _ => None,
                    };
                    for instance in instances {
                        let slice = read_binary_slice(&mut chunk)?;
                        if can_elide_default
                            && !instance.record_elided_defaults
                            && default_bytes == Some(slice)
                        {
                            continue;
                        }
                        let value = match str::from_utf8(slice) {
                            Ok(value) => value.to_owned(),
                            Err(_) => {
                                log::warn!(
                            "Performing lossy string conversion on property {}.{} because it did not contain UTF-8.
This may cause unexpected or broken behavior in your final results if you rely on this property being non UTF-8.",
                                    type_name,
                                    property.name
                                );

                                String::from_utf8_lossy(slice).into_owned()
                            }
                        };

                        add_property(instance, &property, value.into());
                    }
                }
                VariantType::ContentId => {
                    let default_bytes = match property.default_value {
                        Some(Variant::ContentId(default)) => Some(default.as_str().as_bytes()),
                        _ => None,
                    };
                    for instance in instances {
                        let slice = read_binary_slice(&mut chunk)?;
                        if can_elide_default
                            && !instance.record_elided_defaults
                            && default_bytes == Some(slice)
                        {
                            continue;
                        }
                        let value = str::from_utf8(slice)
                            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?
                            .to_owned();
                        add_property(instance, &property, ContentId::from(value).into());
                    }
                }
                VariantType::BinaryString => {
                    let default_bytes = match property.default_value {
                        Some(Variant::BinaryString(default)) => Some(default.as_ref()),
                        _ => None,
                    };
                    for instance in instances {
                        let slice = read_binary_slice(&mut chunk)?;
                        if can_elide_default
                            && !instance.record_elided_defaults
                            && default_bytes == Some(slice)
                        {
                            continue;
                        }
                        let value: BinaryString = slice.to_vec().into();
                        add_property(instance, &property, value.into());
                    }
                }
                VariantType::Tags => {
                    let default_empty = matches!(
                        property.default_value,
                        Some(Variant::Tags(default)) if default.is_empty()
                    );
                    for instance in instances {
                        let buffer = read_binary_slice(&mut chunk)?;
                        if can_elide_default
                            && buffer.is_empty()
                            && default_empty
                            && !instance.record_elided_defaults
                        {
                            continue;
                        }

                        let value = Tags::decode(buffer).map_err(|_| {
                            InnerError::InvalidPropData {
                                type_name: type_name.to_string(),
                                prop_name: prop_name.clone(),
                                valid_value: "a list of valid null-delimited UTF-8 strings",
                                actual_value: "invalid UTF-8".to_string(),
                            }
                        })?;

                        add_property(instance, &property, value.into());
                    }
                }
                VariantType::Attributes => {
                    let default_empty = matches!(
                        property.default_value,
                        Some(Variant::Attributes(default)) if default.is_empty()
                    );
                    for instance in instances {
                        let buffer = read_binary_slice(&mut chunk)?;
                        if can_elide_default
                            && buffer.is_empty()
                            && default_empty
                            && !instance.record_elided_defaults
                        {
                            continue;
                        }

                        match Attributes::from_reader(buffer) {
                            Ok(value) => {
                                add_property(instance, &property, value.into());
                            }
                            Err(err) => {
                                log::warn!(
                                    "Failed to parse Attributes on {} because {:?}; falling back to BinaryString.

rbx-dom may require changes to fully support this property. Please open an issue at https://github.com/rojo-rbx/rbx-dom/issues and show this warning.",
                                    type_name,
                                    err
                                );

                                add_property(
                                    instance,
                                    &property,
                                    BinaryString::from(buffer.to_vec()).into(),
                                );
                            }
                        }
                    }
                }
                VariantType::MaterialColors => {
                    for instance in instances {
                        let buffer = read_binary_slice(&mut chunk)?;
                        match MaterialColors::decode(buffer) {
                            Ok(value) => add_property(instance, &property, value.into()),
                            Err(err) => {
                                log::warn!(
                                    "Failed to parse MaterialColors on {} because {:?}; falling back to BinaryString.

rbx-dom may require changes to fully support this property. Please open an issue at https://github.com/rojo-rbx/rbx-dom/issues and show this warning.",
                                    type_name,
                                    err
                                );

                                add_property(
                                    instance,
                                    &property,
                                    BinaryString::from(buffer.to_vec()).into(),
                                );
                            }
                        }
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names:
                            "String, ContentId, Content, Tags, Attributes, or BinaryString",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::Bool => match canonical_type {
                VariantType::Bool => {
                    for instance in instances {
                        let value = chunk.read_bool()?;
                        add_property(instance, &property, value.into());
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "Bool",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::Int32 => match canonical_type {
                VariantType::Int32 => {
                    let values = chunk.read_interleaved_i32_array(instances.len())?;

                    for (value, instance) in values.zip(instances) {
                        add_property(instance, &property, value.into());
                    }
                }
                // This branch allows values serialized as Int32 to be converted to Int64 when we expect a Int64
                // Basically, we convert Int32 to Int64 when we expect a Int64 but read a Int32
                // See: #301
                VariantType::Int64 => {
                    let values = chunk.read_interleaved_i32_array(instances.len())?;

                    for (value, instance) in values.zip(instances) {
                        let value_converted = i64::from(value);
                        add_property(instance, &property, value_converted.into());
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "Int32",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::Float32 => match canonical_type {
                VariantType::Float32 => {
                    let values = chunk.read_interleaved_f32_array(instances.len())?;

                    for (value, instance) in values.zip(instances) {
                        add_property(instance, &property, value.into());
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "Float32",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::Float64 => match canonical_type {
                VariantType::Float64 => {
                    for instance in instances {
                        let value = chunk.read_le_f64()?;
                        add_property(instance, &property, value.into());
                    }
                }
                // Older writers without reflection metadata may have emitted
                // doubles for a float property. Read the actual wire width
                // before converting to the type required by the current schema.
                VariantType::Float32 => {
                    for instance in instances {
                        let value = chunk.read_le_f64()?;
                        add_property(instance, &property, (value as f32).into());
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "Float64",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::UDim => match canonical_type {
                VariantType::UDim => {
                    let scales = chunk.read_interleaved_f32_array(instances.len())?;
                    let offsets = chunk.read_interleaved_i32_array(instances.len())?;

                    let values = scales
                        .zip(offsets)
                        .map(|(scale, offset)| UDim::new(scale, offset));

                    for (value, instance) in values.zip(instances) {
                        add_property(instance, &property, value.into());
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "UDim",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::UDim2 => match canonical_type {
                VariantType::UDim2 => {
                    let prop_count = instances.len();
                    let scale_x = chunk.read_interleaved_f32_array(prop_count)?;
                    let scale_y = chunk.read_interleaved_f32_array(prop_count)?;
                    let offset_x = chunk.read_interleaved_i32_array(prop_count)?;
                    let offset_y = chunk.read_interleaved_i32_array(prop_count)?;

                    let x = scale_x
                        .zip(offset_x)
                        .map(|(scale, offset)| UDim::new(scale, offset));

                    let y = scale_y
                        .zip(offset_y)
                        .map(|(scale, offset)| UDim::new(scale, offset));

                    let values = x.zip(y).map(|(x, y)| UDim2::new(x, y));

                    for (value, instance) in values.zip(instances) {
                        add_property(instance, &property, value.into());
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "UDim2",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::Ray => match canonical_type {
                VariantType::Ray => {
                    for instance in instances {
                        let origin_x = chunk.read_le_f32()?;
                        let origin_y = chunk.read_le_f32()?;
                        let origin_z = chunk.read_le_f32()?;
                        let direction_x = chunk.read_le_f32()?;
                        let direction_y = chunk.read_le_f32()?;
                        let direction_z = chunk.read_le_f32()?;

                        add_property(
                            instance,
                            &property,
                            Ray::new(
                                Vector3::new(origin_x, origin_y, origin_z),
                                Vector3::new(direction_x, direction_y, direction_z),
                            )
                            .into(),
                        );
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "Ray",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::Faces => match canonical_type {
                VariantType::Faces => {
                    for instance in instances {
                        let value = chunk.read_u8()?;
                        let faces =
                            Faces::from_bits(value).ok_or_else(|| InnerError::InvalidPropData {
                                type_name: type_name.to_string(),
                                prop_name: prop_name.clone(),
                                valid_value: "less than 63",
                                actual_value: value.to_string(),
                            })?;

                        add_property(instance, &property, faces.into());
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "Faces",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::Axes => match canonical_type {
                VariantType::Axes => {
                    for instance in instances {
                        let value = chunk.read_u8()?;

                        let axes =
                            Axes::from_bits(value).ok_or_else(|| InnerError::InvalidPropData {
                                type_name: type_name.to_string(),
                                prop_name: prop_name.clone(),
                                valid_value: "less than 7",
                                actual_value: value.to_string(),
                            })?;

                        add_property(instance, &property, axes.into());
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "Axes",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::BrickColor => match canonical_type {
                VariantType::BrickColor => {
                    let values = chunk.read_interleaved_u32_array(instances.len())?;

                    for (value, instance) in values.zip(instances) {
                        let color = value
                            .try_into()
                            .ok()
                            .and_then(BrickColor::from_number)
                            .ok_or_else(|| InnerError::InvalidPropData {
                                type_name: type_name.to_string(),
                                prop_name: prop_name.clone(),
                                valid_value: "a valid BrickColor",
                                actual_value: value.to_string(),
                            })?;

                        add_property(instance, &property, color.into());
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "BrickColor",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::Color3 => match canonical_type {
                VariantType::Color3 => {
                    let r = chunk.read_interleaved_f32_array(instances.len())?;
                    let g = chunk.read_interleaved_f32_array(instances.len())?;
                    let b = chunk.read_interleaved_f32_array(instances.len())?;

                    let values = r.zip(g).zip(b).map(|((r, g), b)| Color3::new(r, g, b));

                    for (value, instance) in values.zip(instances) {
                        add_property(instance, &property, value.into());
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "Color3",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::Vector2 => match canonical_type {
                VariantType::Vector2 => {
                    let x = chunk.read_interleaved_f32_array(instances.len())?;
                    let y = chunk.read_interleaved_f32_array(instances.len())?;

                    let values = x.zip(y).map(|(x, y)| Vector2::new(x, y));

                    for (value, instance) in values.zip(instances) {
                        add_property(instance, &property, value.into());
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "Vector2",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::Vector3 => match canonical_type {
                VariantType::Vector3 => {
                    let x = chunk.read_interleaved_f32_array(instances.len())?;
                    let y = chunk.read_interleaved_f32_array(instances.len())?;
                    let z = chunk.read_interleaved_f32_array(instances.len())?;

                    let values = x.zip(y).zip(z).map(|((x, y), z)| Vector3::new(x, y, z));

                    for (value, instance) in values.zip(instances) {
                        add_property(instance, &property, value.into());
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "Vector3",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::CFrame => match canonical_type {
                VariantType::CFrame => {
                    let mut rotations = Vec::with_capacity(instances.len());

                    for _ in 0..instances.len() {
                        let id = chunk.read_u8()?;
                        if id == 0 {
                            rotations.push(Matrix3::new(
                                Vector3::new(
                                    chunk.read_le_f32()?,
                                    chunk.read_le_f32()?,
                                    chunk.read_le_f32()?,
                                ),
                                Vector3::new(
                                    chunk.read_le_f32()?,
                                    chunk.read_le_f32()?,
                                    chunk.read_le_f32()?,
                                ),
                                Vector3::new(
                                    chunk.read_le_f32()?,
                                    chunk.read_le_f32()?,
                                    chunk.read_le_f32()?,
                                ),
                            ));
                        } else if let Ok(basic_rotation) = Matrix3::from_basic_rotation_id(id) {
                            rotations.push(basic_rotation);
                        } else {
                            return Err(InnerError::BadRotationId {
                                type_name: type_name.to_string(),
                                prop_name,
                                id,
                            });
                        }
                    }

                    let x = chunk.read_interleaved_f32_array(instances.len())?;
                    let y = chunk.read_interleaved_f32_array(instances.len())?;
                    let z = chunk.read_interleaved_f32_array(instances.len())?;

                    let values = x
                        .zip(y)
                        .zip(z)
                        .map(|((x, y), z)| Vector3::new(x, y, z))
                        .zip(rotations)
                        .map(|(position, rotation)| CFrame::new(position, rotation));

                    for (value, instance) in values.zip(instances) {
                        add_property(instance, &property, value.into());
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "CFrame",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::Enum => match canonical_type {
                VariantType::Enum => {
                    let values = chunk.read_interleaved_u32_array(instances.len())?;

                    for (value, instance) in values.zip(instances) {
                        add_property(instance, &property, Enum::from_u32(value).into());
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "Enum",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::Ref => match canonical_type {
                VariantType::Ref => {
                    let values = chunk.read_referent_array(instances.len())?;

                    for (value, instance) in values.zip(instances) {
                        let rbx_value = if let Some(key) = self.instance_key_by_ref.get(&value) {
                            key.referent
                        } else {
                            Ref::none()
                        };
                        add_property(instance, &property, rbx_value.into());
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "Ref",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::Vector3int16 => match canonical_type {
                VariantType::Vector3int16 => {
                    for instance in instances {
                        add_property(
                            instance,
                            &property,
                            Vector3int16::new(
                                chunk.read_le_i16()?,
                                chunk.read_le_i16()?,
                                chunk.read_le_i16()?,
                            )
                            .into(),
                        )
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "Vector3int16",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::Font => match canonical_type {
                VariantType::Font => {
                    for instance in instances {
                        let family = chunk.read_string()?;
                        let weight = FontWeight::from_u16(chunk.read_le_u16()?).unwrap_or_default();
                        let style = FontStyle::from_u8(chunk.read_u8()?).unwrap_or_default();
                        let cached_face_id = chunk.read_string()?;

                        let cached_face_id = if cached_face_id.is_empty() {
                            None
                        } else {
                            Some(cached_face_id)
                        };

                        add_property(
                            instance,
                            &property,
                            Font {
                                family,
                                weight,
                                style,
                                cached_face_id,
                            }
                            .into(),
                        );
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "Font",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::NumberSequence => match canonical_type {
                VariantType::NumberSequence => {
                    for instance in instances {
                        let keypoint_count = chunk.read_le_u32()?;
                        let mut keypoints = Vec::with_capacity((keypoint_count as usize).min(chunk.len() / 12));

                        for _ in 0..keypoint_count {
                            keypoints.push(NumberSequenceKeypoint::new(
                                chunk.read_le_f32()?,
                                chunk.read_le_f32()?,
                                chunk.read_le_f32()?,
                            ))
                        }

                        add_property(instance, &property, NumberSequence { keypoints }.into())
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "NumberSequence",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::ColorSequence => match canonical_type {
                VariantType::ColorSequence => {
                    for instance in instances {
                        let keypoint_count = chunk.read_le_u32()? as usize;
                        let mut keypoints = Vec::with_capacity(keypoint_count.min(chunk.len() / 20));

                        for _ in 0..keypoint_count {
                            keypoints.push(ColorSequenceKeypoint::new(
                                chunk.read_le_f32()?,
                                Color3::new(
                                    chunk.read_le_f32()?,
                                    chunk.read_le_f32()?,
                                    chunk.read_le_f32()?,
                                ),
                            ));

                            // envelope is serialized but doesn't do anything; don't do anything with it
                            chunk.read_le_f32()?;
                        }

                        add_property(instance, &property, ColorSequence { keypoints }.into())
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "ColorSequence",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::NumberRange => match canonical_type {
                VariantType::NumberRange => {
                    for instance in instances {
                        add_property(
                            instance,
                            &property,
                            NumberRange::new(chunk.read_le_f32()?, chunk.read_le_f32()?).into(),
                        )
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "NumberRange",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::Rect => match canonical_type {
                VariantType::Rect => {
                    let len = instances.len();
                    let x_min = chunk.read_interleaved_f32_array(len)?;
                    let y_min = chunk.read_interleaved_f32_array(len)?;
                    let x_max = chunk.read_interleaved_f32_array(len)?;
                    let y_max = chunk.read_interleaved_f32_array(len)?;

                    let values = x_min.zip(y_min).zip(x_max).zip(y_max).map(
                        |(((x_min, y_min), x_max), y_max)| {
                            Rect::new(Vector2::new(x_min, y_min), Vector2::new(x_max, y_max))
                        },
                    );

                    for (value, instance) in values.zip(instances) {
                        add_property(instance, &property, value.into())
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "Rect",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::PhysicalProperties => match canonical_type {
                VariantType::PhysicalProperties => {
                    let acoustics_alone_carry_values =
                        physical_properties_end_the_chunk(chunk, instances.len());
                    for instance in instances {
                        let discriminator = chunk.read_u8()?;
                        let value = match discriminator {
                            0b00 => Variant::PhysicalProperties(PhysicalProperties::Default),
                            0b10 if !acoustics_alone_carry_values => {
                                Variant::PhysicalProperties(PhysicalProperties::Default)
                            }
                            0b01 => Variant::PhysicalProperties(PhysicalProperties::Custom(
                                CustomPhysicalProperties::new(
                                    chunk.read_le_f32()?,
                                    chunk.read_le_f32()?,
                                    chunk.read_le_f32()?,
                                    chunk.read_le_f32()?,
                                    chunk.read_le_f32()?,
                                    1.0,
                                ),
                            )),
                            0b10 | 0b11 => Variant::PhysicalProperties(PhysicalProperties::Custom(
                                CustomPhysicalProperties::new(
                                    chunk.read_le_f32()?,
                                    chunk.read_le_f32()?,
                                    chunk.read_le_f32()?,
                                    chunk.read_le_f32()?,
                                    chunk.read_le_f32()?,
                                    chunk.read_le_f32()?,
                                ),
                            )),
                            _ => return Err(InnerError::BadPhysicalPropertiesType(discriminator)),
                        };

                        add_property(instance, &property, value);
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "PhysicalProperties",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::Color3uint8 => match canonical_type {
                VariantType::Color3 | VariantType::Color3uint8 => {
                    let len = instances.len();
                    let mut r = vec![0; len];
                    let mut g = vec![0; len];
                    let mut b = vec![0; len];

                    chunk.read_exact(r.as_mut_slice())?;
                    chunk.read_exact(g.as_mut_slice())?;
                    chunk.read_exact(b.as_mut_slice())?;

                    let values = r
                        .into_iter()
                        .zip(g)
                        .zip(b)
                        .map(|((r, g), b)| Color3uint8::new(r, g, b));

                    for (value, instance) in values.zip(instances) {
                        add_property(instance, &property, value.into());
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "Color3 or Color3uint8",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::Int64 => match canonical_type {
                VariantType::Int64 => {
                    let values = chunk.read_interleaved_i64_array(instances.len())?;

                    for (value, instance) in values.zip(instances) {
                        add_property(instance, &property, value.into());
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "Int64",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::SharedString => match canonical_type {
                VariantType::SharedString => {
                    let values = chunk.read_interleaved_u32_array(instances.len())?;

                    for (value, instance) in values.zip(instances) {
                        let shared_string =
                            self.shared_strings.get(value as usize).ok_or_else(|| {
                                InnerError::InvalidPropData {
                                    type_name: type_name.to_string(),
                                    prop_name: prop_name.clone(),
                                    valid_value: "a valid SharedString",
                                    actual_value: format!("{value:?}"),
                                }
                            })?;

                        add_property(instance, &property, shared_string.clone().into());
                    }
                }
                VariantType::NetAssetRef => {
                    let values = chunk.read_interleaved_u32_array(instances.len())?;

                    for (value, instance) in values.zip(instances) {
                        let net_asset = NetAssetRef::from(
                            self.shared_strings
                                .get(value as usize)
                                .ok_or_else(|| InnerError::InvalidPropData {
                                    type_name: type_name.to_string(),
                                    prop_name: prop_name.clone(),
                                    valid_value: "a valid NetAssetRef",
                                    actual_value: format!("{value:?}"),
                                })?
                                .clone(),
                        );

                        add_property(instance, &property, net_asset.into());
                    }
                }
                // On 2026-06-30, Roblox began storing Tags in the SharedString index.
                VariantType::Tags => {
                    let values = chunk.read_interleaved_u32_array(instances.len())?;

                    for (value, instance) in values.zip(instances) {
                        let tags_shared_string = self
                            .shared_strings
                            .get(value as usize)
                            .ok_or_else(|| InnerError::InvalidPropData {
                                type_name: type_name.to_string(),
                                prop_name: prop_name.clone(),
                                valid_value: "a valid Tags SharedString index",
                                actual_value: format!("{value:?}"),
                            })?;

                        add_property(
                            instance,
                            &property,
                            Tags::decode(tags_shared_string.data())
                                .map_err(|_| InnerError::InvalidPropData {
                                    type_name: type_name.to_string(),
                                    prop_name: prop_name.clone(),
                                    valid_value: "a list of valid null-delimited UTF-8 strings",
                                    actual_value: "invalid UTF-8".to_string(),
                                })?
                                .into(),
                        );
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "SharedString",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::OptionalCFrame => match canonical_type {
                VariantType::OptionalCFrame => {
                    let mut rotations = Vec::with_capacity(instances.len());

                    // Roblox writes a type marker for CFrame here that we don't
                    // need to use. We explicitly check for this right now just
                    // in case we're wrong and we do need it!
                    let actual_type_id = chunk.read_u8()?;
                    if actual_type_id != Type::CFrame as u8 {
                        return Err(InnerError::BadOptionalCFrameFormat {
                            expected_type_name: String::from("CFrame"),
                            expected_type_id: Type::CFrame as u8,
                            actual_type_id,
                        });
                    }

                    for _ in 0..instances.len() {
                        let id = chunk.read_u8()?;
                        if id == 0 {
                            rotations.push(Matrix3::new(
                                Vector3::new(
                                    chunk.read_le_f32()?,
                                    chunk.read_le_f32()?,
                                    chunk.read_le_f32()?,
                                ),
                                Vector3::new(
                                    chunk.read_le_f32()?,
                                    chunk.read_le_f32()?,
                                    chunk.read_le_f32()?,
                                ),
                                Vector3::new(
                                    chunk.read_le_f32()?,
                                    chunk.read_le_f32()?,
                                    chunk.read_le_f32()?,
                                ),
                            ));
                        } else if let Ok(basic_rotation) = Matrix3::from_basic_rotation_id(id) {
                            rotations.push(basic_rotation);
                        } else {
                            return Err(InnerError::BadRotationId {
                                type_name: type_name.to_string(),
                                prop_name,
                                id,
                            });
                        }
                    }

                    let x = chunk.read_interleaved_f32_array(instances.len())?;
                    let y = chunk.read_interleaved_f32_array(instances.len())?;
                    let z = chunk.read_interleaved_f32_array(instances.len())?;

                    // Roblox writes a type marker for Bool here that we don't
                    // need to use. We explicitly check for this right now just
                    // in case we're wrong and we do need it!
                    let actual_type_id = chunk.read_u8()?;
                    if actual_type_id != Type::Bool as u8 {
                        return Err(InnerError::BadOptionalCFrameFormat {
                            expected_type_name: String::from("Bool"),
                            expected_type_id: Type::Bool as u8,
                            actual_type_id,
                        });
                    }

                    let values = x
                        .zip(y)
                        .zip(z)
                        .map(|((x, y), z)| Vector3::new(x, y, z))
                        .zip(rotations)
                        .map(|(position, rotation)| {
                            chunk.read_u8().map(|byte| {
                                if byte == 0 {
                                    None
                                } else {
                                    Some(CFrame::new(position, rotation))
                                }
                            })
                        });

                    for (value, instance) in values.zip(instances) {
                        add_property(instance, &property, value?.into());
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "OptionalCFrame",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::UniqueId => match canonical_type {
                VariantType::UniqueId => {
                    let n = instances.len();
                    let values = chunk.read_interleaved_bytes::<16>(n)?;

                    for (value, instance) in values.zip(instances) {
                        let mut value = value.as_slice();
                        add_property(
                            instance,
                            &property,
                            UniqueId::new(
                                value.read_be_u32()?,
                                value.read_be_u32()?,
                                value.read_be_i64()?.rotate_right(1),
                            )
                            .into(),
                        )
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "UniqueId",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::SecurityCapabilities => match canonical_type {
                VariantType::SecurityCapabilities => {
                    let values = chunk.read_interleaved_i64_array(instances.len())?;

                    let values = values.map(|value| SecurityCapabilities::from_bits(value as u64));

                    for (value, instance) in values.zip(instances) {
                        add_property(instance, &property, value.into())
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "SecurityCapabilities",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
            Type::Content => match canonical_type {
                VariantType::Content => {
                    let values = chunk.read_interleaved_i32_array(instances.len())?;

                    let uri_count = chunk.read_le_u32()? as usize;
                    let mut uris = VecDeque::with_capacity(uri_count.min(chunk.len() / 4));
                    for _ in 0..uri_count {
                        uris.push_front(chunk.read_string()?);
                    }

                    let object_count = chunk.read_le_u32()? as usize;
                    let mut objects: VecDeque<i32> =
                        chunk.read_referent_array(object_count)?.collect();

                    let external_count = chunk.read_le_u32()? as usize;
                    chunk.read_interleaved_bytes::<4>(external_count)?;

                    for (ty, instance) in values.zip(instances) {
                        let value = match ty {
                            0 => Content::none(),
                            1 | SESSION_CONTENT => Content::from_uri(uris.pop_back().ok_or_else(|| {
                                InnerError::InvalidPropData {
                                    type_name: type_name.to_string(),
                                    prop_name: prop_name.clone(),
                                    valid_value: "enough Content URI values",
                                    actual_value: "missing URI value".to_string(),
                                }
                            })?),
                            2 => {
                                let read_value = objects.pop_front().ok_or_else(|| {
                                    InnerError::InvalidPropData {
                                        type_name: type_name.to_string(),
                                        prop_name: prop_name.clone(),
                                        valid_value: "enough Content object referents",
                                        actual_value: "missing object referent".to_string(),
                                    }
                                })?;
                                if let Some(key) = self.instance_key_by_ref.get(&read_value) {
                                    Content::from_referent(key.referent)
                                } else {
                                    Content::none()
                                }
                            }
                            n => {
                                return Err(InnerError::InvalidPropData {
                                    type_name: type_name.to_string(),
                                    prop_name: prop_name.clone(),
                                    valid_value: "a known kind of Content",
                                    actual_value: format!("kind {n}"),
                                });
                            }
                        };
                        add_property(instance, &property, value.into())
                    }
                    if !uris.is_empty() || !objects.is_empty() {
                        return Err(InnerError::InvalidPropData {
                            type_name: type_name.to_string(),
                            prop_name,
                            valid_value: "Content value counts matching their source tags",
                            actual_value: format!(
                                "{} unused URI values and {} unused object referents",
                                uris.len(),
                                objects.len()
                            ),
                        });
                    }
                }
                invalid_type => {
                    return Err(InnerError::PropTypeMismatch {
                        type_name: type_name.to_string(),
                        prop_name,
                        valid_type_names: "Content",
                        actual_type_name: format!("{invalid_type:?}"),
                    });
                }
            },
        }

        Ok(())
    }

    #[profiling::function]
    pub(super) fn decode_prop_chunks_parallel(
        &mut self,
        raw_chunks: Vec<RawChunk>,
    ) -> Result<(), InnerError> {
        let chunks: Vec<Chunk> = if raw_chunks.len() >= 2 && rayon::current_num_threads() > 1 {
            raw_chunks
                .into_par_iter()
                .map(|raw| raw.decompress().map_err(InnerError::from))
                .collect::<Result<Vec<_>, _>>()?
        } else {
            raw_chunks
                .into_iter()
                .map(|raw| raw.decompress().map_err(InnerError::from))
                .collect::<Result<Vec<_>, _>>()?
        };

        let mut type_ids = Vec::with_capacity(chunks.len());
        let mut distinct_type_ids = HashSet::new();

        for chunk in &chunks {
            let type_id = chunk.data.as_slice().read_le_u32()?;
            if !self.type_infos.contains_key(&type_id) {
                return Err(InnerError::InvalidTypeId { type_id });
            }
            type_ids.push(type_id);
            distinct_type_ids.insert(type_id);
        }

        if self.instances.len() < 4096
            || distinct_type_ids.len() < 2
            || rayon::current_num_threads() <= 1
        {
            for chunk in chunks {
                self.decode_prop_chunk(&chunk.data)?;
            }
            return Ok(());
        }

        let mut chunks_by_type = HashMap::with_capacity(distinct_type_ids.len());
        for (index, (chunk, type_id)) in chunks.into_iter().zip(type_ids).enumerate() {
            chunks_by_type
                .entry(type_id)
                .or_insert_with(Vec::new)
                .push(FlatPropChunk {
                    index,
                    data: chunk.data,
                });
        }

        let mut type_infos = self
            .type_infos
            .iter()
            .map(|(&type_id, type_info)| (type_id, type_info.clone()))
            .collect::<Vec<_>>();
        type_infos.sort_unstable_by_key(|(type_id, type_info)| {
            (type_info.instances.start, type_info.instances.end, *type_id)
        });

        let total_instances = self.instances.len();
        let mut remaining_instances = core::mem::take(&mut self.instances);
        let mut instances_by_type = HashMap::with_capacity(type_infos.len());

        for (type_id, type_info) in type_infos.iter().rev() {
            if type_info.instances.is_empty() {
                continue;
            }
            let instances = remaining_instances.split_off(type_info.instances.start);
            debug_assert_eq!(instances.len(), type_info.instances.len());
            instances_by_type.insert(*type_id, instances);
        }
        debug_assert!(remaining_instances.is_empty());

        let mut jobs = type_infos
            .into_iter()
            .map(|(type_id, type_info)| FlatTypeDecodeJob {
                type_id,
                type_info,
                instances: instances_by_type.remove(&type_id).unwrap_or_default(),
                chunks: chunks_by_type.remove(&type_id).unwrap_or_default(),
                error: None,
            })
            .collect::<Vec<_>>();

        let deserializer = self.deserializer;
        let shared_strings = Arc::clone(&self.shared_strings);
        let instance_key_by_ref = Arc::clone(&self.instance_key_by_ref);
        let unknown_type_ids = Arc::clone(&self.unknown_type_ids);

        jobs.par_iter_mut().for_each(|job| {
            if job.chunks.is_empty() {
                return;
            }

            let mut type_info = job.type_info.clone();
            type_info.instances = 0..job.instances.len();
            let mut type_infos = HashMap::with_capacity(1);
            type_infos.insert(job.type_id, type_info);

            let mut state = DeserializerState {
                deserializer,
                input: io::empty(),
                claimed_instances: 0,
                tree: WeakDom::new(InstanceBuilder::new("DataModel")),
                metadata: HashMap::new(),
                shared_strings: Arc::clone(&shared_strings),
                type_infos,
                instance_key_by_ref: Arc::clone(&instance_key_by_ref),
                instances: core::mem::take(&mut job.instances),
                root_instances: Vec::new(),
                unknown_type_ids: Arc::clone(&unknown_type_ids),
                flat: true,
            };

            for chunk in core::mem::take(&mut job.chunks) {
                if let Err(error) = state.decode_prop_chunk(&chunk.data) {
                    job.error = Some((chunk.index, error));
                    break;
                }
            }
            job.instances = state.instances;
        });

        let mut first_error = None;
        for job in &mut jobs {
            if let Some(error) = job.error.take() {
                if first_error
                    .as_ref()
                    .is_none_or(|(first_index, _)| error.0 < *first_index)
                {
                    first_error = Some(error);
                }
            }
        }
        if let Some((_, error)) = first_error {
            return Err(error);
        }

        remaining_instances.reserve(total_instances);
        for job in &mut jobs {
            remaining_instances.append(&mut job.instances);
        }
        debug_assert_eq!(remaining_instances.len(), total_instances);
        self.instances = remaining_instances;

        Ok(())
    }

    #[profiling::function]
    pub(super) fn decode_prnt_chunk(&mut self, mut chunk: &[u8]) -> Result<(), InnerError> {
        let version = chunk.read_u8()?;

        if version != 0 {
            return Err(InnerError::UnknownChunkVersion {
                chunk_name: "PRNT",
                version: version as u32,
            });
        }

        let number_objects = chunk.read_le_u32()?;

        log::trace!("PRNT chunk ({number_objects} instances)");

        let subjects = chunk.read_referent_array(number_objects as usize)?;
        let parents = chunk.read_referent_array(number_objects as usize)?;

        for (id, parent_ref) in subjects.zip(parents) {
            let child_key = self
                .instance_key_by_ref
                .get(&id)
                .ok_or(InnerError::MissingReferent { referent: id })?
                .key;
            if std::mem::replace(&mut self.instances[child_key].placed, true) {
                return Err(InnerError::DuplicateReferent { referent: id });
            }
            if parent_ref == -1 {
                self.root_instances.push((id, child_key));
            } else {
                let instance_key = self
                    .instance_key_by_ref
                    .get(&parent_ref)
                    .ok_or(InnerError::MissingReferent {
                        referent: parent_ref,
                    })?
                    .key;
                self.instances[instance_key].children.push((id, child_key));
            }
        }

        Ok(())
    }

    /// Marks every instance below the first top-level instance of each class
    /// `Deserializer::keep_below` names, once the PRNT chunk has placed them.
    pub(super) fn mark_kept_below(&mut self) {
        let Some((classes, _)) = &self.deserializer.keep_below else {
            return;
        };
        let mut seen = HashSet::new();
        let mut below = Vec::new();
        for &(_, key) in &self.root_instances {
            let class = (self.type_infos.values())
                .find(|info| info.instances.contains(&key))
                .map(|info| info.type_name);
            if seen.insert(class) && class.is_some_and(|class| classes.contains(class.as_str())) {
                below.extend(self.instances[key].children.iter().map(|(_, key)| *key));
            }
        }
        // A damaged file can name an instance as its own descendant.
        while let Some(key) = below.pop() {
            if std::mem::replace(&mut self.instances[key].bare, true) {
                continue;
            }
            below.extend(self.instances[key].children.iter().map(|(_, key)| *key));
        }
    }

    /// Whether a PROP chunk names a type an INST chunk has given.
    pub(super) fn check_prop_chunk_type(&self, mut chunk: &[u8]) -> Result<(), InnerError> {
        let type_id = chunk.read_le_u32()?;
        match self.type_infos.contains_key(&type_id) {
            true => Ok(()),
            false => Err(InnerError::InvalidTypeId { type_id }),
        }
    }

    #[profiling::function]
    pub(super) fn decode_end_chunk(&mut self, _chunk: &[u8]) -> Result<(), InnerError> {
        log::trace!("END chunk");

        // We don't do any validation on the END chunk. There's no useful
        // information for us here as it just signals that the file hasn't been
        // truncated.

        Ok(())
    }

    /// Combines together all the decoded information to build and emplace
    /// instances in our tree.
    #[profiling::function]
    pub(super) fn finish(self) -> WeakDom {
        self.finish_sparse().dom
    }

    pub(super) fn finish_sparse(mut self) -> SparseDom {
        let mut elided_defaults = std::collections::HashMap::new();
        log::trace!("Constructing tree from deserialized data");

        // Track all the instances we need to construct. Order of construction
        // is important to preserve for both determinism and sometimes
        // functionality of models we handle.
        let mut instances_to_construct = VecDeque::new();

        // Any instance with a parent of -1 will be at the top level of the
        // tree. Because of the way rbx_dom_weak generally works, we need to
        // start at the top of the tree to begin construction.
        let root_ref = self.tree.root_ref();
        self.tree.reserve(self.instances.len());
        for &(referent, instance_key) in &self.root_instances {
            instances_to_construct.push_back((referent, instance_key, root_ref));
        }

        // Ensure we hit the global ustr lock array only once
        let empty_ustr = Ustr::default();

        while let Some((referent, instance_key, parent_ref)) = instances_to_construct.pop_front() {
            // We need to drain the instances Vec in a random order without
            // disturbing the indices. Replace each instance with an impostor!
            // We guarantee this is done once by removing the key from `instance_key_by_ref`.
            let impostor = Instance {
                builder: InstanceBuilder::empty_without_referent().with_class(empty_ustr),
                children: Vec::new(),
                has_name: false,
                record_elided_defaults: false,
                elided_defaults: Vec::new(),
                bare: false,
                placed: false,
            };
            let instance = core::mem::replace(&mut self.instances[instance_key], impostor);
            let id = self.tree.insert(parent_ref, instance.builder);
            if !instance.elided_defaults.is_empty() {
                elided_defaults.insert(id, instance.elided_defaults);
            }

            Arc::get_mut(&mut self.instance_key_by_ref)
                .expect("referents cannot be modified while property decoding is active")
                .remove(&referent);
            for (child_referent, child_key) in instance.children {
                instances_to_construct.push_back((child_referent, child_key, id));
            }
        }

        SparseDom {
            dom: self.tree,
            elided_defaults,
        }
    }

    pub(super) fn finish_flat(mut self) -> FlatDom {
        let mut instances = Vec::with_capacity(self.instances.len());
        let mut root_indices = Vec::with_capacity(self.root_instances.len());
        let mut stack = Vec::with_capacity(self.root_instances.len());
        for (_, instance_key) in self.root_instances.iter().rev() {
            stack.push((*instance_key, None));
        }
        while let Some((instance_key, parent_index)) = stack.pop() {
            let instance = core::mem::replace(
                &mut self.instances[instance_key],
                Instance {
                    builder: InstanceBuilder::empty_without_referent(),
                    children: Vec::new(),
                    has_name: false,
                    record_elided_defaults: false,
                    elided_defaults: Vec::new(),
                    bare: false,
                    placed: false,
                },
            );
            let index = instances.len();
            if parent_index.is_none() {
                root_indices.push(index);
            }
            for (_, child_key) in instance.children.iter().rev() {
                stack.push((*child_key, Some(index)));
            }
            let mut builder = instance.builder;
            if !instance.has_name {
                builder.set_name_to_class();
            }
            let (referent, name, class, properties, _) = builder.into_raw_parts();
            instances.push(FlatInstance {
                referent,
                parent_index,
                name,
                class,
                properties,
            });
        }
        FlatDom {
            metadata: self.metadata.into_iter().collect(),
            root_indices,
            instances,
        }
    }
}

/// Whether `count` values end `values` exactly when a flag of `0b10` is
/// followed by six floats. Roblox writes custom values under that flag, while
/// the format notes describe it with nothing after it.
fn physical_properties_end_the_chunk(values: &[u8], count: usize) -> bool {
    let mut at = 0usize;
    for _ in 0..count {
        at += match values.get(at) {
            Some(0b00) => 1,
            Some(0b01) => 21,
            Some(0b10 | 0b11) => 25,
            _ => return false,
        };
    }
    at == values.len()
}

fn read_binary_slice<'a>(chunk: &mut &'a [u8]) -> Result<&'a [u8], io::Error> {
    let length = chunk.read_le_u32()? as usize;
    if chunk.len() < length {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "unexpected EOF while reading binary string",
        ));
    }
    let (bytes, rest) = chunk.split_at(length);
    *chunk = rest;
    Ok(bytes)
}
