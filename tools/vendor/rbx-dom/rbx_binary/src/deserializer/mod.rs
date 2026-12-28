mod error;
mod header;
mod state;

use std::{
    collections::{HashMap, HashSet},
    io::Read,
    str,
    sync::Arc,
};

use rbx_dom_weak::{
    types::{Ref, Variant},
    Ustr, WeakDom,
};
use rbx_reflection::ReflectionDatabase;

use self::state::DeserializerState;

#[cfg(any(test, feature = "unstable_text_format"))]
pub(crate) use self::header::FileHeader;

pub use self::error::Error;

#[allow(missing_docs)]
pub struct FlatInstance {
    pub referent: Ref,
    pub parent_index: Option<usize>,
    pub name: String,
    pub class: Ustr,
    pub properties: Vec<(Ustr, Variant)>,
}

#[allow(missing_docs)]
pub struct FlatDom {
    pub metadata: HashMap<String, String>,
    pub root_indices: Vec<usize>,
    pub instances: Vec<FlatInstance>,
}

/// A sparse document and the exact property names elided from each instance.
/// Each elided value equals its reflection default, including floating bits.
#[allow(missing_docs)]
pub struct SparseDom {
    pub dom: WeakDom,
    pub elided_defaults: HashMap<Ref, Vec<Ustr>>,
}

/// A configurable deserializer for Roblox binary models and places.
///
/// ## Example
/// ```no_run
/// use std::fs::File;
/// use std::io::BufReader;
///
/// use rbx_binary::Deserializer;
///
/// let input = BufReader::new(File::open("File.rbxm")?);
///
/// let deserializer = Deserializer::new();
/// let dom = deserializer.deserialize(input)?;
///
/// // rbx_binary always returns a DOM with a DataModel at the top level.
/// // To get to the instances from our file, we need to go one level deeper.
///
/// println!("Root instances in file:");
/// for &referent in dom.root().children() {
///     let instance = dom.get_by_ref(referent).unwrap();
///     println!("- {}", instance.name);
/// }
///
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// ## Configuration
///
/// A custom [`ReflectionDatabase`][ReflectionDatabase] can be specified via
/// [`reflection_database`][reflection_database].
///
/// [ReflectionDatabase]: rbx_reflection::ReflectionDatabase
/// [reflection_database]: Deserializer#method.reflection_database
#[derive(Clone)]
pub struct Deserializer<'db> {
    database: &'db ReflectionDatabase<'db>,
    elide_defaults: bool,
    record_elided_defaults: bool,
    strict_float_types: bool,
    retain_defaults_for_classes: HashSet<String>,
    retain_defaults_for_properties: HashSet<String>,
    flat_property_filter: Option<Arc<HashMap<String, HashSet<String>>>>,
    keep_below: Option<(HashSet<String>, HashSet<String>)>,
}

fn everything(_: &str) -> Option<HashSet<String>> {
    None
}

impl<'db> Deserializer<'db> {
    /// Create a new `Deserializer` with the default settings.
    pub fn new() -> Self {
        Self {
            database: rbx_reflection_database::get().unwrap(),
            elide_defaults: false,
            record_elided_defaults: false,
            strict_float_types: false,
            retain_defaults_for_classes: HashSet::new(),
            retain_defaults_for_properties: HashSet::new(),
            flat_property_filter: None,
            keep_below: None,
        }
    }

    /// Sets what reflection database for the deserializer to use.
    #[inline]
    pub fn reflection_database(mut self, database: &'db ReflectionDatabase<'db>) -> Self {
        self.database = database;
        self
    }

    #[inline]
    #[allow(missing_docs)]
    pub fn elide_defaults(mut self, enabled: bool) -> Self {
        self.elide_defaults = enabled;
        self
    }

    /// Reject floating-point wire widths that disagree with known property
    /// types. The default reader recovers legacy Float64 values for Float32
    /// properties, which is useful for repair but unsafe as upload validation.
    /// This checks the serialized data before that recovery can hide a mismatch;
    /// it does not establish that Roblox's engine can load the entire file.
    pub fn strict_float_types(mut self, enabled: bool) -> Self {
        self.strict_float_types = enabled;
        self
    }

    /// Keep explicitly serialized values for these classes, even when they
    /// equal reflection defaults. This preserves evidence of field presence
    /// without expanding defaults for the rest of a large snapshot.
    pub fn retain_defaults_for_classes(mut self, classes: HashSet<String>) -> Self {
        self.retain_defaults_for_classes = classes;
        self
    }

    /// Keep explicitly serialized values for these canonical property names,
    /// even when they equal reflection defaults.
    pub fn retain_defaults_for_properties(mut self, properties: HashSet<String>) -> Self {
        self.retain_defaults_for_properties = properties;
        self
    }

    #[inline]
    #[allow(missing_docs)]
    pub fn flat_property_filter(mut self, filter: Arc<HashMap<String, HashSet<String>>>) -> Self {
        self.flat_property_filter = Some(filter);
        self
    }

    /// Give every instance below the first top-level instance of each of
    /// these classes only these canonical properties and its name.
    /// `deserialize` then reads the values once the file has placed its
    /// instances, so a caller that drops those instances never holds their
    /// decoded values. The file's property chunks are held until then.
    pub fn keep_below(mut self, classes: HashSet<String>, properties: HashSet<String>) -> Self {
        self.keep_below = Some((classes, properties));
        self
    }

    /// Deserialize a Roblox binary model or place from the given stream using
    /// this deserializer.
    pub fn deserialize<R: Read>(&self, reader: R) -> Result<WeakDom, Error> {
        Ok(self.read_state(reader, &everything)?.finish())
    }

    /// Elide only bit-exact reflection defaults and record their original field
    /// presence. Restore these fields, or seed their class columns, before writing.
    pub fn deserialize_sparse<R: Read>(&self, reader: R) -> Result<SparseDom, Error> {
        self.deserialize_sparse_of(reader, &everything)
    }

    /// `deserialize_sparse` of only those canonical properties that `wanted`
    /// gives for a class, in lower case; of all where it gives none.
    pub fn deserialize_sparse_of<R: Read>(
        &self,
        reader: R,
        wanted: &dyn Fn(&str) -> Option<HashSet<String>>,
    ) -> Result<SparseDom, Error> {
        let mut options = self.clone();
        options.elide_defaults = true;
        options.record_elided_defaults = true;
        // WeakDom enforces uniqueness while inserting, including for nil IDs.
        options
            .retain_defaults_for_properties
            .insert("UniqueId".into());
        // A default canonical value must still block a later legacy alias.
        for class in options.database.classes.values() {
            for property in class.properties.values() {
                if let rbx_reflection::PropertyKind::Canonical {
                    serialization: rbx_reflection::PropertySerialization::Migrate(migration),
                } = &property.kind
                {
                    options
                        .retain_defaults_for_properties
                        .insert(property.name.to_string());
                    options.retain_defaults_for_properties.extend(
                        migration
                            .new_property_names()
                            .iter()
                            .map(|name| name.to_string()),
                    );
                }
            }
        }
        Ok(options.read_state(reader, wanted)?.finish_sparse())
    }

    fn read_state<R: Read>(
        &self,
        reader: R,
        wanted: &dyn Fn(&str) -> Option<HashSet<String>>,
    ) -> Result<DeserializerState<'_, R>, Error> {
        profiling::scope!("rbx_binary::deserialize");
        let mut deserializer = DeserializerState::new(self, reader, false)?;
        // With `keep_below`, the values wait for the chunk that places the
        // instances.
        let mut placed = self.keep_below.is_none();
        let mut waiting = Vec::new();

        loop {
            let chunk = deserializer.next_chunk()?;

            match &chunk.name {
                b"META" => deserializer.decode_meta_chunk(&chunk.data)?,
                b"SSTR" => deserializer.decode_sstr_chunk(&chunk.data)?,
                b"INST" => deserializer.decode_inst_chunk(&chunk.data, wanted)?,
                b"PROP" if !placed => {
                    deserializer.check_prop_chunk_type(&chunk.data)?;
                    waiting.push(chunk);
                }
                b"PROP" => deserializer.decode_prop_chunk(&chunk.data)?,
                b"PRNT" | b"END\0" => {
                    if &chunk.name == b"PRNT" {
                        deserializer.decode_prnt_chunk(&chunk.data)?;
                        deserializer.mark_kept_below();
                        placed = true;
                    }
                    for held in waiting.drain(..) {
                        deserializer.decode_prop_chunk(&held.data)?;
                    }
                    if &chunk.name == b"END\0" {
                        deserializer.decode_end_chunk(&chunk.data)?;
                        break;
                    }
                }
                _ => match str::from_utf8(&chunk.name) {
                    Ok(name) => log::info!("Unknown binary chunk name {name}"),
                    Err(_) => log::info!("Unknown binary chunk name {:?}", chunk.name),
                },
            }
        }

        Ok(deserializer)
    }

    #[allow(missing_docs)]
    pub fn deserialize_flat<R: Read>(&self, reader: R) -> Result<FlatDom, Error> {
        profiling::scope!("rbx_binary::deserialize_flat");

        let mut deserializer = DeserializerState::new(self, reader, true)?;
        let mut prop_chunks = Vec::new();

        loop {
            let raw_chunk = deserializer.next_raw_chunk()?;

            if &raw_chunk.name == b"PROP" {
                prop_chunks.push(raw_chunk);
                continue;
            }

            if !prop_chunks.is_empty() {
                deserializer.decode_prop_chunks_parallel(core::mem::take(&mut prop_chunks))?;
            }

            let chunk = raw_chunk.decompress().map_err(crate::deserializer::error::InnerError::from)?;
            match &chunk.name {
                b"META" => deserializer.decode_meta_chunk(&chunk.data)?,
                b"SSTR" => deserializer.decode_sstr_chunk(&chunk.data)?,
                b"INST" => deserializer.decode_inst_chunk(&chunk.data, &everything)?,
                b"PRNT" => deserializer.decode_prnt_chunk(&chunk.data)?,
                b"END\0" => {
                    deserializer.decode_end_chunk(&chunk.data)?;
                    break;
                }
                _ => match str::from_utf8(&chunk.name) {
                    Ok(name) => log::info!("Unknown binary chunk name {name}"),
                    Err(_) => log::info!("Unknown binary chunk name {:?}", chunk.name),
                },
            }
        }

        Ok(deserializer.finish_flat())
    }

    /// Deserializes only metadata, instance types, and parent hierarchy into a
    /// `FlatDom`, decompressing and length-checking `PROP` and `SSTR` chunks
    /// into a reusable scratch buffer without decoding or retaining their values.
    pub fn deserialize_flat_structure<R: Read>(&self, reader: R) -> Result<FlatDom, Error> {
        profiling::scope!("rbx_binary::deserialize_flat_structure");

        let mut deserializer = DeserializerState::new(self, reader, true)?;
        let mut scratch_raw = Vec::new();
        let mut scratch_out = Vec::new();

        loop {
            let raw_chunk = match deserializer
                .next_structure_raw_chunk(&mut scratch_raw, &mut scratch_out)?
            {
                crate::chunk::StructureChunk::Prop => {
                    deserializer.check_prop_chunk_type(&scratch_out)?;
                    continue;
                }
                crate::chunk::StructureChunk::SharedStrings => continue,
                crate::chunk::StructureChunk::Structural(raw_chunk) => raw_chunk,
            };
            let chunk = raw_chunk
                .decompress()
                .map_err(crate::deserializer::error::InnerError::from)?;
            match &chunk.name {
                b"META" => deserializer.decode_meta_chunk(&chunk.data)?,
                b"INST" => deserializer.decode_inst_chunk(&chunk.data, &everything)?,
                b"PRNT" => deserializer.decode_prnt_chunk(&chunk.data)?,
                b"END\0" => {
                    deserializer.decode_end_chunk(&chunk.data)?;
                    break;
                }
                _ => match str::from_utf8(&chunk.name) {
                    Ok(name) => log::info!("Unknown binary chunk name {name}"),
                    Err(_) => log::info!("Unknown binary chunk name {:?}", chunk.name),
                },
            }
        }

        Ok(deserializer.finish_flat())
    }
}

impl Default for Deserializer<'_> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod structure_tests {
    use super::*;
    use crate::chunk::ChunkBuilder;
    use crate::serializer::CompressionType;
    use rbx_dom_weak::{types::Variant, InstanceBuilder, WeakDom};
    use std::{convert::TryInto, io::Write};

    /// A place built by an older Renium can hold one of MaterialService twice.
    #[test]
    fn the_last_of_two_values_of_one_property_is_read() {
        let bytes_of = |on: bool| {
            let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
            let service = InstanceBuilder::new("MaterialService");
            let service = service.with_property("Use2022Materials", on);
            dom.insert(dom.root_ref(), service);
            let mut bytes = Vec::new();
            let writer = crate::Serializer::new().compression_type(CompressionType::None);
            (writer.serialize(&mut bytes, &dom, dom.root().children())).unwrap();
            bytes
        };
        let column = |bytes: &[u8]| {
            let name = b"Use2022MaterialsXml";
            let at = bytes.windows(name.len()).position(|window| window == name);
            // Chunk header, class number and the length of the name.
            let start = at.unwrap() - 4 - 4 - 16;
            let size = u32::from_le_bytes(bytes[start + 8..start + 12].try_into().unwrap());
            start..start + 16 + size as usize
        };
        for last in [true, false] {
            let (first, second) = (bytes_of(!last), bytes_of(last));
            let end = column(&first).end;
            let twice = [&first[..end], &second[column(&second)], &first[end..]].concat();

            for elide in [false, true] {
                let reader = Deserializer::new().elide_defaults(elide);
                let kept = Some(Variant::Bool(last)).filter(|_| last || !elide);
                let flat = reader.deserialize_flat(twice.as_slice()).unwrap();
                let values = flat.instances[0].properties.iter();
                let values = values.filter(|(name, _)| *name == "Use2022Materials");
                let values: Vec<_> = values.map(|(_, value)| value.clone()).collect();
                assert_eq!(values, kept.iter().cloned().collect::<Vec<_>>());
                let dom = reader.deserialize(twice.as_slice()).unwrap();
                let service = dom.get_by_ref(dom.root().children()[0]).unwrap();
                let value = service.properties.get(&"Use2022Materials".into());
                assert_eq!(value, kept.as_ref());
            }
            let reader = Deserializer::new();
            let sparse = reader.deserialize_sparse(twice.as_slice()).unwrap();
            let service = sparse.dom.root().children()[0];
            let elided = (sparse.elided_defaults.get(&service))
                .is_some_and(|names| names.contains(&"Use2022Materials".into()));
            assert_eq!(elided, !last);
        }
    }

    #[test]
    fn a_file_that_places_an_instance_twice_is_refused() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let folder = InstanceBuilder::new("Folder").with_child(InstanceBuilder::new("Part"));
        dom.insert(dom.root_ref(), folder);
        let mut bytes = Vec::new();
        crate::to_writer(&mut bytes, &dom, dom.root().children()).unwrap();
        let at = |name: &[u8]| bytes.windows(4).rposition(|window| window == name).unwrap();
        let (places, end) = (at(b"PRNT"), at(b"END\0"));
        let twice = [&bytes[..end], &bytes[places..]].concat();

        let reader = Deserializer::new();
        assert!(reader.deserialize(bytes.as_slice()).is_ok());
        let refused = [
            reader.deserialize(twice.as_slice()).err(),
            reader.deserialize_sparse(twice.as_slice()).err(),
            reader.deserialize_flat_structure(twice.as_slice()).err(),
        ];
        for error in refused {
            let error = error.expect("the file was read").to_string();
            assert!(error.contains("has already appeared"), "{error}");
        }
    }

    #[test]
    fn a_file_is_given_room_for_what_it_holds_and_not_for_what_it_claims() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        for index in 0..200 {
            let class = ["Folder", "Part", "Model"][index % 3];
            dom.insert(dom.root_ref(), InstanceBuilder::new(class));
        }
        let mut bytes = Vec::new();
        crate::to_writer(&mut bytes, &dom, dom.root().children()).unwrap();
        let reader = Deserializer::new();
        for claimed in [0, 200, u32::MAX] {
            bytes[16..20].copy_from_slice(&claimed.to_le_bytes());
            bytes[20..24].copy_from_slice(&claimed.to_le_bytes());
            let tree = reader.deserialize(bytes.as_slice()).unwrap();
            assert_eq!(tree.instance_count(), 201);
            let flat = reader.deserialize_flat(bytes.as_slice()).unwrap();
            assert_eq!(flat.instances.len(), 200);
        }

        let mut chunk = ChunkBuilder::new(b"META", CompressionType::None);
        chunk.write_all(&u32::MAX.to_le_bytes()).unwrap();
        let mut entries = bytes[..32].to_vec();
        chunk.dump(&mut entries).unwrap();
        entries.extend_from_slice(&bytes[32..]);
        assert!(reader.deserialize(entries.as_slice()).is_err());
    }

    #[test]
    fn deserialize_flat_structure_rejects_unknown_prop_type_id() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        dom.insert(root, InstanceBuilder::new("Folder").with_name("Root"));
        let mut base = Vec::new();
        crate::to_writer(&mut base, &dom, dom.root().children()).unwrap();
        let end_pos = base
            .windows(4)
            .rposition(|window| window == b"END\0")
            .unwrap();

        for compression in [
            CompressionType::None,
            CompressionType::Lz4,
            CompressionType::Zstd,
        ] {
            let mut chunk = ChunkBuilder::new(b"PROP", compression);
            chunk.write_all(&999_u32.to_le_bytes()).unwrap();
            chunk.write_all(&4_u32.to_le_bytes()).unwrap();
            chunk.write_all(b"Name").unwrap();
            chunk.write_all(&[0x01]).unwrap();
            let mut bad_chunk = Vec::new();
            chunk.dump(&mut bad_chunk).unwrap();

            let mut bytes = Vec::with_capacity(base.len() + bad_chunk.len());
            bytes.extend_from_slice(&base[..end_pos]);
            bytes.extend_from_slice(&bad_chunk);
            bytes.extend_from_slice(&base[end_pos..]);

            let err = Deserializer::new()
                .deserialize_flat_structure(bytes.as_slice())
                .err()
                .expect("expected InvalidTypeId error");
            assert!(
                err.to_string().contains("999"),
                "expected InvalidTypeId(999) for {:?}, got: {}",
                compression,
                err
            );
        }
    }
}
